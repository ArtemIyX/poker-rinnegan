"""Run an exact argv under a Windows Job Object, or an inherited Linux cgroup.

The Windows limit covers job-wide committed virtual memory. Working set, system
RAM availability and file-cache charges are separate observations. On Linux
this launcher does not create or alter cgroups; the training monitor must
establish the inherited environment limit independently.
"""
from __future__ import annotations

import argparse
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

CAP_BYTES = 48 << 30
_GATE = b"start\n"

_JOB_BASIC_PROCESS_ID_LIST = 3
_JOB_BASIC_AND_IO_ACCOUNTING_INFORMATION = 8
_JOB_EXTENDED_LIMIT_INFORMATION = 9
_JOB_LIMIT_JOB_MEMORY = 0x0200
_JOB_LIMIT_KILL_ON_JOB_CLOSE = 0x2000
_JOB_LIMIT_BREAKAWAY_OK = 0x0800
_JOB_LIMIT_SILENT_BREAKAWAY_OK = 0x1000
_PROCESS_TERMINATE = 0x0001
_PROCESS_SET_QUOTA = 0x0100
_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000


class _BasicLimitInformation(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_longlong),
        ("PerJobUserTimeLimit", ctypes.c_longlong),
        ("LimitFlags", wintypes.DWORD),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", wintypes.DWORD),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", wintypes.DWORD),
        ("SchedulingClass", wintypes.DWORD),
    ]


class _IoCounters(ctypes.Structure):
    _fields_ = [
        (name, ctypes.c_ulonglong)
        for name in (
            "ReadOperationCount",
            "WriteOperationCount",
            "OtherOperationCount",
            "ReadTransferCount",
            "WriteTransferCount",
            "OtherTransferCount",
        )
    ]


class _BasicAccountingInformation(ctypes.Structure):
    _fields_ = [
        ("TotalUserTime", ctypes.c_longlong),
        ("TotalKernelTime", ctypes.c_longlong),
        ("ThisPeriodTotalUserTime", ctypes.c_longlong),
        ("ThisPeriodTotalKernelTime", ctypes.c_longlong),
        ("TotalPageFaultCount", wintypes.DWORD),
        ("TotalProcesses", wintypes.DWORD),
        ("ActiveProcesses", wintypes.DWORD),
        ("TotalTerminatedProcesses", wintypes.DWORD),
    ]


class _BasicAndIoAccountingInformation(ctypes.Structure):
    _fields_ = [
        ("BasicInfo", _BasicAccountingInformation),
        ("IoInfo", _IoCounters),
    ]


class _ExtendedLimitInformation(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", _BasicLimitInformation),
        ("IoInfo", _IoCounters),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


class _JobApi:
    """Bind the required Win32 signatures, including pointer-sized handles."""

    def __init__(self) -> None:
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        self.create = kernel.CreateJobObjectW
        self.create.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        self.create.restype = wintypes.HANDLE
        self.set = kernel.SetInformationJobObject
        self.set.argtypes = [
            wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
        ]
        self.set.restype = wintypes.BOOL
        self.query = kernel.QueryInformationJobObject
        self.query.argtypes = [
            wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
        ]
        self.query.restype = wintypes.BOOL
        self.open_process = kernel.OpenProcess
        self.open_process.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        self.open_process.restype = wintypes.HANDLE
        self.assign = kernel.AssignProcessToJobObject
        self.assign.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        self.assign.restype = wintypes.BOOL
        self.is_in_job = kernel.IsProcessInJob
        self.is_in_job.argtypes = [
            wintypes.HANDLE, wintypes.HANDLE, ctypes.POINTER(wintypes.BOOL),
        ]
        self.is_in_job.restype = wintypes.BOOL
        self.close = kernel.CloseHandle
        self.close.argtypes = [wintypes.HANDLE]
        self.close.restype = wintypes.BOOL

    @staticmethod
    def check(value, operation: str):
        if not value:
            error = ctypes.WinError(ctypes.get_last_error())
            raise OSError(f"{operation}: {error}")
        return value

    def _query_record(self, job, information_class, record):
        length = wintypes.DWORD()
        self.check(
            self.query(
                job, information_class, ctypes.byref(record),
                ctypes.sizeof(record), ctypes.byref(length),
            ),
            "QueryInformationJobObject",
        )
        if length.value != ctypes.sizeof(record):
            raise RuntimeError(f"unexpected job record size: {length.value}")
        return record

    def snapshot(self, job) -> _ExtendedLimitInformation:
        return self._query_record(job, _JOB_EXTENDED_LIMIT_INFORMATION,
                                  _ExtendedLimitInformation())

    def accounting(self, job) -> _BasicAndIoAccountingInformation:
        # Extended limit information includes an IO_COUNTERS-shaped field,
        # but class 8 supplies the actual accounting for all associated
        # processes, including completed children.
        return self._query_record(job, _JOB_BASIC_AND_IO_ACCOUNTING_INFORMATION,
                                  _BasicAndIoAccountingInformation())


def _snapshot_fields(record: _ExtendedLimitInformation,
                     accounting: _BasicAndIoAccountingInformation) -> dict:
    flags = int(record.BasicLimitInformation.LimitFlags)
    return {
        "job_limit_flags": flags,
        "job_limit_bytes": (
            int(record.JobMemoryLimit) if flags & _JOB_LIMIT_JOB_MEMORY else None
        ),
        "peak_job_memory_bytes": int(record.PeakJobMemoryUsed),
        "peak_process_memory_bytes": int(record.PeakProcessMemoryUsed),
        "application_read_bytes": int(accounting.IoInfo.ReadTransferCount),
        "application_write_bytes": int(accounting.IoInfo.WriteTransferCount),
        "application_write_accounting": "windows-job-basic-and-io-accounting-v1",
        "job_user_cpu_seconds": int(accounting.BasicInfo.TotalUserTime) / 10_000_000,
        "job_kernel_cpu_seconds": int(accounting.BasicInfo.TotalKernelTime) / 10_000_000,
        "job_page_faults": int(accounting.BasicInfo.TotalPageFaultCount),
    }


def _verify_job(record: _ExtendedLimitInformation, cap_bytes: int) -> None:
    flags = record.BasicLimitInformation.LimitFlags
    required = _JOB_LIMIT_JOB_MEMORY | _JOB_LIMIT_KILL_ON_JOB_CLOSE
    allowed_breakaway = _JOB_LIMIT_BREAKAWAY_OK | _JOB_LIMIT_SILENT_BREAKAWAY_OK
    if (
        flags & required != required
        or flags & allowed_breakaway
        or record.JobMemoryLimit != cap_bytes
    ):
        raise RuntimeError("job memory enforcement or process inheritance differs from request")


def _wait_workload(child, receipt, deadline, stop_file, stop_after_seconds, observe,
                   interval=1.0):
    """Poll without exceeding the deadline, issuing at most one stop request."""
    request_at = (time.monotonic() + stop_after_seconds
                  if stop_after_seconds is not None else None)
    while True:
        status = child.poll()
        if status is not None:
            return status
        now = time.monotonic()
        if deadline is not None and now >= deadline:
            receipt["timed_out"] = True
            return None
        if request_at is not None and now >= request_at:
            with stop_file.open("xb") as request:
                request.write(b"stop\n")
                request.flush()
                os.fsync(request.fileno())
            receipt["stop_requested"] = True
            request_at = None
        timeout = min([interval] + [max(0.001, target - now) for target in
                               (deadline, request_at) if target is not None])
        try:
            return child.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            observe()


def _job_working_set(api, job):
    # Study workloads have one gated helper and one workload process. Fail
    # closed if a job includes more processes than this bounded buffer.
    class ProcessIds(ctypes.Structure):
        _fields_ = [("assigned", wintypes.DWORD), ("count", wintypes.DWORD),
                    ("ids", ctypes.c_size_t * 64)]

    class MemoryCounters(ctypes.Structure):
        _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD),
                    *[(name, ctypes.c_size_t) for name in (
                        "peak_working_set", "working_set", "peak_paged_pool", "paged_pool",
                        "peak_nonpaged_pool", "nonpaged_pool", "pagefile", "peak_pagefile")]]

    record = ProcessIds()
    api.check(api.query(job, _JOB_BASIC_PROCESS_ID_LIST, ctypes.byref(record),
                        ctypes.sizeof(record), None), "Query job process IDs")
    if record.count > len(record.ids) or record.assigned != record.count:
        raise RuntimeError("job working-set sample has incomplete process list")
    psapi = ctypes.WinDLL("psapi", use_last_error=True)
    get_memory = psapi.GetProcessMemoryInfo
    get_memory.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
    get_memory.restype = wintypes.BOOL
    total = peak = 0
    for pid in record.ids[:record.count]:
        handle = api.open_process(0x0400 | 0x0010, False, pid)
        if handle:
            try:
                counters = MemoryCounters()
                counters.cb = ctypes.sizeof(counters)
                if get_memory(handle, ctypes.byref(counters), counters.cb):
                    total += counters.working_set
                    peak = max(peak, counters.peak_working_set)
            finally:
                api.close(handle)
    return total, peak


def _run_windows(argv, cwd, env, stream, cap_bytes: int, receipt: dict,
                 deadline, stop_file, stop_after_seconds, sample_working_set,
                 resource_guard) -> None:
    api = _JobApi()
    job = api.check(api.create(None, None), "CreateJobObjectW")
    child = None
    assigned = False
    try:
        limits = _ExtendedLimitInformation()
        limits.BasicLimitInformation.LimitFlags = (
            _JOB_LIMIT_JOB_MEMORY | _JOB_LIMIT_KILL_ON_JOB_CLOSE
        )
        limits.JobMemoryLimit = cap_bytes
        api.check(
            api.set(
                job, _JOB_EXTENDED_LIMIT_INFORMATION, ctypes.byref(limits),
                ctypes.sizeof(limits),
            ),
            "SetInformationJobObject",
        )

        def observe() -> None:
            current = api.snapshot(job)
            _verify_job(current, cap_bytes)
            fields = _snapshot_fields(current, api.accounting(job))
            for key in ("peak_job_memory_bytes", "peak_process_memory_bytes",
                        "application_read_bytes", "application_write_bytes",
                        "job_user_cpu_seconds", "job_kernel_cpu_seconds", "job_page_faults"):
                fields[key] = max(receipt[key] or 0, fields[key])
            receipt.update(fields)
            if sample_working_set:
                total, peak = _job_working_set(api, job)
                receipt["sampled_peak_job_working_set_bytes"] = max(
                    receipt["sampled_peak_job_working_set_bytes"], total)
                receipt["sampled_peak_process_working_set_bytes"] = max(
                    receipt["sampled_peak_process_working_set_bytes"], peak)
            if resource_guard is not None:
                resource_guard(dict(receipt))

        observe()
        # The isolated helper cannot execute the workload until the parent
        # assigns its process to the job and verifies that assignment.
        child = subprocess.Popen(
            [
                sys.executable, "-I", "-B", "-S", str(Path(__file__).resolve()),
                "--gated-child", *argv,
            ],
            cwd=cwd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=stream,
            stderr=subprocess.STDOUT,
            close_fds=True,
            creationflags=subprocess.CREATE_NO_WINDOW,
        )
        process = api.check(
            api.open_process(
                _PROCESS_SET_QUOTA | _PROCESS_TERMINATE
                | _PROCESS_QUERY_LIMITED_INFORMATION,
                False, child.pid,
            ),
            "OpenProcess",
        )
        try:
            api.check(api.assign(job, process), "AssignProcessToJobObject")
            assigned = True
            member = wintypes.BOOL()
            api.check(
                api.is_in_job(process, job, ctypes.byref(member)), "IsProcessInJob",
            )
            if not member.value:
                raise RuntimeError("gated child is not a member of its restricted job")
        finally:
            api.close(process)
        observe()
        receipt["job_verified"] = True

        # No script or shell expansion: the helper forwards the exact argv.
        assert child.stdin is not None
        child.stdin.write(_GATE)
        child.stdin.close()

        receipt["exit"] = _wait_workload(
            child, receipt, deadline, stop_file, stop_after_seconds, observe,
            0.1 if sample_working_set else 1.0)
        observe()
    finally:
        # Closing the parent's sole job handle also handles descendants on
        # interruption or launch failure. An unassigned child must be reaped
        # separately; its input gate was never released.
        api.close(job)
        if child is not None:
            if not assigned and child.poll() is None:
                child.kill()
            if child.stdin is not None and not child.stdin.closed:
                child.stdin.close()
            child.wait()


def run_job(args, cwd, env, log_path, cap_bytes=CAP_BYTES, *,
            deadline=None, stop_file=None, stop_after_seconds=None,
            sample_working_set=False, resource_guard=None) -> dict:
    """Return a machine-readable launch receipt and preserve child output.

    A Windows setup error never starts the workload and returns launch_error
    with job_verified false. Linux launches within its existing cgroup and
    leaves the job fields unknown; the caller must check platform admission.
    """
    if resource_guard is not None and os.name != "nt":
        raise RuntimeError("live Job resource guard requires Windows accounting")
    argv = [os.fspath(arg) for arg in args]
    if not argv:
        raise ValueError("the process argv must not be empty")
    if type(cap_bytes) is not int or not 0 < cap_bytes <= ctypes.c_size_t(-1).value:
        raise ValueError("invalid job memory limit")
    if (stop_after_seconds is None) != (stop_file is None):
        raise ValueError("stop_file and stop_after_seconds must be supplied together")
    if stop_after_seconds is not None:
        if not 0 <= stop_after_seconds < float("inf"):
            raise ValueError("invalid stop request delay")
        stop_file = Path(cwd).resolve() / Path(stop_file)
        if stop_file.exists():
            raise ValueError("stop request file must not already exist")
    log_path = Path(log_path)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    receipt = {
        "argv": argv,
        "cwd": os.fspath(cwd),
        "exit": None,
        "elapsed_seconds": None,
        "enforcement": (
            "windows-job-object" if os.name == "nt" else "inherited-linux-cgroup"
        ),
        "requested_limit_bytes": cap_bytes,
        "job_verified": False,
        "job_limit_flags": None,
        "job_limit_bytes": None,
        "peak_job_memory_bytes": None,
        "peak_process_memory_bytes": None,
        "launch_error": None,
        "application_read_bytes": None,
        "application_write_bytes": None,
        "application_write_accounting": None,
        "job_user_cpu_seconds": None,
        "job_kernel_cpu_seconds": None,
        "job_page_faults": None,
        "timed_out": False,
        "stop_requested": False,
    }
    if sample_working_set and os.name == "nt":
        receipt.update(sampled_peak_job_working_set_bytes=0,
                       sampled_peak_process_working_set_bytes=0,
                       working_set_sample_interval_seconds=0.1)
    started = time.monotonic()
    with log_path.open("wb") as stream:
        try:
            if deadline is not None and time.monotonic() >= deadline:
                receipt["timed_out"] = True
            elif os.name == "nt":
                _run_windows(argv, cwd, env, stream, cap_bytes, receipt,
                             deadline, stop_file, stop_after_seconds, sample_working_set,
                             resource_guard)
            elif sys.platform.startswith("linux"):
                process = subprocess.Popen(
                    argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                    stdout=stream, stderr=subprocess.STDOUT, start_new_session=True,
                )
                try:
                    receipt["exit"] = _wait_workload(
                        process, receipt, deadline, stop_file, stop_after_seconds, lambda: None)
                finally:
                    if process.poll() is None:
                        try:
                            os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    process.wait()
            else:
                raise RuntimeError("job launcher only supports Windows and Linux")
        except (OSError, RuntimeError) as error:
            receipt["job_verified"] = False
            receipt["launch_error"] = str(error)
            stream.write(f"JOB_LAUNCH_ERROR: {error}\n".encode("utf-8", "replace"))
    receipt["elapsed_seconds"] = time.monotonic() - started
    return receipt


def _gated_child(argv) -> int:
    if sys.stdin.buffer.readline(len(_GATE) + 1) != _GATE:
        return 125
    return subprocess.run(argv, stdin=subprocess.DEVNULL, check=False).returncode


def main() -> int:
    if len(sys.argv) > 1 and sys.argv[1] == "--gated-child":
        return _gated_child(sys.argv[2:])
    if len(sys.argv) == 2 and sys.argv[1] == "--probe-job":
        if os.name != "nt":
            raise RuntimeError("job membership probe is Windows-only")
        api = _JobApi()
        print(json.dumps(_snapshot_fields(api.snapshot(None), api.accounting(None)), indent=2))
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--log", required=True, type=Path)
    parser.add_argument("--cap-bytes", type=int, default=CAP_BYTES)
    parser.add_argument("argv", nargs=argparse.REMAINDER)
    arguments = parser.parse_args()
    argv = arguments.argv[1:] if arguments.argv[:1] == ["--"] else arguments.argv
    if not argv:
        parser.error("process argv is required following --")
    receipt = run_job(argv, Path.cwd(), None, arguments.log, arguments.cap_bytes)
    print(json.dumps(receipt, indent=2))
    if receipt["launch_error"] is not None:
        return 3
    return int(receipt["exit"])


if __name__ == "__main__":
    raise SystemExit(main())
