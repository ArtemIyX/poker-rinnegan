//! Production memory qualification. Enforced capacity and current headroom are
//! distinct observations; ordinary micro/doctor admission remains unchanged.
use std::{
    fs::{File, OpenOptions},
    io::Write,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;

use crate::{
    config::ConfigError,
    limits::{BudgetLedger, HostLimits},
};

pub const ENVIRONMENT_CAP: u64 = 48 << 30;
pub const INTERNAL_CAP: u64 = 40 << 30;
pub const EMERGENCY_FLOOR: u64 = 3 << 30;
pub const DISK_FLOOR: u64 = 50 << 30;

#[derive(Clone, Debug, Default, Serialize)]
pub struct EnvironmentGroup {
    pub identity: String,
    pub cap_bytes: Option<u64>,
    pub current_bytes: Option<u64>,
    pub peak_bytes: Option<u64>,
    pub swap_cap_bytes: Option<u64>,
    pub swap_current_bytes: Option<u64>,
    pub anonymous_bytes: Option<u64>,
    pub file_bytes: Option<u64>,
    pub dirty_bytes: Option<u64>,
    pub writeback_bytes: Option<u64>,
    pub pressure: Option<String>,
    pub memory_events: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HostSample {
    pub unix_millis: u64,
    pub source: &'static str,
    pub process_id: u32,
    pub effective_cpus: usize,
    pub cpu_affinity: Option<String>,
    pub physical_total_bytes: u64,
    pub host_available_bytes: u64,
    pub host_commit_available_bytes: Option<u64>,
    pub host_swap_total_bytes: Option<u64>,
    pub host_swap_free_bytes: Option<u64>,
    pub process_cap_bytes: Option<u64>,
    /// Process address space on Linux, private commit on Windows.
    pub process_charge_bytes: Option<u64>,
    pub process_private_bytes: Option<u64>,
    pub process_working_set_bytes: Option<u64>,
    pub process_peak_working_set_bytes: Option<u64>,
    pub process_peak_commit_bytes: Option<u64>,
    /// Total process I/O writes requested, where available.
    pub process_write_bytes: Option<u64>,
    pub process_storage_write_bytes: Option<u64>,
    pub process_page_faults: Option<u64>,
    pub process_minor_faults: Option<u64>,
    pub process_major_faults: Option<u64>,
    pub process_swap_bytes: Option<u64>,
    pub environment_cap_bytes: Option<u64>,
    pub environment_current_bytes: Option<u64>,
    pub environment_peak_bytes: Option<u64>,
    pub environment_headroom_bytes: Option<u64>,
    pub groups: Vec<EnvironmentGroup>,
}

impl HostSample {
    pub fn detect() -> Result<Self, ConfigError> {
        let mut sample = platform_sample()?;
        sample.unix_millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| ConfigError::HostLimit(error.to_string()))?
            .as_millis()
            .try_into()
            .map_err(|_| ConfigError::HostLimit("monitor clock overflow".into()))?;
        sample.process_id = std::process::id();
        sample.effective_cpus = thread::available_parallelism()
            .map(usize::from)
            .map_err(ConfigError::io)?;
        Ok(sample)
    }

    /// The enforceable environment ceiling must be exactly the certified
    /// budget. A smaller enclosure cannot demonstrate the specified profile's capacity.
    pub fn verify(&self) -> Result<(), ConfigError> {
        if self.environment_cap_bytes != Some(ENVIRONMENT_CAP) {
            return Err(ConfigError::HostLimit(format!(
                "certification requires an enforced {}-byte environment; effective cap is {:?}",
                ENVIRONMENT_CAP, self.environment_cap_bytes
            )));
        }
        if self.host_available_bytes < EMERGENCY_FLOOR {
            return Err(ConfigError::HostLimit(format!(
                "host available bytes {} below emergency floor {}",
                self.host_available_bytes, EMERGENCY_FLOOR
            )));
        }
        if self
            .environment_current_bytes
            .is_some_and(|used| used > ENVIRONMENT_CAP)
            || self
                .environment_peak_bytes
                .is_some_and(|peak| peak > ENVIRONMENT_CAP)
        {
            return Err(ConfigError::HostLimit(
                "environment charge exceeds certified cap".into(),
            ));
        }
        Ok(())
    }

    /// Verify the production reservation before the model or resident slabs
    /// are allocated. Charge existing process/environment usage independently.
    pub fn admit(&self, ledger: &BudgetLedger) -> Result<HostLimits, ConfigError> {
        self.verify()?;
        if ledger.environment_bytes != ENVIRONMENT_CAP || ledger.internal_bytes > INTERNAL_CAP {
            return Err(ConfigError::HostLimit(
                "certification requires the 48 GiB environment and at most 40 GiB internal reservations".into()
            ));
        }
        let physical = self.host_available_bytes.saturating_sub(EMERGENCY_FLOOR);
        let enclosure = self.environment_headroom_bytes.ok_or_else(|| {
            ConfigError::HostLimit("certified environment remaining memory unavailable".into())
        })?;
        let process = self.process_cap_bytes.map_or(u64::MAX, |limit| {
            limit.saturating_sub(self.process_charge_bytes.unwrap_or(limit))
        });
        let environment_bytes = physical.min(enclosure);
        let process_bytes = process
            .min(self.host_commit_available_bytes.unwrap_or(u64::MAX))
            .min(environment_bytes);
        if ledger.internal_bytes > process_bytes {
            return Err(ConfigError::HostLimit(format!(
                "internal budget {} exceeds certified remaining allocation headroom {} bytes (physical after floor {}, enclosing cap remaining {}, process cap remaining {})",
                ledger.internal_bytes, process_bytes, physical, enclosure, process
            )));
        }
        Ok(HostLimits {
            process_bytes,
            environment_bytes,
            source: self.source,
        })
    }
}

/// Keep a bounded summary while sampling the OS independently from training.
/// The latest stage sample can be included in an append-only interval receipt.
#[derive(Clone, Debug, Serialize)]
pub struct MonitorReceipt {
    pub samples: u64,
    pub first: HostSample,
    pub latest: HostSample,
    pub latest_stage: String,
    pub minimum_host_available_bytes: u64,
    pub maximum_environment_charge_bytes: Option<u64>,
    pub maximum_process_working_set_bytes: Option<u64>,
    pub maximum_process_private_bytes: Option<u64>,
    pub maximum_process_commit_bytes: Option<u64>,
    pub failure: Option<String>,
}

fn max_known(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a.max(b)
}

impl MonitorReceipt {
    fn new(sample: HostSample) -> Self {
        Self {
            samples: 1,
            minimum_host_available_bytes: sample.host_available_bytes,
            maximum_environment_charge_bytes: max_known(
                sample.environment_current_bytes,
                sample.environment_peak_bytes,
            ),
            maximum_process_working_set_bytes: max_known(
                sample.process_working_set_bytes,
                sample.process_peak_working_set_bytes,
            ),
            maximum_process_private_bytes: sample.process_private_bytes,
            maximum_process_commit_bytes: sample.process_peak_commit_bytes,
            first: sample.clone(),
            latest: sample,
            latest_stage: "start".into(),
            failure: None,
        }
    }

    fn observe(&mut self, stage: &str, sample: HostSample) -> Result<(), ConfigError> {
        self.samples = self
            .samples
            .checked_add(1)
            .ok_or_else(|| ConfigError::HostLimit("monitor sample count overflow".into()))?;
        self.minimum_host_available_bytes = self
            .minimum_host_available_bytes
            .min(sample.host_available_bytes);
        self.maximum_environment_charge_bytes = max_known(
            self.maximum_environment_charge_bytes,
            max_known(
                sample.environment_current_bytes,
                sample.environment_peak_bytes,
            ),
        );
        self.maximum_process_working_set_bytes = max_known(
            self.maximum_process_working_set_bytes,
            max_known(
                sample.process_working_set_bytes,
                sample.process_peak_working_set_bytes,
            ),
        );
        self.maximum_process_private_bytes = max_known(
            self.maximum_process_private_bytes,
            sample.process_private_bytes,
        );
        self.maximum_process_commit_bytes = max_known(
            self.maximum_process_commit_bytes,
            sample.process_peak_commit_bytes,
        );
        if sample.unix_millis >= self.latest.unix_millis {
            self.latest = sample.clone();
            self.latest_stage = stage.into();
        }
        if let Err(error) = sample.verify() {
            if self.failure.is_none() {
                self.failure = Some(error.to_string());
            }
            return Err(error);
        }
        Ok(())
    }
}

fn journal_sample(
    journal: &mut Option<File>,
    stage: &str,
    sample: &HostSample,
) -> Result<(), ConfigError> {
    if let Some(file) = journal {
        serde_json::to_writer(
            &mut *file,
            &serde_json::json!({"stage": stage, "sample": sample}),
        )
        .map_err(|error| ConfigError::io(std::io::Error::other(error)))?;
        file.write_all(b"\n")
            .and_then(|_| file.sync_all())
            .map_err(ConfigError::io)?;
    }
    Ok(())
}

pub struct HostMonitor {
    journal: Arc<Mutex<Option<File>>>,
    state: Arc<Mutex<MonitorReceipt>>,
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl HostMonitor {
    pub fn admit(ledger: &BudgetLedger) -> Result<HostLimits, ConfigError> {
        HostSample::detect()?.admit(ledger)
    }

    pub fn start() -> Result<Self, ConfigError> {
        let sample = HostSample::detect()?;
        let mut file = std::env::var_os("RINNEGAN_TELEMETRY_FILE")
            .map(|path| OpenOptions::new().write(true).create_new(true).open(path))
            .transpose()
            .map_err(ConfigError::io)?;
        journal_sample(&mut file, "start", &sample)?;
        sample.verify()?;
        let journal = Arc::new(Mutex::new(file));
        let background_journal = Arc::clone(&journal);
        let state = Arc::new(Mutex::new(MonitorReceipt::new(sample)));
        let background = Arc::clone(&state);
        let (stop, receiver) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("memory-monitor".into())
            .stack_size(128 << 10)
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    receiver.recv_timeout(Duration::from_secs(1))
                {
                    let result = HostSample::detect();
                    let Ok(mut receipt) = background.lock() else {
                        break;
                    };
                    let result = result.and_then(|sample| {
                        let mut journal = background_journal.lock().map_err(|_| {
                            ConfigError::HostLimit("telemetry journal failed".into())
                        })?;
                        journal_sample(&mut journal, "periodic", &sample)?;
                        receipt.observe("periodic", sample)
                    });
                    if let Err(error) = result {
                        receipt.failure.get_or_insert_with(|| error.to_string());
                    }
                }
            })
            .map_err(ConfigError::io)?;
        Ok(Self {
            journal,
            state,
            stop,
            thread: Some(thread),
        })
    }

    pub fn sample(&mut self, stage: &str) -> Result<HostSample, ConfigError> {
        // Ordinary epochs use the latest periodic sample, avoiding OS probes
        // in every hot iteration. Stage transitions capture independent samples.
        if stage == "epoch" {
            let receipt = self
                .state
                .lock()
                .map_err(|_| ConfigError::HostLimit("memory monitor failed".into()))?;
            if let Some(error) = &receipt.failure {
                return Err(ConfigError::HostLimit(error.clone()));
            }
            return Ok(receipt.latest.clone());
        }
        let result = HostSample::detect();
        let mut receipt = self
            .state
            .lock()
            .map_err(|_| ConfigError::HostLimit("memory monitor failed".into()))?;
        let sample = result?;
        let mut journal = self
            .journal
            .lock()
            .map_err(|_| ConfigError::HostLimit("telemetry journal failed".into()))?;
        journal_sample(&mut journal, stage, &sample)?;
        receipt.observe(stage, sample.clone())?;
        if let Some(error) = &receipt.failure {
            return Err(ConfigError::HostLimit(error.clone()));
        }
        Ok(sample)
    }

    pub fn receipt(&self) -> Result<MonitorReceipt, ConfigError> {
        self.state
            .lock()
            .map(|value| value.clone())
            .map_err(|_| ConfigError::HostLimit("memory monitor failed".into()))
    }
}

impl Drop for HostMonitor {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;

    fn text(path: &Path) -> Result<Option<String>, ConfigError> {
        match fs::read_to_string(path) {
            Ok(value) => Ok(Some(value.trim().to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ConfigError::io(error)),
        }
    }

    fn number(path: &Path) -> Result<Option<u64>, ConfigError> {
        match text(path)? {
            Some(value) if value != "max" => value.parse().map(Some).map_err(|_| {
                ConfigError::HostLimit(format!("invalid memory metric at {}", path.display()))
            }),
            _ => Ok(None),
        }
    }

    fn count(data: &str, field: &str) -> Option<u64> {
        data.lines().find_map(|line| {
            let value = line.strip_prefix(field)?;
            value.split_whitespace().next()?.parse().ok()
        })
    }

    fn kib(data: &str, field: &str) -> Option<u64> {
        count(data, field)?.checked_mul(1024)
    }

    fn mount_path(encoded: &str) -> PathBuf {
        let decoded = encoded
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        PathBuf::from(decoded)
    }

    fn groups() -> Result<Vec<EnvironmentGroup>, ConfigError> {
        let memberships = fs::read_to_string("/proc/self/cgroup").map_err(ConfigError::io)?;
        let mounts = fs::read_to_string("/proc/self/mountinfo").map_err(ConfigError::io)?;
        let mut samples = Vec::new();
        for line in mounts.lines() {
            let Some((before, after)) = line.split_once(" - ") else {
                continue;
            };
            let fields: Vec<_> = before.split_whitespace().collect();
            let kind: Vec<_> = after.split_whitespace().collect();
            if fields.len() < 5 || kind.len() < 3 {
                continue;
            }
            let v2 = kind[0] == "cgroup2";
            if !(v2
                || (kind[0] == "cgroup"
                    && kind[2].split(',').any(|controller| controller == "memory")))
            {
                continue;
            }
            let membership = memberships.lines().find_map(|entry| {
                let mut pieces = entry.splitn(3, ':');
                pieces.next()?;
                let controllers = pieces.next()?;
                let path = pieces.next()?;
                let is_memory = if v2 {
                    controllers.is_empty()
                } else {
                    controllers.split(',').any(|c| c == "memory")
                };
                is_memory.then_some(path)
            });
            let Some(membership) = membership else {
                continue;
            };
            let mount = mount_path(fields[4]);
            let root = mount_path(fields[3]);
            let group = Path::new(membership);
            // A namespace-relative cgroup membership can appear as / even
            // when the visible mount root is a slice of the hierarchy.
            let relative = group
                .strip_prefix(&root)
                .or_else(|_| group.strip_prefix("/"))
                .map_err(|_| ConfigError::HostLimit("invalid cgroup membership".into()))?;
            let path = mount.join(relative);
            if !path.is_dir() {
                return Err(ConfigError::HostLimit(format!(
                    "cannot resolve cgroup membership {}",
                    path.display()
                )));
            }
            for ancestor in path.ancestors().take_while(|path| path.starts_with(&mount)) {
                let (limit, current, peak) = if v2 {
                    ("memory.max", "memory.current", "memory.peak")
                } else {
                    (
                        "memory.limit_in_bytes",
                        "memory.usage_in_bytes",
                        "memory.max_usage_in_bytes",
                    )
                };
                let limit_path = ancestor.join(limit);
                // v2 root can have no memory controller files. Only a
                // known finite limit contributes to qualification.
                if !limit_path.exists() {
                    if ancestor != mount {
                        return Err(ConfigError::HostLimit(format!(
                            "memory limit unavailable at {}",
                            ancestor.display()
                        )));
                    }
                    continue;
                }
                let cap_bytes = number(&limit_path)?;
                let current_bytes = number(&ancestor.join(current))?;
                if cap_bytes.is_some() && current_bytes.is_none() {
                    return Err(ConfigError::HostLimit(format!(
                        "memory usage unavailable at {}",
                        ancestor.display()
                    )));
                }
                let stat = text(&ancestor.join("memory.stat"))?.unwrap_or_default();
                let swap_cap_bytes = if v2 {
                    number(&ancestor.join("memory.swap.max"))?
                } else {
                    number(&ancestor.join("memory.memsw.limit_in_bytes"))?
                        .zip(cap_bytes)
                        .map(|(combined, memory)| combined.saturating_sub(memory))
                };
                let swap_current_bytes = if v2 {
                    number(&ancestor.join("memory.swap.current"))?
                } else {
                    number(&ancestor.join("memory.memsw.usage_in_bytes"))?
                        .zip(current_bytes)
                        .map(|(combined, memory)| combined.saturating_sub(memory))
                };
                samples.push(EnvironmentGroup {
                    identity: ancestor.display().to_string(),
                    cap_bytes,
                    current_bytes,
                    peak_bytes: number(&ancestor.join(peak))?,
                    swap_cap_bytes,
                    swap_current_bytes,
                    anonymous_bytes: count(&stat, if v2 { "anon " } else { "total_rss " }),
                    file_bytes: count(&stat, if v2 { "file " } else { "total_cache " }),
                    dirty_bytes: count(&stat, if v2 { "file_dirty " } else { "total_dirty " }),
                    writeback_bytes: count(
                        &stat,
                        if v2 {
                            "file_writeback "
                        } else {
                            "total_writeback "
                        },
                    ),
                    pressure: text(&ancestor.join("memory.pressure"))?,
                    memory_events: text(&ancestor.join(if v2 {
                        "memory.events"
                    } else {
                        "memory.failcnt"
                    }))?,
                });
            }
        }
        Ok(samples)
    }

    pub(super) fn sample() -> Result<HostSample, ConfigError> {
        let memory = fs::read_to_string("/proc/meminfo").map_err(ConfigError::io)?;
        let status = fs::read_to_string("/proc/self/status").map_err(ConfigError::io)?;
        let limits = fs::read_to_string("/proc/self/limits").map_err(ConfigError::io)?;
        let io = fs::read_to_string("/proc/self/io").unwrap_or_default();
        let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
        // comm can contain spaces or parentheses; fields after its final ')' start with state.
        let faults = |index| {
            stat.rsplit_once(')')
                .and_then(|(_, fields)| fields.split_whitespace().nth(index)?.parse::<u64>().ok())
        };
        let minor = faults(7);
        let major = faults(9);
        let groups = groups()?;
        let environment_cap_bytes = groups.iter().filter_map(|group| group.cap_bytes).min();
        let enclosing = groups
            .iter()
            .filter(|group| group.cap_bytes == environment_cap_bytes && group.cap_bytes.is_some());
        let environment_current_bytes = enclosing
            .clone()
            .filter_map(|group| group.current_bytes)
            .max();
        let environment_peak_bytes = enclosing.filter_map(|group| group.peak_bytes).max();
        let environment_headroom_bytes = groups
            .iter()
            .filter_map(|group| Some(group.cap_bytes?.saturating_sub(group.current_bytes?)))
            .min();
        let host_available_bytes = kib(&memory, "MemAvailable:")
            .ok_or_else(|| ConfigError::HostLimit("missing Linux available memory".into()))?;
        let physical_total_bytes = kib(&memory, "MemTotal:")
            .ok_or_else(|| ConfigError::HostLimit("missing Linux physical memory".into()))?;
        Ok(HostSample {
            source: "linux-verified-cgroup-hierarchy",
            physical_total_bytes,
            host_available_bytes,
            host_swap_total_bytes: kib(&memory, "SwapTotal:"),
            host_swap_free_bytes: kib(&memory, "SwapFree:"),
            process_cap_bytes: count(&limits, "Max address space"),
            process_charge_bytes: kib(&status, "VmSize:"),
            process_working_set_bytes: kib(&status, "VmRSS:"),
            process_peak_working_set_bytes: kib(&status, "VmHWM:"),
            process_swap_bytes: kib(&status, "VmSwap:"),
            process_write_bytes: count(&io, "wchar:"),
            process_storage_write_bytes: count(&io, "write_bytes:"),
            process_minor_faults: minor,
            process_major_faults: major,
            process_page_faults: minor.zip(major).and_then(|(a, b)| a.checked_add(b)),
            cpu_affinity: status
                .lines()
                .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
                .map(|value| value.trim().to_owned()),
            groups,
            environment_cap_bytes,
            environment_current_bytes,
            environment_peak_bytes,
            environment_headroom_bytes,
            ..HostSample::default()
        })
    }
}

#[cfg(target_os = "linux")]
fn platform_sample() -> Result<HostSample, ConfigError> {
    linux::sample()
}

#[cfg(target_os = "windows")]
fn platform_sample() -> Result<HostSample, ConfigError> {
    use std::{mem, ptr};
    use windows_sys::Win32::System::{
        JobObjects::{
            IsProcessInJob, JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECT_LIMIT_VIOLATION_INFORMATION,
            JobObjectExtendedLimitInformation, JobObjectLimitViolationInformation,
            QueryInformationJobObject,
        },
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetCurrentProcess, GetProcessAffinityMask, GetProcessIoCounters, IO_COUNTERS},
    };

    // SAFETY: all queried C structures have integer/pointer fields and are
    // initialized and passed with their exact sizes; the process pseudohandle
    // belongs to this process and requires no close.
    unsafe {
        let mut memory: MEMORYSTATUSEX = mem::zeroed();
        memory.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut memory) == 0 {
            return Err(ConfigError::io(std::io::Error::last_os_error()));
        }
        let process = GetCurrentProcess();
        let mut stats: PROCESS_MEMORY_COUNTERS_EX = mem::zeroed();
        stats.cb = mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if GetProcessMemoryInfo(
            process,
            (&mut stats as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            stats.cb,
        ) == 0
        {
            return Err(ConfigError::io(std::io::Error::last_os_error()));
        }
        let mut io: IO_COUNTERS = mem::zeroed();
        let writes = (GetProcessIoCounters(process, &mut io) != 0).then_some(io.WriteTransferCount);
        let mut affinity = 0usize;
        let mut system_mask = 0usize;
        let cpu_affinity = (GetProcessAffinityMask(process, &mut affinity, &mut system_mask) != 0)
            .then(|| format!("0x{affinity:x}"));
        let mut in_job = 0;
        if IsProcessInJob(process, ptr::null_mut(), &mut in_job) == 0 {
            return Err(ConfigError::io(std::io::Error::last_os_error()));
        }
        let mut cap = None;
        let mut current = None;
        let mut peak = None;
        let mut process_cap = None;
        let mut process_peak = Some(stats.PeakPagefileUsage as u64);
        let mut groups = Vec::new();
        if in_job != 0 {
            let mut job: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = mem::zeroed();
            if QueryInformationJobObject(
                ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                (&mut job as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ptr::null_mut(),
            ) == 0
            {
                return Err(ConfigError::io(std::io::Error::last_os_error()));
            }
            let flags = job.BasicLimitInformation.LimitFlags;
            if flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0 {
                cap = Some(job.JobMemoryLimit as u64);
                peak = Some(job.PeakJobMemoryUsed as u64);
                let mut violation: JOBOBJECT_LIMIT_VIOLATION_INFORMATION = mem::zeroed();
                if QueryInformationJobObject(
                    ptr::null_mut(),
                    JobObjectLimitViolationInformation,
                    (&mut violation as *mut JOBOBJECT_LIMIT_VIOLATION_INFORMATION).cast(),
                    mem::size_of::<JOBOBJECT_LIMIT_VIOLATION_INFORMATION>() as u32,
                    ptr::null_mut(),
                ) != 0
                {
                    current = Some(violation.JobMemory);
                }
            }
            if flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0 {
                process_cap = Some(job.ProcessMemoryLimit as u64);
                process_peak = max_known(process_peak, Some(job.PeakProcessMemoryUsed as u64));
            }
            groups.push(EnvironmentGroup {
                identity: "current Windows Job Object".into(),
                cap_bytes: cap,
                current_bytes: current,
                peak_bytes: peak,
                ..EnvironmentGroup::default()
            });
        }
        Ok(HostSample {
            source: "windows-verified-job-object",
            physical_total_bytes: memory.ullTotalPhys,
            host_available_bytes: memory.ullAvailPhys,
            host_commit_available_bytes: Some(memory.ullAvailPageFile),
            process_cap_bytes: process_cap,
            process_charge_bytes: Some(stats.PrivateUsage as u64),
            process_private_bytes: Some(stats.PrivateUsage as u64),
            process_working_set_bytes: Some(stats.WorkingSetSize as u64),
            process_peak_working_set_bytes: Some(stats.PeakWorkingSetSize as u64),
            process_peak_commit_bytes: process_peak,
            process_page_faults: Some(u64::from(stats.PageFaultCount)),
            process_write_bytes: writes,
            environment_cap_bytes: cap,
            environment_current_bytes: current,
            environment_peak_bytes: peak,
            environment_headroom_bytes: cap
                .zip(current.or(peak))
                .map(|(limit, used)| limit.saturating_sub(used)),
            groups,
            cpu_affinity,
            ..HostSample::default()
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn platform_sample() -> Result<HostSample, ConfigError> {
    Err(ConfigError::HostLimit(
        "unsupported certification host".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_host_probe_records_separate_caps_and_charges() {
        let sample = HostSample::detect().unwrap();
        assert!(sample.physical_total_bytes > 0);
        assert!(sample.host_available_bytes <= sample.physical_total_bytes);
        assert!(sample.effective_cpus > 0);
        assert_eq!(sample.process_id, std::process::id());
        if sample.environment_cap_bytes != Some(ENVIRONMENT_CAP) {
            assert!(sample.verify().is_err());
        }
    }

    #[test]
    fn exact_cap_is_separate_from_remaining_headroom() {
        let ledger =
            BudgetLedger::build([48, 40, 16, 10, 4, 2, 2, 2, 2, 2], 1 << 30, 0.8, 256).unwrap();
        let mut sample = HostSample {
            environment_cap_bytes: Some(ENVIRONMENT_CAP),
            environment_headroom_bytes: Some(47 << 30),
            host_available_bytes: 45 << 30,
            ..HostSample::default()
        };
        let admitted = sample.admit(&ledger).unwrap();
        assert_eq!(admitted.environment_bytes, 42 << 30);
        sample.environment_cap_bytes = Some(2 << 30);
        assert!(sample.admit(&ledger).is_err());
        sample.environment_cap_bytes = None;
        assert!(sample.admit(&ledger).is_err());
        sample.environment_cap_bytes = Some(ENVIRONMENT_CAP);
        sample.host_available_bytes = 41 << 30;
        assert!(sample.admit(&ledger).is_err());
    }
}
