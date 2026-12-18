use serde::Serialize;

use crate::config::ConfigError;

const HOST_SAFETY_BYTES: u64 = 128 * 1024 * 1024;

/// Process address/commit budget and environment headroom are independent ceilings.
#[derive(Clone, Debug, Serialize)]
pub struct HostLimits {
    pub process_bytes: u64,
    pub environment_bytes: u64,
    pub source: &'static str,
}

impl HostLimits {
    pub fn new(process_bytes: u64, environment_bytes: u64) -> Self {
        Self {
            process_bytes,
            environment_bytes,
            source: "injected",
        }
    }

    pub fn detect() -> Result<Self, ConfigError> {
        detect_host()
    }
}

#[derive(Debug, Serialize)]
pub struct Reservations {
    pub payload_bytes: u64,
    pub index_bytes: u64,
    pub history_bytes: u64,
    pub average_bytes: u64,
    pub cards_bytes: u64,
    pub workers_bytes: u64,
    pub merge_bytes: u64,
    pub other_bytes: u64,
}

impl Reservations {
    pub(crate) fn as_array(&self) -> [u64; 8] {
        [
            self.payload_bytes,
            self.index_bytes,
            self.history_bytes,
            self.average_bytes,
            self.cards_bytes,
            self.workers_bytes,
            self.merge_bytes,
            self.other_bytes,
        ]
    }
}

#[derive(Debug, Serialize)]
pub struct BudgetLedger {
    pub internal_bytes: u64,
    pub environment_bytes: u64,
    pub reserved_bytes: u64,
    pub reservations: Reservations,
    pub max_load: f64,
    pub shards: u32,
}

impl BudgetLedger {
    pub(crate) fn build(
        values: [u64; 10],
        unit_bytes: u64,
        max_load: f64,
        shards: u32,
    ) -> Result<Self, ConfigError> {
        let scale = |value: u64| {
            value
                .checked_mul(unit_bytes)
                .ok_or_else(|| ConfigError::invalid("memory unit conversion overflows u64"))
        };
        let [
            environment,
            internal,
            payload,
            index,
            history,
            average,
            cards,
            workers,
            merge,
            other,
        ] = values;
        let environment_bytes = scale(environment)?;
        let internal_bytes = scale(internal)?;
        let reservations = Reservations {
            payload_bytes: scale(payload)?,
            index_bytes: scale(index)?,
            history_bytes: scale(history)?,
            average_bytes: scale(average)?,
            cards_bytes: scale(cards)?,
            workers_bytes: scale(workers)?,
            merge_bytes: scale(merge)?,
            other_bytes: scale(other)?,
        };
        let reserved_bytes = reservations
            .as_array()
            .into_iter()
            .try_fold(0_u64, |sum, value| sum.checked_add(value))
            .ok_or_else(|| ConfigError::invalid("memory reservation sum overflows u64"))?;
        if internal_bytes == 0
            || reserved_bytes > internal_bytes
            || internal_bytes > environment_bytes
        {
            return Err(ConfigError::invalid(format!(
                "memory reservations ({reserved_bytes} bytes), internal ({internal_bytes} bytes), and environment ({environment_bytes} bytes) exceed their parent budgets"
            )));
        }
        if reservations.as_array().contains(&0) {
            return Err(ConfigError::invalid(
                "all eight reservations must be positive",
            ));
        }
        if !(max_load.is_finite() && max_load > 0.0 && max_load <= 0.80) {
            return Err(ConfigError::invalid(
                "memory.max_load must be finite and between 0 and 0.80",
            ));
        }
        if !shards.is_power_of_two() {
            return Err(ConfigError::invalid(
                "memory.shards must be a positive power of two",
            ));
        }
        Ok(Self {
            internal_bytes,
            environment_bytes,
            reserved_bytes,
            reservations,
            max_load,
            shards,
        })
    }

    pub(crate) fn admit(&self, host: &HostLimits) -> Result<(), ConfigError> {
        if self.internal_bytes > host.process_bytes {
            return Err(ConfigError::HostLimit(format!(
                "internal budget {} exceeds effective process ceiling {} bytes",
                self.internal_bytes, host.process_bytes
            )));
        }
        if self.environment_bytes > host.environment_bytes {
            return Err(ConfigError::HostLimit(format!(
                "environment budget {} exceeds available environment ceiling {} bytes",
                self.environment_bytes, host.environment_bytes
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn detect_host() -> Result<HostLimits, ConfigError> {
    use std::{fs, path::Path};

    let meminfo = fs::read_to_string("/proc/meminfo").map_err(ConfigError::io)?;
    let available_kib = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .ok_or_else(|| {
            ConfigError::HostLimit("cannot determine available physical memory".into())
        })?;
    let available = available_kib
        .checked_mul(1024)
        .ok_or_else(|| ConfigError::HostLimit("invalid Linux memory availability".into()))?;
    let limits = fs::read_to_string("/proc/self/limits").map_err(ConfigError::io)?;
    let process_cap = limits
        .lines()
        .find_map(|line| line.strip_prefix("Max address space"))
        .and_then(|line| line.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(u64::MAX);

    // Probe the mounted cgroup filesystem and all ancestors of our group.
    // The container's visible root may itself be the current group.
    let groups = fs::read_to_string("/proc/self/cgroup").map_err(ConfigError::io)?;
    let mounts = fs::read_to_string("/proc/self/mountinfo").map_err(ConfigError::io)?;
    let mut group_available = u64::MAX;
    for line in mounts.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = before.split_whitespace().collect();
        let kind: Vec<&str> = after.split_whitespace().collect();
        if fields.len() < 5 || kind.len() < 3 {
            continue;
        }
        let v2 = kind[0] == "cgroup2";
        if !v2
            && !(kind[0] == "cgroup" && kind[2].split(',').any(|controller| controller == "memory"))
        {
            continue;
        }
        let group = groups.lines().find_map(|entry| {
            let mut parts = entry.splitn(3, ':');
            parts.next()?;
            let controllers = parts.next()?;
            let path = parts.next()?;
            (if v2 {
                controllers.is_empty()
            } else {
                controllers.split(',').any(|c| c == "memory")
            })
            .then_some(path)
        });
        let Some(group) = group else { continue };
        let mount = Path::new(fields[4]);
        let relative = Path::new(group)
            .strip_prefix(fields[3])
            .unwrap_or_else(|_| Path::new(group).strip_prefix("/").unwrap_or(Path::new("")));
        let mut path = mount.join(relative);
        let (limit_name, usage_name) = if v2 {
            ("memory.max", "memory.current")
        } else {
            ("memory.limit_in_bytes", "memory.usage_in_bytes")
        };
        // A namespace-relative cgroup path can refer to the mount root.
        if !path.exists() {
            path = mount.to_path_buf();
        }
        for ancestor in path.ancestors().take_while(|path| path.starts_with(mount)) {
            let limit = read_number(&ancestor.join(limit_name))?;
            if let Some(cap) = limit {
                let current = read_number(&ancestor.join(usage_name))?.ok_or_else(|| {
                    ConfigError::HostLimit(format!(
                        "unable to read cgroup memory usage at {}",
                        ancestor.display()
                    ))
                })?;
                group_available = group_available.min(cap.saturating_sub(current));
            }
        }
    }

    let environment_bytes = available
        .min(group_available)
        .saturating_sub(HOST_SAFETY_BYTES);
    Ok(HostLimits {
        process_bytes: process_cap.min(environment_bytes),
        environment_bytes,
        source: "linux-available-memory-and-cgroups",
    })
}

#[cfg(target_os = "linux")]
fn read_number(path: &std::path::Path) -> Result<Option<u64>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(value) if value.trim() == "max" => Ok(None),
        Ok(value) => value.trim().parse::<u64>().map(Some).map_err(|_| {
            ConfigError::HostLimit(format!("invalid memory limit at {}", path.display()))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ConfigError::io(error)),
    }
}

#[cfg(target_os = "windows")]
fn detect_host() -> Result<HostLimits, ConfigError> {
    use std::{mem, ptr};
    use windows_sys::Win32::System::{
        JobObjects::{
            IsProcessInJob, JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            QueryInformationJobObject,
        },
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::GetCurrentProcess,
    };

    // SAFETY: MEMORYSTATUSEX is a C integer record initialized with its required size.
    let mut memory: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    memory.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut memory) } == 0 {
        return Err(ConfigError::io(std::io::Error::last_os_error()));
    }
    let mut in_job = 0;
    // SAFETY: the pseudo-handle is valid; the output is a writable BOOL.
    if unsafe { IsProcessInJob(GetCurrentProcess(), ptr::null_mut(), &mut in_job) } == 0 {
        return Err(ConfigError::io(std::io::Error::last_os_error()));
    }
    let mut process_bytes = memory.ullAvailPageFile;
    let mut environment_bytes = memory.ullAvailPhys;
    if in_job != 0 {
        // SAFETY: initialized C record, correct class and size; null job denotes our job.
        let mut job: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
        if unsafe {
            QueryInformationJobObject(
                ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                (&mut job as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(ConfigError::io(std::io::Error::last_os_error()));
        }
        let flags = job.BasicLimitInformation.LimitFlags;
        if flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0 {
            // Peak usage is an upper bound on current commit; subtract it conservatively.
            let remaining = job
                .ProcessMemoryLimit
                .saturating_sub(job.PeakProcessMemoryUsed);
            process_bytes = process_bytes.min(remaining as u64);
        }
        if flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0 {
            let remaining = job.JobMemoryLimit.saturating_sub(job.PeakJobMemoryUsed);
            environment_bytes = environment_bytes.min(remaining as u64);
        }
    }
    let environment_bytes = environment_bytes.saturating_sub(HOST_SAFETY_BYTES);
    Ok(HostLimits {
        process_bytes: process_bytes.min(environment_bytes),
        environment_bytes,
        source: "windows-available-memory-and-job-limits-minus-peak-usage",
    })
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn detect_host() -> Result<HostLimits, ConfigError> {
    Err(ConfigError::HostLimit(
        "host memory probing is supported on Windows and Linux".into(),
    ))
}
