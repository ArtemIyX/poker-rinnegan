//! Narrow OS interface for opt-in worker placement and profiling.
#![deny(unsafe_op_in_unsafe_fn)]

use std::io;

#[derive(Clone, Copy, Debug)]
pub struct ThreadSample {
    pub cpu: usize,
    pub cpu_nanos: u64,
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{marker::PhantomData, rc::Rc};
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            Kernel::PROCESSOR_NUMBER,
            SystemInformation::GROUP_AFFINITY,
            Threading::{
                GetCurrentProcessorNumberEx, GetCurrentThread, GetThreadGroupAffinity,
                GetThreadTimes, SetThreadGroupAffinity,
            },
        },
    };

    // The guard belongs to the calling OS thread. Its previous affinity is
    // restored on that same thread even if the worker unwinds.
    pub struct Affinity {
        previous: GROUP_AFFINITY,
        _thread: PhantomData<Rc<()>>,
    }

    impl Drop for Affinity {
        fn drop(&mut self) {
            // SAFETY: pseudo-handle is valid for this thread; its original mask
            // was returned by the OS. Null means no previous-mask output.
            if unsafe {
                SetThreadGroupAffinity(GetCurrentThread(), &self.previous, std::ptr::null_mut())
            } == 0
            {
                eprintln!(
                    "WORKER_AFFINITY_RESTORE_FAILED {}",
                    io::Error::last_os_error()
                );
            }
        }
    }

    pub fn pin_current(cpu: usize) -> io::Result<Affinity> {
        // Experiment CPU IDs identify one Windows processor group.
        let mask = 1usize
            .checked_shl(u32::try_from(cpu).unwrap_or(u32::MAX))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CPU outside processor group zero",
                )
            })?;
        let requested = GROUP_AFFINITY {
            Mask: mask,
            Group: 0,
            Reserved: [0; 3],
        };
        let mut permitted = GROUP_AFFINITY::default();
        // SAFETY: writable output for the current thread's permitted group.
        if unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut permitted) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if permitted.Group != 0 || permitted.Mask & mask == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "CPU outside current thread affinity",
            ));
        }
        let mut previous = GROUP_AFFINITY::default();
        // SAFETY: pointers reference initialized, correctly sized structures.
        if unsafe { SetThreadGroupAffinity(GetCurrentThread(), &requested, &mut previous) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = Affinity {
            previous,
            _thread: PhantomData,
        };
        let mut actual = GROUP_AFFINITY::default();
        // SAFETY: actual points to writable affinity storage.
        if unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut actual) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if actual.Mask != mask || actual.Group != 0 || current_cpu()? != cpu {
            return Err(io::Error::other(
                "OS did not honor requested worker affinity",
            ));
        }
        Ok(guard)
    }

    fn current_cpu() -> io::Result<usize> {
        let mut number = PROCESSOR_NUMBER::default();
        // SAFETY: correct output storage; Windows provides the executing CPU.
        unsafe { GetCurrentProcessorNumberEx(&mut number) };
        if number.Group != 0 {
            return Err(io::Error::other("worker outside processor group zero"));
        }
        Ok(usize::from(number.Number))
    }

    pub fn sample() -> io::Result<ThreadSample> {
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: all four outputs are writable and nonoverlapping.
        if unsafe {
            GetThreadTimes(
                GetCurrentThread(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let ticks = |value: FILETIME| {
            (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
        };
        Ok(ThreadSample {
            cpu: current_cpu()?,
            cpu_nanos: (ticks(kernel) + ticks(user)).saturating_mul(100),
        })
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use std::{marker::PhantomData, mem::size_of, rc::Rc};

    pub struct Affinity {
        previous: libc::cpu_set_t,
        _thread: PhantomData<Rc<()>>,
    }

    impl Drop for Affinity {
        fn drop(&mut self) {
            // SAFETY: this guard cannot leave the thread, and previous came
            // from sched_getaffinity with this exact cpu_set_t size.
            if unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &self.previous) }
                != 0
            {
                eprintln!(
                    "WORKER_AFFINITY_RESTORE_FAILED {}",
                    io::Error::last_os_error()
                );
            }
        }
    }

    pub fn pin_current(cpu: usize) -> io::Result<Affinity> {
        if cpu >= libc::CPU_SETSIZE as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CPU outside fixed affinity set",
            ));
        }
        // SAFETY: cpu_set_t is plain integer storage, valid when zeroed.
        let mut previous: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: getaffinity fills the supplied valid buffer.
        if unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the CPU index was range-checked and the set is initialized.
        if !unsafe { libc::CPU_ISSET(cpu, &previous) } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "CPU outside permitted affinity",
            ));
        }
        // SAFETY: zero-initialized cpu_set_t is a valid empty set.
        let mut requested: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: bounded CPU index and valid buffers.
        unsafe { libc::CPU_SET(cpu, &mut requested) };
        if unsafe { libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &requested) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let guard = Affinity {
            previous,
            _thread: PhantomData,
        };
        let mut actual = requested;
        // SAFETY: valid set output and range-checked CPU index.
        if unsafe { libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut actual) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::CPU_COUNT(&actual) } != 1
            || !unsafe { libc::CPU_ISSET(cpu, &actual) }
            || current_cpu()? != cpu
        {
            return Err(io::Error::other(
                "OS did not honor requested worker affinity",
            ));
        }
        Ok(guard)
    }

    fn current_cpu() -> io::Result<usize> {
        // SAFETY: no inputs or pointers.
        usize::try_from(unsafe { libc::sched_getcpu() }).map_err(|_| io::Error::last_os_error())
    }

    pub fn sample() -> io::Result<ThreadSample> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: clock ID is valid and output points to a timespec.
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ThreadSample {
            cpu: current_cpu()?,
            cpu_nanos: (time.tv_sec as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(time.tv_nsec as u64),
        })
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod native {
    use super::*;
    pub struct Affinity;
    pub fn pin_current(_: usize) -> io::Result<Affinity> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "worker placement unavailable",
        ))
    }
    pub fn sample() -> io::Result<ThreadSample> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "thread CPU sampling unavailable",
        ))
    }
}

pub use native::{Affinity, pin_current, sample};

pub mod rank_masks;

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn current_thread_affinity_is_verified() {
        std::thread::spawn(|| {
            let first = sample().unwrap();
            let guard = pin_current(first.cpu).unwrap();
            let second = sample().unwrap();
            assert_eq!(first.cpu, second.cpu);
            assert!(second.cpu_nanos >= first.cpu_nanos);
            drop(guard);
            assert!(sample().is_ok());
            assert!(pin_current(usize::MAX).is_err());
        })
        .join()
        .unwrap();
    }
}
