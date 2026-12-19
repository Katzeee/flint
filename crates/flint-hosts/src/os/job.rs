//! OS process-tree containment shared by the built-in shell and Companion Bridges.

use anyhow::{Context, Result};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[cfg(windows)]
pub(crate) use windows_impl::PlatformJob;

#[cfg(not(windows))]
pub(crate) use posix_impl::PlatformJob;

/// Handle allowing callers to forcibly terminate a managed subprocess tree.
#[derive(Clone)]
pub struct ProcessJobHandle {
    inner: Arc<Mutex<Option<PlatformJob>>>,
}

impl ProcessJobHandle {
    pub(crate) fn new(job: PlatformJob) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(job))),
        }
    }

    /// Assigns `child` to a new OS process job handle that tears down its tree on terminate or drop.
    pub fn attach_child(child: &std::process::Child) -> Result<Self> {
        let terminated = Arc::new(AtomicBool::new(false));
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let job = PlatformJob::new(terminated)?;
            job.assign(child.as_raw_handle())?;
            Ok(Self::new(job))
        }
        #[cfg(not(windows))]
        {
            Ok(Self::new(PlatformJob::from_pid(child.id(), terminated)))
        }
    }

    pub fn terminate(&self) -> Result<()> {
        let mut guard = self.inner.lock().unwrap();
        if let Some(job) = guard.take() {
            job.terminate()?;
        }
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.inner.lock().unwrap().is_some()
    }

    pub fn release(&self) {
        let _ = self.inner.lock().unwrap().take();
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::{
        mem::size_of,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
        Security::SECURITY_ATTRIBUTES,
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
            TerminateJobObject,
        },
    };

    pub(crate) struct PlatformJob {
        handle: HANDLE,
        terminated: Arc<AtomicBool>,
    }

    // Safety: Win32 Job Object handles are kernel handles safe to send/close from any thread.
    unsafe impl Send for PlatformJob {}

    impl PlatformJob {
        pub(crate) fn new(terminated: Arc<AtomicBool>) -> Result<Self> {
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: 0,
            };
            let handle = unsafe { CreateJobObjectW(&sa, null()) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error()).context("cannot create Windows Job Object");
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                unsafe { CloseHandle(handle) };
                return Err(err).context("cannot configure Windows Job Object");
            }
            Ok(Self { handle, terminated })
        }

        pub(crate) fn assign(&self, process: HANDLE) -> Result<()> {
            let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error()).context("cannot assign process to Job Object");
            }
            Ok(())
        }

        pub(crate) fn terminate(self) -> Result<()> {
            self.terminated.store(true, Ordering::SeqCst);
            let ok = unsafe { TerminateJobObject(self.handle, 1) };
            let err = if ok == 0 {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            // Drop closes the last handle, also triggering KILL_ON_JOB_CLOSE.
            drop(self);
            if let Some(err) = err {
                return Err(err).context("cannot terminate Windows Job Object");
            }
            Ok(())
        }
    }

    impl Drop for PlatformJob {
        fn drop(&mut self) {
            if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.handle) };
                self.handle = null_mut();
            }
        }
    }
}

#[cfg(not(windows))]
mod posix_impl {
    use super::*;
    use std::process::Command;

    pub(crate) struct PlatformJob {
        pid: u32,
        terminated: Arc<AtomicBool>,
    }

    impl PlatformJob {
        pub(crate) fn from_pid(pid: u32, terminated: Arc<AtomicBool>) -> Self {
            Self { pid, terminated }
        }

        pub(crate) fn terminate(self) -> Result<()> {
            self.terminated.store(true, Ordering::SeqCst);
            let _ = Command::new("kill").args(["-9", &self.pid.to_string()]).status();
            Ok(())
        }
    }
}
