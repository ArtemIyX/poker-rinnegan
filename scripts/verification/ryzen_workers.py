"""Milestone 12.5 F: isolated W2 placement/cache profiles and paired measurements."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import ctypes
import json
import os
from pathlib import Path
import platform
import statistics
import shutil
import struct
import subprocess
import tempfile
import time

import scalability as s
import verify as v
from local12_qualification import Qualification, copy_run, fixture
from resident_recovery import checkpoint_inventory


def cpu_list(text):
    cpus = set()
    for part in text.strip().split(","):
        first, sep, last = part.partition("-")
        cpus.update(range(int(first), int(last) + 1) if sep else (int(first),))
    return cpus


def windows_topology():
    """Single processor-group experiment, using actual core/cache and CPU set records."""
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    pointer_size = ctypes.sizeof(ctypes.c_size_t)
    if pointer_size != 8:
        raise RuntimeError("32-bit topology reader unsupported")
    size = ctypes.c_uint32()
    query = kernel.GetLogicalProcessorInformationEx
    query.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32)]
    query.restype = ctypes.c_int
    query(0xffff, None, ctypes.byref(size))
    if not size.value:
        raise ctypes.WinError(ctypes.get_last_error())
    buf = ctypes.create_string_buffer(size.value)
    if not query(0xffff, buf, ctypes.byref(size)):
        raise ctypes.WinError(ctypes.get_last_error())
    cores, domains = [], []
    offset = 0

    def affinity(base, count):
        cpus = set()
        for i in range(count):
            mask, group = struct.unpack_from("<QH", buf, base + i * 16)
            if group:
                raise RuntimeError("multiple Windows processor groups are unsupported")
            cpus.update(index for index in range(64) if mask & (1 << index))
        return cpus

    while offset < size.value:
        kind, length = struct.unpack_from("<II", buf, offset)
        if length < 8 or offset + length > size.value:
            raise RuntimeError("invalid processor information record")
        base = offset + 8
        if kind == 0:
            count = struct.unpack_from("<H", buf, base + 22)[0]
            cores.append(affinity(base + 24, count))
        if kind == 2:
            level, _, _, cache_size, cache_type = struct.unpack_from("<BBHII", buf, base)
            if level == 3 and cache_type == 0:
                # The older Windows structure has one GROUP_AFFINITY at the
                # same offset. A zero GroupCount therefore means one mask.
                count = struct.unpack_from("<H", buf, base + 30)[0] or 1
                domains.append((cache_size, affinity(base + 32, count)))
        offset += length

    process = kernel.GetCurrentProcess
    process.restype = ctypes.c_void_p
    handle = process()
    process_mask, system_mask = ctypes.c_size_t(), ctypes.c_size_t()
    affinity_mask = kernel.GetProcessAffinityMask
    affinity_mask.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_size_t),
                              ctypes.POINTER(ctypes.c_size_t)]
    if not affinity_mask(handle, ctypes.byref(process_mask), ctypes.byref(system_mask)):
        raise ctypes.WinError(ctypes.get_last_error())
    permitted = {index for index in range(64)
                 if process_mask.value & system_mask.value & (1 << index)}
    query_sets = kernel.GetSystemCpuSetInformation
    query_sets.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.POINTER(ctypes.c_uint32),
                          ctypes.c_void_p, ctypes.c_uint32]
    query_sets.restype = ctypes.c_int
    query_sets(None, 0, ctypes.byref(size), handle, 0)
    if not size.value:
        raise ctypes.WinError(ctypes.get_last_error())
    cpu_sets = ctypes.create_string_buffer(size.value)
    if not query_sets(cpu_sets, size.value, ctypes.byref(size), handle, 0):
        raise ctypes.WinError(ctypes.get_last_error())
    observed_sets = []
    offset = 0
    while offset < size.value:
        length, kind = struct.unpack_from("<II", cpu_sets, offset)
        if length < 8 or offset + length > size.value:
            raise RuntimeError("invalid CPU set record")
        if kind == 0:
            identity, group, logical, core, llc, numa, efficiency, flags = struct.unpack_from(
                "<IHBBBBBB", cpu_sets, offset + 8)
            observed_sets.append(dict(id=identity, group=group, cpu=logical, core=core,
                                      llc=llc, numa=numa, efficiency=efficiency, flags=flags))
        offset += length
    permitted &= {row["cpu"] for row in observed_sets
                  if row["group"] == 0 and (not row["flags"] & 2 or row["flags"] & 4)}
    get_default = kernel.GetProcessDefaultCpuSets
    get_default.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32,
                            ctypes.POINTER(ctypes.c_uint32)]
    count = ctypes.c_uint32()
    initial = get_default(handle, None, 0, ctypes.byref(count))
    if not initial and ctypes.get_last_error() != 122:
        raise ctypes.WinError(ctypes.get_last_error())
    if count.value:
        default = (ctypes.c_uint32 * count.value)()
        if not get_default(handle, default, len(default), ctypes.byref(count)):
            raise ctypes.WinError(ctypes.get_last_error())
        permitted &= {row["cpu"] for row in observed_sets if row["id"] in default and row["group"] == 0}
    return cores, domains, permitted, observed_sets


def linux_topology():
    root = Path("/sys/devices/system/cpu")
    permitted = os.sched_getaffinity(0)
    cores, domains = set(), set()
    for index in sorted(permitted):
        cpu = root / f"cpu{index}"
        cores.add(frozenset(cpu_list((cpu / "topology/thread_siblings_list").read_text())))
        for cache in (cpu / "cache").glob("index*"):
            if (cache / "level").read_text().strip() != "3":
                continue
            size = (cache / "size").read_text().strip()
            if not size.endswith("K"):
                raise RuntimeError(f"unrecognized L3 size {size}")
            domains.add((int(size[:-1]) * 1024,
                         frozenset(cpu_list((cache / "shared_cpu_list").read_text()))))
    return list(cores), list(domains), permitted, None


def placements(cores, domains, permitted):
    """Derive named placements without assumptions about CPU numbering."""
    domains = sorted(domains, key=lambda group: group[0], reverse=True)
    if [size for size, _ in domains] != [96 << 20, 32 << 20]:
        raise RuntimeError("observed cache domains do not match Ryzen 9950X3D")
    chiplets = []
    for _, shared in domains:
        local = [sorted(core & permitted) for core in cores if core & shared]
        if len(local) != 8 or any(len(core) != 2 or not set(core) <= shared for core in local):
            raise RuntimeError("eight fully permitted SMT cores required per L3")
        chiplets.append(sorted(local))
    high, low = chiplets
    if set().union(*map(set, high)) & set().union(*map(set, low)):
        raise RuntimeError("overlapping L3 domains")
    flatten = lambda cores: [cpu for core in cores for cpu in core]
    one = lambda cores: [core[0] for core in cores]
    return {
        1: {"unpinned": []},
        8: {"unpinned": [], "l3-96": one(high), "l3-32": one(low),
            "split": one(high[:4] + low[:4])},
        16: {"unpinned": [], "physical": one(high + low),
             "l3-96-smt": flatten(high), "l3-32-smt": flatten(low)},
        32: {"unpinned": [], "smt": flatten(high + low)},
    }


def inventory(path):
    result = s.host_snapshot(path)
    try:
        topology = windows_topology() if os.name == "nt" else linux_topology()
        cores, domains, permitted, sets = topology
        result.update(physical_cores=[sorted(core) for core in sorted(cores, key=min)],
                      l3=[{"bytes": size, "cpus": sorted(cpus)} for size, cpus in domains],
                      permitted_cpus=sorted(permitted), windows_cpu_sets=sets)
        if Path("/.dockerenv").exists():
            raise RuntimeError("container topology is not a verified native chiplet placement")
        result["placements"] = placements(cores, domains, permitted)
    except (OSError, RuntimeError, ValueError, AttributeError) as error:
        result["placement_unavailable"] = str(error)
        result["placements"] = {count: {"unpinned": []} for count in (1, 8, 16, 32)}
    if os.name == "nt":
        for name, command in {
            "power_plan": ["powercfg", "/getactivescheme"],
            "memory_speed": ["powershell.exe", "-NoProfile", "-Command",
                             "Get-CimInstance Win32_PhysicalMemory | Select-Object Speed,ConfiguredClockSpeed | ConvertTo-Json -Compress"],
            "temperature": ["powershell.exe", "-NoProfile", "-Command",
                            "Get-CimInstance -Namespace root/wmi MSAcpi_ThermalZoneTemperature -ErrorAction Stop | Select-Object CurrentTemperature | ConvertTo-Json -Compress"],
        }.items():
            try:
                result[name] = subprocess.check_output(command, timeout=30, text=True, stderr=subprocess.STDOUT).strip()
            except (OSError, subprocess.SubprocessError) as error:
                result[name] = f"unavailable: {error}"
    result["hardware_counters"] = {
        counter: "unavailable unless separately recorded by native PMU profiler"
        for counter in ("IPC", "L1D MPKI", "L2 MPKI", "L3 MPKI", "DRAM bandwidth",
                        "per-core effective clocks", "throttling")
    }
    return result


@dataclass(frozen=True)
class Variant(s.Variant):
    cpus: tuple[int, ...] = ()
    profile: bool = False
    kernel: str | None = None
    deal_local_only: bool = False


COMPONENT_TIMERS = ("settlement_nanos", "terminal_nanos", "delta_emission_nanos",
                    "delta_lookup_nanos", "chunk_conversion_nanos")
COMPONENT_SITES = ("path", "action_values", "action_tokens", "delta_rows", "chunk_prefixes", "chunk_visits")
COMPONENT_FIELDS = (*COMPONENT_TIMERS, *(f"{site}_{suffix}" for site in COMPONENT_SITES
                    for suffix in ("requests", "requested_bytes", "capacity_growth_bytes")))


def component_profile(log, chunk_rows, required=False):
    """Match each supplementary record to the same worker's exact chunk receipt."""
    expected = {tuple(row[:3]) for row in chunk_rows}
    if len(expected) != len(chunk_rows):
        raise RuntimeError("duplicate base profile chunk")
    observed = {}
    for line in log.splitlines():
        if not line.startswith("WORKER_COMPONENTS "):
            continue
        tokens = line.split()
        identity = tuple(map(int, tokens[1:4]))
        fields = {}
        for token in tokens[4:]:
            name, value = token.split("=", 1)
            if name in fields or int(value) < 0:
                raise RuntimeError("invalid supplemental component field")
            fields[name] = int(value)
        if set(fields) != set(COMPONENT_FIELDS) or identity in observed:
            raise RuntimeError("incomplete or duplicate supplemental component record")
        observed[identity] = fields
    if not observed and not required:
        return None
    if set(observed) != expected:
        raise RuntimeError("supplemental records do not match every base profile chunk")
    total = {field: sum(row[field] for row in observed.values()) for field in COMPONENT_FIELDS}
    workers = {}
    for (_, _, worker), row in observed.items():
        worker_total = workers.setdefault(worker, dict.fromkeys(COMPONENT_FIELDS, 0))
        for field, value in row.items():
            worker_total[field] += value
    elapsed = 1000 * sum(row[6] for row in chunk_rows)
    assignment = 1000 * sum(row[7] for row in chunk_rows)
    lookup = 1000 * sum(row[8] for row in chunk_rows) + total["delta_lookup_nanos"]
    evaluation = total["settlement_nanos"] + total["terminal_nanos"]
    emission = total["delta_emission_nanos"] + total["chunk_conversion_nanos"]
    return {
        "chunks": len(observed), "totals": total, "workers": workers,
        "worker_chunk_elapsed_nanos": elapsed,
        "assignment_fraction": assignment / elapsed,
        "lookup_fraction_including_delta_read": lookup / elapsed,
        "direct_evaluation_fraction": evaluation / elapsed,
        "delta_emission_and_conversion_fraction": emission / elapsed,
        "residual_traversal_fraction": max(0, elapsed - assignment - lookup - evaluation - emission) / elapsed,
        "timing_note": "settlement and terminal accounting measured separately; delta emission excludes second regret lookup; residual includes other traversal and measurement overhead",
        "allocation_note": "instrumented explicit Vec capacity requests and observed growth only, not global heap calls or serde allocations; no allocator interception",
    }


class Experiment(s.Scalability):
    require_components = False

    def __init__(self, *args):
        super().__init__(*args)
        for row in self.observations:
            key = (row["start"], "sustained" if row["mode"] == "sustained" else "short")
            v.require_matching(row["state"], self.references.setdefault(key, row["state"]),
                               "resumed exact learning endpoint")

    def command(self, variant, label, arguments, run):
        for name in ("RINNEGAN_WORKER_CPUS", "RINNEGAN_WORKER_PROFILE", "RINNEGAN_EQUITY_KERNEL", "RINNEGAN_WORKER_DEAL_LOCAL_ONLY"):
            self.q.env.pop(name, None)
        self.q.env["RINNEGAN_WORKER_PLACEMENT_RECEIPT"] = "1"
        if variant.cpus:
            self.q.env["RINNEGAN_WORKER_CPUS"] = ",".join(map(str, variant.cpus))
        if variant.profile:
            self.q.env["RINNEGAN_WORKER_PROFILE"] = "1"
        if variant.kernel:
            self.q.env["RINNEGAN_EQUITY_KERNEL"] = variant.kernel
        if variant.deal_local_only:
            self.q.env["RINNEGAN_WORKER_DEAL_LOCAL_ONLY"] = "1"
        result = super().command(variant, label, arguments, run)
        if variant.cpus and result[1]["exit"] == 0 and "--additional-epochs" in arguments:
            epochs = arguments[arguments.index("--additional-epochs") + 1]
            if epochs:
                log = (self.q.path / f"{label}.log").read_text()
                if "WORKER_AFFINITY_RESTORE_FAILED" in log:
                    raise RuntimeError(f"{label}: worker affinity restoration failed")
                pins = [line.split()[1:] for line in log.splitlines() if line.startswith("WORKER_PIN ")]
                actual = {int(index): int(cpu) for index, cpu in pins}
                v.require_matching(len(pins), len(variant.cpus), "exact worker pin count")
                v.require_matching(actual, dict(enumerate(variant.cpus)), "effective worker affinity")
        return result

    def observe(self, variant, start, workers, mode, repeat, group):
        record = super().observe(variant, start, workers, mode, repeat, group)
        if record["status"] == "ok":
            if "placement_cpus" in record:
                v.require_matching(list(record["placement_cpus"]), list(variant.cpus), "resumed worker placement")
                v.require_matching(record["equity_kernel"], variant.kernel, "resumed equity kernel")
                v.require_matching(record.get("deal_local_only", False), variant.deal_local_only,
                                   "resumed deal-local cache mode")
            raw = json.loads((self.q.path / record["receipt"]).read_text())
            scratch = raw["peak_category_charge"]["workers"]
            table = raw["checkpoint_retained_cache_bytes"]
            if table > variant.cache_bytes:
                raise RuntimeError("actual cache allocation exceeded aggregate grant")
            # resident.rs accounts cache storage in cards, not workers.
            # Final persistence samples actual retained assignment tables.
            record.update(worker_scratch_bytes=scratch, assignment_table_bytes=table,
                          worker_plus_table_bytes=scratch + table,
                          worker_plus_table_mib=(scratch + table) / (1 << 20),
                          worker_plus_table_bytes_per_worker=(scratch + table) / workers,
                          cards_category_bytes=raw["peak_category_charge"]["cards"],
                          checkpoint_retained_stack_bytes=raw["checkpoint_retained_stack_bytes"],
                          environment_peak_bytes=raw["host_monitor"]["maximum_environment_charge_bytes"],
                          active_rate=raw["timings"]["timed"]["passes"] / record["timing_breakdown"]["active_seconds"],
                          command_rate=raw["timings"]["timed"]["passes"] / record["command_seconds"],
                          placement_cpus=variant.cpus, equity_kernel=variant.kernel,
                          deal_local_only=variant.deal_local_only)
            self.q.evidence.write_json("observations.json", self.observations)
        return record

    def profile(self, variant, count, label):
        start = s.STARTS[1]
        with tempfile.TemporaryDirectory(prefix="ryzen-profile-", dir=self.q.path) as directory:
            run = Path(directory) / "run"
            copy_run(self.sources[start], run)
            result = self.resume(variant, label, run, start, 10, count)
            if result["status"] != "ok":
                raise RuntimeError(f"F1 profile failed: {label}")
            receipt = result["receipt_label"]
            log = (self.q.path / f"{receipt}.log").read_text()
            rows = [list(map(int, line.split()[1:])) for line in log.splitlines()
                    if line.startswith("WORKER_CHUNK ")]
            if len(rows) != 640:
                raise RuntimeError(f"{label}: expected exactly 640 profiled chunks")
            workers = {}
            for row in rows:
                _, _, worker, begin, end, cpu, elapsed, assignment, lookup, scratch, output, table, hits, misses, deals, evictions, visits, entries, recompute, compute, feature, center = row
                data = workers.setdefault(worker, {"cpu_nanos": 0, "chunks": 0, "boundary_migrations": 0, "between_chunk_migrations": 0, "previous_cpu": None,
                    "cpus": set(), "chunk_micros": [], "assignment_micros": 0, "lookup_micros": 0,
                    "scratch_peak": 0, "chunk_output_peak": 0, "table_bytes": 0,
                    "hits": 0, "misses": 0, "deal_hits": 0, "evictions": 0, "visits": 0,
                    "entries_peak": 0, "recompute_misses": 0, "miss_compute_nanos": 0,
                    "feature_nanos": 0, "center_nanos": 0})
                data["cpu_nanos"] += cpu
                data["chunks"] += 1
                data["boundary_migrations"] += int(begin != end)
                if data["previous_cpu"] is not None:
                    data["between_chunk_migrations"] += int(data["previous_cpu"] != begin)
                data["previous_cpu"] = end
                data["cpus"].update((begin, end))
                data["chunk_micros"].append(elapsed)
                for key, value in (("assignment_micros", assignment), ("lookup_micros", lookup),
                                   ("hits", hits), ("misses", misses), ("deal_hits", deals),
                                   ("evictions", evictions), ("visits", visits), ("recompute_misses", recompute),
                                   ("miss_compute_nanos", compute), ("feature_nanos", feature), ("center_nanos", center)):
                    data[key] += value
                for key, value in (("scratch_peak", scratch), ("chunk_output_peak", output), ("table_bytes", table), ("entries_peak", entries)):
                    data[key] = max(data[key], value)
            for data in workers.values():
                data["cpus"] = sorted(data["cpus"])
                data.pop("previous_cpu")
                data["sampled_migrations_lower_bound"] = data["boundary_migrations"] + data["between_chunk_migrations"]
                data["recompute_nanos_per_miss"] = (data["miss_compute_nanos"] / data["recompute_misses"] if data["recompute_misses"] else None)
                times = sorted(data.pop("chunk_micros"))
                data["chunk_elapsed_total_micros"] = sum(times)
                data["p50_chunk_micros"] = statistics.median(times)
                data["p95_chunk_micros"] = times[(95 * len(times) + 99) // 100 - 1]
            cache_lines = [list(map(int, line.split()[1:])) for line in log.splitlines()
                           if line.startswith("WORKER_CACHE ")]
            total_time = sum(row[6] for row in rows)
            self.q.evidence.write_json(f"{label}.profile.json", {
                "workers": workers,
                "assignment_worker_time_fraction": sum(row[7] for row in rows) / total_time,
                "lookup_worker_time_fraction": sum(row[8] for row in rows) / total_time,
                "feature_worker_time_fraction": sum(row[20] for row in rows) / (1000 * total_time),
                "center_worker_time_fraction": sum(row[21] for row in rows) / (1000 * total_time),
                "miss_compute_worker_time_fraction": sum(row[19] for row in rows) / (1000 * total_time),
                "table_reset_and_init_micros": sum(row[2] for row in cache_lines),
                "cache_object_creations": result["state"]["timings"]["timed"]["cache_allocations"],
                "cache_reset_calls": len(cache_lines) - result["state"]["timings"]["timed"]["cache_allocations"],
                "table_initialization_reserved_bytes": sum(row[3] for row in cache_lines if row[0] == start),
                "table_reset_reserved_bytes": sum(row[3] for row in cache_lines if row[0] != start),
                "table_traffic_note": "logical reserved bytes reset/initialized; actual touched/cache-line/DRAM traffic unavailable",
                "allocation_note": "cache object creations exact; full heap allocations per chunk not instrumented",
                "recompute_nanos_per_pass": sum(row[19] for row in rows) / (10 * s.EPOCH),
                "slowest_worker_chunk_elapsed_micros": max(data["chunk_elapsed_total_micros"] for data in workers.values()),
                "worker_imbalance_micros": max(data["chunk_elapsed_total_micros"] for data in workers.values())
                    - statistics.median(data["chunk_elapsed_total_micros"] for data in workers.values()),
                "barrier_note": "worker imbalance proxy and slowest chunk reported; direct barrier tail not instrumented",
                "cache_miss_note": "recompute_misses is actual miss compute count when cache.assign executes; legacy zero oracle bypasses the table and all four deal entries",
                "timings": result["state"]["timings"],
                "coordinator_samples": [line for line in log.splitlines() if line.startswith("COORDINATOR_")],
                "boundary": s.exact_boundary(result["state"]),
                "software_components": component_profile(log, rows, self.require_components),
                "deal_local_only": variant.deal_local_only,
                "raw_receipt": receipt,
            })
            return s.exact_boundary(result["state"])


def variant(binary, count, name, cpus, kib=1024, profile=False, kernel=None, deal_local_only=False):
    if deal_local_only and kib:
        raise ValueError("deal-local-only requires zero heap assignment cache")
    return Variant(name, binary, "w2", cache_bytes=count * kib * 1024,
                   detailed_profile=profile, cpus=tuple(cpus), profile=profile, kernel=kernel,
                   deal_local_only=deal_local_only)


def require_ok(row):
    if row["status"] != "ok":
        raise RuntimeError(f"failed F trial: {row}")
    return row


def paired_stats(rows, control, candidate):
    base = sorted((r for r in rows if r["variant"] == control), key=lambda r: r["repeat"])
    trial = sorted((r for r in rows if r["variant"] == candidate), key=lambda r: r["repeat"])
    if not base or len(base) != len(trial):
        raise RuntimeError("incomplete matched pairs")
    ratios = [b["rate"] / a["rate"] for a, b in zip(base, trial)]
    active_ratios = [b["active_rate"] / a["active_rate"] for a, b in zip(base, trial)]
    command_ratios = [b["command_rate"] / a["command_rate"] for a, b in zip(base, trial)]
    peak_ratios = [b["os_process_peak_bytes"] / a["os_process_peak_bytes"] for a, b in zip(base, trial)]
    memory_ratios = [b["worker_plus_table_bytes"] / a["worker_plus_table_bytes"]
                     for a, b in zip(base, trial)]
    mib_deltas = [b["worker_plus_table_mib"] - a["worker_plus_table_mib"] for a, b in zip(base, trial)]
    return dict(pairs=ratios, median=statistics.median(ratios), spread=[min(ratios), max(ratios)],
                throughput_gain_percent=(statistics.median(ratios) - 1) * 100,
                active_ratios=active_ratios, active_median_ratio=statistics.median(active_ratios),
                command_ratios=command_ratios, command_median_ratio=statistics.median(command_ratios),
                speed_consistent=min(active_ratios) > 1, peak_ratios=peak_ratios,
                peak_growth_percent=(statistics.median(peak_ratios) - 1) * 100,
                worker_plus_table_ratios=memory_ratios,
                worker_plus_table_reduction_percent=(1 - statistics.median(memory_ratios)) * 100,
                worker_plus_table_delta_mib=statistics.median(mib_deltas),
                memory_consistent=max(memory_ratios) < 1,
                control_median_rate=statistics.median(row["rate"] for row in base),
                trial_median_rate=statistics.median(row["rate"] for row in trial))


def pmu_profile(experiment, trial):
    """Separate short native Windows ETW counter profile; never modify another trace."""
    q = experiment.q
    if os.name != "nt":
        q.evidence.write_json("pmu-receipt.json", {"status": "unavailable", "reason": "Windows ETW only"})
        return
    receipt = {"status": "unavailable", "sources": {}, "reference":
               "https://learn.microsoft.com/en-us/windows-hardware/test/wpt/recording-pmu-events"}
    def command(args):
        result = subprocess.run(args, capture_output=True, text=True, timeout=60)
        return {"argv": args, "exit": result.returncode, "stdout": result.stdout, "stderr": result.stderr}
    try:
        for name, args in (
            ("uProf", ["where.exe", "AMDuProfCLI.exe"]),
            ("sources", ["wpr.exe", "-pmcsources"]),
            ("sessions", ["wpr.exe", "-pmcsessions"]),
            ("loggers", ["xperf.exe", "-loggers"]),
        ):
            receipt["sources"][name] = command(args)
        loggers = receipt["sources"]["loggers"]
        if loggers["exit"] or "No Active Loggers" not in loggers["stdout"]:
            receipt["reason"] = "ETW logger already active or unverifiable; left unchanged"
            return
        etl = str(q.path / "pmu-raw.etl")
        receipt["start"] = command(["xperf.exe", "-on", "PROC_THREAD+LOADER+CSWITCH",
            "-pmc", "InstructionRetired,TotalCycles,DcacheMisses,CacheMisses", "CSWITCH", "strict",
            "-f", etl])
        if receipt["start"]["exit"]:
            receipt["reason"] = "ETW strict PMU start refused; see native command output"
            return
        try:
            endpoint = experiment.profile(trial, 16, "pmu-profile")
            receipt["boundary"] = endpoint
        finally:
            # This session was started by this function, and only this session
            # is stopped. Preserve the raw trace even if profiling failed.
            receipt["stop"] = command(["xperf.exe", "-stop"])
        if receipt["stop"]["exit"]:
            receipt["reason"] = "ETW trace stop failed; inspect native receipt"
            return
        summary = q.path / "pmu-counters.txt"
        with summary.open("w", encoding="utf-8") as file:
            analyze = subprocess.run(["xperf.exe", "-i", etl, "-a", "pmc"],
                stdout=file, stderr=subprocess.PIPE, text=True, timeout=180)
        receipt["analyze"] = {"exit": analyze.returncode, "stderr": analyze.stderr,
                              "summary": summary.name}
        receipt["status"] = "captured" if not analyze.returncode else "capture-only"
        receipt["limitations"] = ("Counter names are provider labels, not verified per-level cache events; "
                                  "trace covers the entire resume and includes restoration/persistence. "
                                  "L2/L3-specific misses and DRAM bandwidth unavailable.")
    except (OSError, subprocess.SubprocessError) as error:
        receipt["reason"] = str(error)
    finally:
        q.evidence.write_json("pmu-receipt.json", receipt)


def verify_parity(experiment, groups, label):
    """Fixed 384-pass diagnostic checkpoint: cancellation, restart, policy."""
    q = experiment.q
    for name in ("RINNEGAN_WORKER_CPUS", "RINNEGAN_WORKER_PROFILE", "RINNEGAN_EQUITY_KERNEL", "RINNEGAN_WORKER_DEAL_LOCAL_ONLY"):
        q.env.pop(name, None)
    with tempfile.TemporaryDirectory(prefix="ryzen-parity-", dir=q.path) as directory:
        root = Path(directory)
        config, source = fixture(root / "fixture", q.model, epoch=s.EPOCH, checkpoint_every=1)
        q.successful(q.train(label + "-initial", config, s.EPOCH, s.EPOCH))
        reference = None
        for index, (count, trial) in enumerate(groups):
            name = f"{label}-{index}-{count}-{trial.name}"
            run = root / f"case-{index}"
            copy_run(source, run)
            options = ["--workers", count, "--worker-variant", "w2", "--aggregate-cache-bytes",
                       trial.cache_bytes, "--checkpoint-every-epochs", 1]
            args = ["resume", "--run", run, "--additional-epochs", 1, *options]
            # Kill at a deterministic mid-epoch signal on the small diagnostic
            # fixture, then prove committed segments are unchanged before retry.
            env = q.env.copy()
            for key in ("RINNEGAN_WORKER_CPUS", "RINNEGAN_WORKER_PROFILE", "RINNEGAN_EQUITY_KERNEL", "RINNEGAN_WORKER_DEAL_LOCAL_ONLY"):
                env.pop(key, None)
            if trial.cpus:
                env["RINNEGAN_WORKER_CPUS"] = ",".join(map(str, trial.cpus))
            if trial.kernel:
                env["RINNEGAN_EQUITY_KERNEL"] = trial.kernel
            if trial.deal_local_only:
                env["RINNEGAN_WORKER_DEAL_LOCAL_ONLY"] = "1"
            env["RINNEGAN_EPOCH_FAILPOINT"] = "after-first-result"
            before = checkpoint_inventory(run)
            command = [str(trial.executable), *map(str, args)]
            log = q.path / f"{name}-kill.log"
            started = time.monotonic()
            with log.open("wb") as stream, subprocess.Popen(command, cwd=run, env=env,
                    stdout=stream, stderr=subprocess.STDOUT) as child:
                try:
                    while b"EPOCH_FAILPOINT after-first-result" not in log.read_bytes():
                        if child.poll() is not None or time.monotonic() - started > 60:
                            raise RuntimeError(f"{name}: mid-epoch interruption not reached")
                        time.sleep(0.02)
                    child.kill()
                    status = child.wait(timeout=10)
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=10)
            v.require_matching(checkpoint_inventory(run), before, "interrupted epoch durable files")
            q.evidence.write_json(f"{name}-kill.json", {"argv": command, "exit": status,
                        "kernel": trial.kernel, "cpus": trial.cpus, "checkpoint_inventory": before})
            snapshots = []
            for step in (2, 3):
                state, receipt = experiment.command(trial, f"{name}-retry-{step}", args, run)
                checked = Qualification.boundary(state, receipt, s.EPOCH * step, s.EPOCH)
                snapshots.append(s.exact_boundary(q.successful(checked)))
            # The normal reader does not need the experimental kernel or affinity.
            control = variant(trial.executable, count, "reader", [])
            state, receipt = experiment.command(control, f"{name}-zero",
                                ["resume", "--run", run, "--additional-epochs", 0], run)
            q.successful(Qualification.boundary(state, receipt, s.EPOCH * 3, s.EPOCH))
            v.require_matching(s.exact_boundary(state), snapshots[-1], "placement-independent restore")
            policy = q.export(f"{name}-policy", run, s.EPOCH * 3)
            v.require_matching(policy["status"], "ok", "policy export")
            snapshots.append({"policy_sha256": policy["sha256"]})
            if reference is None:
                reference = snapshots
            v.require_matching(snapshots, reference, "kernel/placement exact restart and policy bytes")
        q.evidence.write_json(f"{label}-parity.json", {"cases": len(groups), "reference": reference})


def benchmark_kernels(q, example, model):
    """Same captured canonical corpus keys and deterministic feature draws."""
    seed = json.loads((model / "manifest.json").read_text())["seed"]
    names = ("baseline", "portable", "avx2", "avx512")
    reference = None
    results = []
    skipped = {}
    for repetition in range(1, 4):
        order = names if repetition % 2 else tuple(reversed(names))
        for name in order:
            if name in skipped:
                continue
            env = os.environ.copy()
            env.pop("RINNEGAN_EQUITY_KERNEL", None)
            if name != "baseline":
                env["RINNEGAN_EQUITY_KERNEL"] = name
            command = [str(example.resolve()), str(seed)]
            result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=300)
            q.evidence.write_json(f"kernel-{name}-{repetition}.command.json", {
                "argv": command, "kernel": name, "exit": result.returncode,
                "stdout": result.stdout, "stderr": result.stderr,
            })
            if result.returncode:
                if name in ("avx2", "avx512") and "UnsupportedKernel" in result.stderr:
                    skipped[name] = result.stderr.strip()
                    continue
                raise RuntimeError(f"kernel microbenchmark failed: {name}: {result.stderr}")
            record = json.loads(result.stdout)
            signature = (record["inputs_blake3"], record["outputs_blake3"])
            if reference is None:
                reference = signature
            v.require_matching(signature, reference, "kernel bitwise feature parity")
            feature_times = {row["street"]: row["elapsed_nanos"] / row["count"] for row in record["records"]}
            results.append(dict(name=name, repetition=repetition, feature_nanos=feature_times, **record))
    q.evidence.write_json("kernel-microbenchmark.json", {
        "example_sha256": v.sha256(example), "results": results, "skipped": skipped,
        "medians_nanos": {
            name: {street: statistics.median(row["feature_nanos"][street]
                                    for row in results if row["name"] == name)
                   for street in ("Flop", "Turn", "River")}
            for name in names if name not in skipped},
        "cycles_per_item": "unavailable: native PMU counters not exposed by this harness",
    })
    return [name for name in names if name not in ("baseline", *skipped)]


@dataclass(frozen=True)
class Finalist:
    workers: int
    trial: Variant
    claims: tuple[str, ...]
    screened_receipt: str


def screen_claims(row, control):
    if (row["active_rate"] < control["active_rate"] * 0.97
            or row["os_process_peak_bytes"] > control["os_process_peak_bytes"] * 1.03):
        return ()
    claims = []
    if row["active_rate"] >= control["active_rate"] * 1.05:
        claims.append("speed")
    if row["worker_plus_table_bytes"] <= control["worker_plus_table_bytes"] * 0.80:
        claims.append("memory")
    return tuple(claims)


def finalist_screen(experiment, binary, matrix, kernels, prior, slot_bytes):
    q = experiment.q
    experiment.verify_starting_boundaries(variant(binary, 16, "control", []), reuse=prior is not None)
    finalists = []
    placements_screen = {}
    placement_cases = {}
    caches_screen = {}
    unavailable_placements = []
    cache_profile_reference = None
    for count, options in matrix.items():
        placement_rows = []
        for name, cpus in options.items():
            trial = variant(binary, count, name, cpus)
            row = experiment.observe(trial, s.STARTS[1], count, "same", 1, "placement")
            if row["status"] != "ok" and cpus:
                logs = q.path.glob(f"placement-{name}-{s.STARTS[1]}-{count}-same-1*-timed*.log")
                if any("WORKER_PLACEMENT_FAILED" in log.read_text(errors="replace") for log in logs):
                    unavailable_placements.append(dict(workers=count, placement=name, row=row))
                    q.evidence.write_json("unavailable-placements.json", unavailable_placements)
                    continue
            placement_rows.append((trial, require_ok(row)))
        placements_screen[count] = [row for _, row in placement_rows]
        placement_cases[count] = placement_rows
    for count, placement_rows in placement_cases.items():
        control = placement_rows[0][1]
        pool = list(placement_rows[1:])
        if count in (16, 32):
            best_placement, _ = max(placement_rows, key=lambda cell: cell[1]["active_rate"])
            best_cpus = best_placement.cpus
            cache_rows = []
            for kib in (0, 64, 256, 512, 1024):
                trial = variant(binary, count, f"cache-{kib}", best_cpus, kib, deal_local_only=kib == 0)
                row = require_ok(experiment.observe(trial, s.STARTS[1], count, "same", 1, "cache"))
                profile_label = f"cache-profile-{count}-{kib}"
                profile_path = q.path / f"{profile_label}.profile.json"
                if not prior or not profile_path.is_file():
                    endpoint = experiment.profile(variant(binary, count, trial.name, best_cpus, kib, profile=True, deal_local_only=kib == 0),
                                                  count, profile_label)
                else:
                    endpoint = json.loads(profile_path.read_text())["boundary"]
                if cache_profile_reference is None:
                    cache_profile_reference = endpoint
                v.require_matching(endpoint, cache_profile_reference, "cache profile exact learning endpoint")
                if slot_bytes:
                    row["logical_cache_capacity_per_worker"] = kib * 1024 // slot_bytes
                    expected = row["logical_cache_capacity_per_worker"] * slot_bytes * count
                    v.require_matching(row["assignment_table_bytes"], expected, "native table reserved capacity")
                cache_rows.append((trial, row))
            caches_screen[count] = [row for _, row in cache_rows]
            pool.extend(cache_rows)
            placed_control = cache_rows[-1][1]
            kernel_rows = []
            for kernel in kernels:
                trial = variant(binary, count, f"kernel-{kernel}", best_cpus, kernel=kernel)
                kernel_rows.append((trial, require_ok(experiment.observe(
                    trial, s.STARTS[1], count, "same", 1, "kernel"))))
            pool.extend(kernel_rows)
            kernel_winner = None
            if kernel_rows:
                best_kernel = max(kernel_rows, key=lambda cell: cell[1]["active_rate"])
                # Prefer portable when within 3% of the fastest screened kernel.
                portable = next((cell for cell in kernel_rows if cell[0].kernel == "portable"), None)
                if portable and portable[1]["active_rate"] >= best_kernel[1]["active_rate"] * 0.97:
                    best_kernel = portable
                if best_kernel[1]["active_rate"] >= placed_control["active_rate"] * 1.05:
                    kernel_winner = best_kernel[0].kernel
            speed_cache = max(cache_rows, key=lambda cell: cell[1]["active_rate"])
            if speed_cache[1]["active_rate"] < placed_control["active_rate"] * 1.05:
                speed_cache = cache_rows[-1]
            memory_caches = [cell for cell in cache_rows if "memory" in screen_claims(cell[1], control)]
            configurations = [("speed", speed_cache)]
            if memory_caches:
                configurations.append(("memory", min(memory_caches,
                    key=lambda cell: (cell[1]["worker_plus_table_bytes"], -cell[1]["active_rate"]))))
            for claim, (cache_trial, _) in configurations:
                trial = variant(binary, count, f"{claim}-combined", best_cpus,
                                cache_trial.cache_bytes // (count * 1024), kernel=kernel_winner,
                                deal_local_only=cache_trial.deal_local_only)
                # Isolated rows already expose unchanged combinations.
                if any((old.cpus, old.cache_bytes, old.kernel, old.deal_local_only)
                       == (trial.cpus, trial.cache_bytes, trial.kernel, trial.deal_local_only)
                       for old, _ in pool):
                    continue
                pool.append((trial, require_ok(experiment.observe(
                    trial, s.STARTS[1], count, "same", 1, "combined"))))
        eligible = [(trial, row) for trial, row in pool if screen_claims(row, control)
                    and (trial.cpus or trial.cache_bytes != count * 1024 * 1024 or trial.kernel)]
        speed = [cell for cell in eligible if "speed" in screen_claims(cell[1], control)]
        memory = [cell for cell in eligible if "memory" in screen_claims(cell[1], control)]
        chosen = []
        if speed:
            top = max(speed, key=lambda cell: cell[1]["active_rate"])
            equivalent = [cell for cell in speed if cell[1]["active_rate"] >= top[1]["active_rate"] * 0.97]
            chosen.append(min(equivalent, key=lambda cell: (
                int(bool(cell[0].cpus)) + int(cell[0].cache_bytes != count * 1024 * 1024)
                + int(cell[0].kernel not in (None, "portable")), -cell[1]["active_rate"])))
        if memory:
            chosen.append(min(memory, key=lambda cell: (cell[1]["worker_plus_table_bytes"], -cell[1]["active_rate"])))
        selected = set()
        for trial, row in chosen:
            configuration = (trial.cpus, trial.cache_bytes, trial.kernel, trial.deal_local_only)
            if configuration in selected:
                continue
            selected.add(configuration)
            claims = screen_claims(row, control)
            title = "+".join(claims)
            # Distinct speed and memory picks must have distinct cell labels.
            name = f"finalist-{title}-{len(selected)}"
            chosen_trial = variant(binary, count, name, trial.cpus,
                                   trial.cache_bytes // (count * 1024), kernel=trial.kernel,
                                   deal_local_only=trial.deal_local_only)
            finalists.append(Finalist(count, chosen_trial, claims, row["receipt"]))
            for removal in ablations(binary, count, chosen_trial):
                require_ok(experiment.observe(removal, s.STARTS[1], count, "same", 1, "ablation"))
    single = placements_screen[1][0]["active_rate"]
    q.evidence.write_json("placement-summary.json", {
        str(count): [{"name": row["variant"], "rate": row["active_rate"],
                      "speedup_vs_one": row["active_rate"] / single,
                      "gain_vs_matched_unpinned": row["active_rate"] / rows[0]["active_rate"] - 1}
                     for row in rows] for count, rows in placements_screen.items()})
    equal = [(16, caches_screen[16][-1]), (32, caches_screen[32][3])]
    q.evidence.write_json("equal-aggregate-cache-summary.json", {
        str(count): {"rate": row["active_rate"], "table_bytes": row["assignment_table_bytes"],
                     "worker_plus_table_mib": row["worker_plus_table_mib"]} for count, row in equal})
    q.evidence.write_json("observations.json", experiment.observations)
    return finalists


def ablations(binary, count, trial):
    kib = trial.cache_bytes // (count * 1024)
    if trial.cpus:
        yield variant(binary, count, trial.name + "-without-placement", [], kib, kernel=trial.kernel,
                      deal_local_only=trial.deal_local_only)
    if kib != 1024:
        yield variant(binary, count, trial.name + "-without-cache-change", trial.cpus, kernel=trial.kernel)
    if trial.kernel:
        yield variant(binary, count, trial.name + "-without-kernel", trial.cpus, kib,
                      deal_local_only=trial.deal_local_only)


def save_finalists(q, finalists):
    q.evidence.write_json("screen-finalists.json", [
        {"workers": item.workers, "name": item.trial.name, "cpus": item.trial.cpus,
         "aggregate_cache_bytes": item.trial.cache_bytes, "kernel": item.trial.kernel,
         "deal_local_only": item.trial.deal_local_only,
         "claims": item.claims, "screened_receipt": item.screened_receipt}
        for item in finalists])


def load_finalists(path, experiment, binary, matrix):
    screened = path.parent
    source = json.loads((screened / "qualification-inputs.json").read_text())
    v.require_matching(source["executable_sha256"], v.sha256(binary), "screened binary identity")
    v.require_matching(source["model_components"], v.artifact_component_bytes(experiment.q.model), "screened artifact identity")
    v.require_matching(json.loads((screened / "source-inventories.json").read_text()),
                       {str(k): value for k, value in experiment.original.items()}, "screened checkpoint inventories")
    result = []
    for row in json.loads(path.read_text()):
        count = row["workers"]
        if row["cpus"] not in matrix[count].values():
            raise RuntimeError("screened CPU placement no longer matches effective topology")
        trial = variant(binary, count, row["name"], row["cpus"],
                        row["aggregate_cache_bytes"] // (count * 1024), kernel=row["kernel"],
                        deal_local_only=row.get("deal_local_only", False))
        result.append(Finalist(count, trial, tuple(row["claims"]), row["screened_receipt"]))
    return result


def correct_zero_cache(experiment, binary, screen_receipts):
    """Correct F3 zero-table cells while preserving the original oracle measurements."""
    q = experiment.q
    screen_path = screen_receipts.parent
    previous = json.loads((screen_path / "qualification-inputs.json").read_text())
    v.require_matching(previous["model_components"], v.artifact_component_bytes(q.model),
                       "original screen artifact identity")
    v.require_matching(json.loads((screen_path / "source-inventories.json").read_text()),
                       {str(key): rows for key, rows in experiment.original.items()},
                       "immutable original F3 archive inputs")
    previous_rows = json.loads((screen_path / "observations.json").read_text())
    matrix = json.loads((q.path / "ryzen-hardware.json").read_text())["placements"]
    original_matrix = json.loads((screen_path / "ryzen-hardware.json").read_text())["placements"]
    v.require_matching(matrix, original_matrix, "original F3 verified placements")
    results = []
    profile_reference = None
    for count in (16, 32):
        placed = next(row for row in previous_rows if row["group"] == "cache"
                      and row["workers"] == count and row["variant"] == "cache-1024")
        legacy = next(row for row in previous_rows if row["group"] == "cache"
                      and row["workers"] == count and row["variant"] == "cache-0")
        cpus = placed["placement_cpus"]
        if cpus not in matrix[str(count)].values():
            raise RuntimeError("original F3 best placement is no longer available")
        baseline = variant(binary, count, "matched-unpinned", [])
        retained = variant(binary, count, "placed-1mib", cpus)
        corrected = variant(binary, count, "table-zero-deal-local", cpus, 0, deal_local_only=True)
        reference, placed_control, trial = [
            require_ok(experiment.observe(candidate, s.STARTS[1], count, "same", 1, "corrected-zero"))
            for candidate in (baseline, retained, corrected)
        ]
        for row in (reference, placed_control, trial):
            v.require_matching(row["state"], placed["state"], "corrected F3 exact archive learning endpoint")
        v.require_matching(trial["assignment_table_bytes"], 0, "deal-local-only heap table bytes")
        timing = trial["timings"]["timed"]
        if timing["cache_hits"] or timing["cache_evictions"] or not timing["deal_cache_hits"]:
            raise RuntimeError("zero-table trial did not retain only the deal-local entries")
        profile_label = f"corrected-zero-profile-{count}"
        profile_endpoint = experiment.profile(variant(binary, count, corrected.name, cpus, 0,
                                                       profile=True, deal_local_only=True), count, profile_label)
        v.require_matching(profile_endpoint["logical_digest"],
            "2cffdc365344fc0229da02488f1672ee14277af1abe46cceb672ad155005c899",
            "corrected F3 archived profile endpoint")
        if profile_reference is None:
            profile_reference = profile_endpoint
        v.require_matching(profile_endpoint, profile_reference, "corrected F3 profile parity")
        profile = json.loads((q.path / f"{profile_label}.profile.json").read_text())
        workers = profile["workers"].values()
        hits = sum(worker["hits"] for worker in workers)
        deal_hits = sum(worker["deal_hits"] for worker in workers)
        misses = sum(worker["recompute_misses"] for worker in workers)
        if hits or not deal_hits or not misses or any(worker["table_bytes"] for worker in workers):
            raise RuntimeError("zero-table profile lacks actual retained-deal telemetry")
        results.append({
            "workers": count, "placement": cpus,
            "original_fully_uncached_rate": legacy["rate"],
            "matched_unpinned_control": reference["receipt"],
            "matched_unpinned_rate": reference["rate"],
            "placed_table_control": placed_control["receipt"],
            "placed_table_rate": placed_control["rate"],
            "corrected_zero_receipt": trial["receipt"],
            "corrected_zero_rate": trial["rate"],
            "gain_vs_matched_unpinned_percent": (trial["rate"] / reference["rate"] - 1) * 100,
            "gain_vs_placed_table_percent": (trial["rate"] / placed_control["rate"] - 1) * 100,
            "worker_plus_table_reduction_pct": (1 - trial["worker_plus_table_bytes"] / reference["worker_plus_table_bytes"]) * 100,
            "profile": profile_label + ".profile.json",
            "heap_table_bytes": 0, "table_hits": hits, "deal_hits": deal_hits, "recomputations": misses,
            "screen_claims": screen_claims(trial, reference),
        })
        q.evidence.write_json("corrected-zero-summary.json", {
            "previous_screen_binary": previous["executable_sha256"],
            "current_experiment_binary": v.sha256(binary),
            "old_zero_label": "fully uncached oracle; bypassed four deal-local entries; not the F3 disabled-table result",
            "rows": results,
        })
    verify_parity(experiment, [(16, variant(binary, 16, "control", [])), *[
        (item["workers"], variant(binary, item["workers"], "zero-deal", item["placement"], 0, deal_local_only=True))
        for item in results]], "corrected-zero")
    experiment.verify_sources()


def noisy(decision, mode):
    measures = [decision["active_ratios"], decision["worker_plus_table_ratios"]]
    if mode != "same":
        measures.append(decision["command_ratios"])
    return any(min(ratios) < 1 < max(ratios) for ratios in measures)


def confirm_finalists(experiment, binary, finalists, source_receipts):
    q = experiment.q
    comparisons = []
    modes = ((s.STARTS[0], "same"), (s.STARTS[1], "same"),
             (s.STARTS[0], "restart"), (s.STARTS[1], "restart"),
             (s.STARTS[0], "sustained"))
    for count in sorted({item.workers for item in finalists}):
        controls = variant(binary, count, "control", [])
        trials = [item.trial for item in finalists if item.workers == count]
        variants = (controls, *trials)
        for start, mode in modes:
            rows = experiment.run_group(variants, (start,), (count,), (mode,), 3, "confirm")
            decisions = [paired_stats(rows, controls.name, trial.name) for trial in trials]
            if any(noisy(decision, mode) for decision in decisions):
                rows = experiment.run_group(variants, (start,), (count,), (mode,), 7, "confirm")
                decisions = [paired_stats(rows, controls.name, trial.name) for trial in trials]
            comparisons.extend(dict(workers=count, variant=trial.name, start=start, mode=mode, **decision)
                               for trial, decision in zip(trials, decisions))
            q.evidence.write_json("confirmation.json", comparisons)
    decisions = []
    for item in finalists:
        rows = [row for row in comparisons if row["workers"] == item.workers and row["variant"] == item.trial.name]
        active = [row for row in rows if row["mode"] == "same"]
        throughput_safe = all(row["active_median_ratio"] >= 0.97 and
                              (row["mode"] == "same" or row["command_median_ratio"] >= 0.97) for row in rows)
        memory_safe = all(max(row["peak_ratios"]) <= 1.03 for row in rows)
        speed = throughput_safe and memory_safe and all(
            row["active_median_ratio"] >= 1.05 and row["speed_consistent"] for row in active)
        memory = throughput_safe and memory_safe and all(
            row["worker_plus_table_reduction_percent"] >= 20 and row["memory_consistent"] for row in rows)
        decisions.append(dict(workers=item.workers, variant=item.trial.name, speed_gate=speed,
                              memory_gate=memory, throughput_safe=throughput_safe,
                              process_peak_safe=memory_safe, unresolved_direction=any(noisy(row, row["mode"]) for row in rows)
                              and not (speed or memory)))
    q.evidence.write_json("decisions.json", decisions)

    # Reuse the paired controls where available; measure other baseline counts
    # once for sustained scaling, and the previous 16-worker restart if absent.
    def observations(count, label, start, mode):
        return [row for row in experiment.observations if row["workers"] == count and row["variant"] == label
                and row["start"] == start and row["mode"] == mode and row["status"] == "ok"]
    def baseline(count, start, mode):
        rows = observations(count, "control", start, mode)
        if not rows:
            rows = [require_ok(experiment.observe(variant(binary, count, "control", []), start,
                                                   count, mode, 1, "prior-control"))]
        return statistics.median(row["rate"] for row in rows)
    sustained = [{"workers": count, "variant": "control", "rate": baseline(count, s.STARTS[0], "sustained")}
                 for count in (1, 8, 16, 32)]
    prior_sustained = sustained[-1]["rate"]
    prior_restart = {start: baseline(16, start, "restart") for start in s.STARTS}
    candidate_rates = []
    for item, gate in zip(finalists, decisions):
        cells = [row for row in comparisons if row["workers"] == item.workers and row["variant"] == item.trial.name]
        for cell in cells:
            if cell["mode"] == "restart":
                prior_rate = prior_restart[cell["start"]]
            elif cell["mode"] == "sustained":
                prior_rate = prior_sustained
            else:
                continue
            row = dict(workers=item.workers, variant=item.trial.name, start=cell["start"], mode=cell["mode"],
                       rate=cell["trial_median_rate"], ratio_vs_previous_best=cell["trial_median_rate"] / prior_rate,
                       speed_gate=gate["speed_gate"], memory_gate=gate["memory_gate"])
            candidate_rates.append(row)
            if cell["mode"] == "sustained" and (gate["speed_gate"] or gate["memory_gate"]):
                sustained.append(row)
    best = max(row["rate"] for row in sustained)
    qualified = [row for row in candidate_rates if row["speed_gate"] or row["memory_gate"]]
    restart_recommendations = {}
    for start, prior_rate in prior_restart.items():
        feasible = [{"workers": 16, "variant": "control", "rate": prior_rate}]
        feasible.extend(row for row in qualified if row["mode"] == "restart" and row["start"] == start
                        and row["ratio_vs_previous_best"] >= 0.97)
        fastest = max(row["rate"] for row in feasible)
        near_best = [row for row in feasible if row["rate"] >= fastest * 0.97]
        # Favor the smaller worker count when restart-inclusive results are
        # within the frozen 3% throughput margin.
        restart_recommendations[start] = min(near_best, key=lambda row: (row["workers"], -row["rate"]))
    sustained_recommendation = min((row for row in sustained if row["rate"] >= best * 0.97),
                                   key=lambda row: (row["workers"], -row["rate"]))
    q.evidence.write_json("worker-recommendations.json", {
        "sustained_rates": sustained, "previous_best_sustained_rate": prior_sustained,
        "previous_best_restart_rates": prior_restart, "candidate_comparisons": candidate_rates,
        "qualified_candidates": qualified,
        "speed_candidates": [row for row in qualified if row["speed_gate"]],
        "memory_candidates": [row for row in qualified if row["memory_gate"]],
        "short_restart_recommendations": restart_recommendations,
        "smallest_sustained_workers_within_3_percent": sustained_recommendation["workers"],
        "sustained_recommendation": sustained_recommendation,
        "fastest_sustained": max(sustained, key=lambda row: row["rate"])})
    source_counters = {start: json.loads((source_receipts / f"source-control-{start}.state.json").read_text())
                       for start in s.STARTS}
    def action_slots(state):
        return sum(street["action_slots"] for street in state["counters"]["streets"])
    for row in experiment.observations:
        initial = source_counters[row["start"]] if row["mode"] == "sustained" else experiment.references.get((row["start"], "warmup"))
        if initial is None:
            continue
        actions = action_slots(row["state"]) - action_slots(initial)
        row["timed_action_slots"] = actions
        row["active_actions_per_second"] = actions / row["timing_breakdown"]["active_seconds"]
        row["command_actions_per_second"] = actions / row["command_seconds"]
    q.evidence.write_json("observations.json", experiment.observations)
    experiment.verify_sources()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("out", "binary", "one-million", "ten-million", "model-directory"):
        parser.add_argument("--" + name, type=Path, required=True)
    parser.add_argument("--phase", choices=("inventory", "profiles", "pmu", "kernels", "screen", "zero-deal-only", "confirm", "all"), default="all")
    parser.add_argument("--screen-receipts", type=Path, help="frozen screen-finalists.json from the screen phase")
    parser.add_argument("--kernel-example", type=Path, help="compiled release example for corpus kernel microbenchmark")
    parser.add_argument("--kernel-receipts", type=Path, help="kernel-microbenchmark.json from a completed phase")
    parser.add_argument("--continue-from", type=Path, help="retain receipts and reuse successful cells after an interrupted trial")
    parser.add_argument("--cache-slot-bytes", type=int, help="native slot size measured by phase_10 forced eviction")
    parser.add_argument("--require-components", action="store_true", help="require the supplemental diagnostic build for profile-only measurements")
    args = parser.parse_args()
    if args.require_components and args.phase != "profiles":
        parser.error("--require-components is profile-only")
    args.out.parent.mkdir(parents=True, exist_ok=True)
    hardware = inventory(args.out.parent)
    if args.phase == "inventory":
        print(json.dumps(hardware, indent=2))
        return
    q = Qualification(args.out.resolve(), args.binary.resolve(), args.model_directory.resolve())
    driver = Path(__file__).resolve()
    shutil.copy2(driver, q.path / "ryzen_workers.executed.py")
    q.evidence.write_json("ryzen-inputs.json", {
        "runtime_revision": os.environ.get("RINNEGAN_BUILD_REVISION"),
        "binary_sha256": v.sha256(args.binary),
        "driver_sha256": v.sha256(driver),
        "driver_snapshot": "ryzen_workers.executed.py",
        "scalability_sha256": v.sha256(Path(s.__file__)),
        "phase": args.phase,
    })
    prior = args.continue_from
    if prior:
        original = json.loads((prior / "qualification-inputs.json").read_text())
        current = json.loads((q.path / "qualification-inputs.json").read_text())
        for key in ("executable_sha256", "model_components"):
            v.require_matching(current[key], original[key], f"resumed {key}")
        previous_hardware = json.loads((prior / "ryzen-hardware.json").read_text())
        v.require_matching(previous_hardware["placements"], json.loads(json.dumps(hardware["placements"])),
                           "resumed placements")
        for path in prior.iterdir():
            if path.is_file() and path.suffix in (".json", ".log", ".bin") and not (q.path / path.name).exists():
                shutil.copy2(path, q.path / path.name)
    q.evidence.write_json("ryzen-hardware.json", hardware)
    experiment = Experiment(q, {s.STARTS[0]: args.one_million.resolve(),
                                 s.STARTS[1]: args.ten_million.resolve()}, (), prior)
    experiment.require_components = args.require_components
    matrix = hardware["placements"]
    if args.phase == "zero-deal-only":
        if args.screen_receipts is None:
            parser.error("--phase zero-deal-only requires --screen-receipts")
        correct_zero_cache(experiment, args.binary.resolve(), args.screen_receipts)
        return
    if args.phase == "pmu":
        pmu_profile(experiment, variant(args.binary.resolve(), 16, "pmu", [], profile=True))
        experiment.verify_sources()
        return
    kernels = []
    if args.phase in ("kernels", "all") and args.kernel_example:
        micro_path = q.path / "kernel-microbenchmark.json"
        if prior and micro_path.is_file():
            micro = json.loads(micro_path.read_text())
            v.require_matching(v.sha256(args.kernel_example), micro["example_sha256"], "resumed kernel example")
            kernels = [name for name in ("portable", "avx2", "avx512") if name not in micro["skipped"]]
        else:
            kernels = benchmark_kernels(q, args.kernel_example, args.model_directory)
    if args.kernel_receipts:
        micro = json.loads(args.kernel_receipts.read_text())
        kernels = [name for name in ("portable", "avx2", "avx512") if name not in micro["skipped"]]
    if args.phase == "kernels":
        if not kernels:
            parser.error("--phase kernels requires --kernel-example")
        for count in (16, 32):
            for name in (None, *kernels):
                trial = variant(args.binary.resolve(), count, name or "baseline", [], kernel=name)
                require_ok(experiment.observe(trial, s.STARTS[1], count, "same", 1, "kernel"))
        experiment.verify_sources()
        verify_parity(experiment, [(16, variant(args.binary.resolve(), 16, name or "baseline", [], kernel=name))
                                  for name in (None, *kernels)], "kernel")
        return
    if args.phase in ("profiles", "all"):
        reference = None
        for count in (1, 8, 16, 32):
            profile = variant(args.binary.resolve(), count, "profile", [], profile=True)
            endpoint = experiment.profile(profile, count, f"profile-{count}")
            if args.require_components:
                v.require_matching(endpoint["logical_digest"],
                    "2cffdc365344fc0229da02488f1672ee14277af1abe46cceb672ad155005c899",
                    "supplemental archived F1 endpoint")
            if reference is None:
                reference = endpoint
            v.require_matching(endpoint, reference, "profile exact learning state")
        experiment.verify_sources()
        if args.phase == "profiles":
            return
    binary = args.binary.resolve()
    if args.phase == "confirm":
        if args.screen_receipts is None:
            parser.error("--phase confirm requires --screen-receipts")
        finalists = load_finalists(args.screen_receipts, experiment, binary, matrix)
        source_receipts = args.screen_receipts.parent
    else:
        finalists = finalist_screen(experiment, binary, matrix, kernels, prior, args.cache_slot_bytes)
        save_finalists(q, finalists)
        experiment.verify_sources()
        if finalists:
            groups = [(16, variant(binary, 16, "control", []))]
            groups.extend((item.workers, item.trial) for item in finalists)
            verify_parity(experiment, groups, "placement-finalists")
        if args.phase == "screen":
            return
        source_receipts = q.path
    confirm_finalists(experiment, binary, finalists, source_receipts)


if __name__ == "__main__":
    main()
