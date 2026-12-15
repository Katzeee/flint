//! Built-in OS shell discovery and hardened subprocess execution.
//!
//! On Windows, every execution runs inside a non-inheritable Job Object attached
//! while the child process is suspended, drains stdout/stderr concurrently with a
//! bounded post-exit drain window, and isolates user PowerShell code in an
//! exclusively created temporary `.ps1` file invoked from an outer wrapper so
//! `using` and `param(...)` blocks stay at the top of the user's script.

use anyhow::{Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;

pub const PIPE_DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);
const PIPE_CHUNK_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    PowerShellCore,
    WindowsPowerShell,
    Cmd,
    Posix,
}

#[derive(Clone, Debug)]
pub struct ShellRuntime {
    pub kind: ShellKind,
    pub executable: PathBuf,
    pub version: String,
}

#[derive(Debug)]
pub enum ShellOutput {
    Stdout(String),
    Stderr(String),
}

#[derive(Debug)]
pub struct ShellOutcome {
    pub exit_code: i32,
    pub terminated: bool,
}

/// Handle allowing the backend to forcibly terminate a running shell's process tree
/// when a remote assistance session pauses, disconnects, or closes.
#[derive(Clone)]
pub struct ShellJobHandle {
    inner: Arc<Mutex<Option<PlatformJob>>>,
}

impl ShellJobHandle {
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
}

struct TempScriptGuard(PathBuf);

impl Drop for TempScriptGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Resolves the preferred trusted OS shell executable and probes its version string.
pub fn resolve_shell() -> Result<ShellRuntime> {
    #[cfg(windows)]
    {
        resolve_windows_shell()
    }
    #[cfg(not(windows))]
    {
        resolve_posix_shell()
    }
}

#[cfg(windows)]
fn resolve_windows_shell() -> Result<ShellRuntime> {
    if let Some(pwsh) = find_pwsh() {
        let version = probe_powershell_version(&pwsh).unwrap_or_else(|| "pwsh".into());
        return Ok(ShellRuntime {
            kind: ShellKind::PowerShellCore,
            executable: pwsh,
            version,
        });
    }
    if let Some(ps) = find_windows_powershell() {
        let version = probe_powershell_version(&ps).unwrap_or_else(|| "Windows PowerShell".into());
        return Ok(ShellRuntime {
            kind: ShellKind::WindowsPowerShell,
            executable: ps,
            version,
        });
    }
    let cmd = find_cmd().context("no supported Windows shell found")?;
    Ok(ShellRuntime {
        kind: ShellKind::Cmd,
        executable: cmd,
        version: "cmd.exe".into(),
    })
}

#[cfg(windows)]
fn find_pwsh() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let pf = PathBuf::from(pf);
        candidates.push(pf.join(r"PowerShell\7\pwsh.exe"));
        candidates.push(pf.join(r"PowerShell\7-preview\pwsh.exe"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.is_absolute() {
                candidates.push(dir.join("pwsh.exe"));
            }
        }
    }
    candidates
        .into_iter()
        .find(|p| p.is_absolute() && p.is_file())
        .and_then(|p| fs::canonicalize(&p).ok().or(Some(p)))
        .map(strip_verbatim_prefix)
}

#[cfg(windows)]
fn find_windows_powershell() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from)?;
    let path = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    path.is_file().then_some(path)
}

#[cfg(windows)]
fn find_cmd() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("SystemRoot").map(PathBuf::from) {
        let path = root.join(r"System32\cmd.exe");
        if path.is_file() {
            return Some(path);
        }
    }
    std::env::var_os("ComSpec")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

#[cfg(windows)]
fn probe_powershell_version(executable: &Path) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let output = Command::new(executable)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$PSVersionTable.PSVersion.ToString()",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let ver = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if ver.is_empty() {
        return None;
    }
    let name = if executable
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("pwsh.exe"))
    {
        "PowerShell"
    } else {
        "Windows PowerShell"
    };
    Some(format!("{name} {ver}"))
}

#[cfg(not(windows))]
fn resolve_posix_shell() -> Result<ShellRuntime> {
    let executable = std::env::var_os("SHELL")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
        .unwrap_or_else(|| PathBuf::from("/bin/sh"));
    let name = executable
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "sh".into());
    Ok(ShellRuntime {
        kind: ShellKind::Posix,
        executable,
        version: name,
    })
}

fn create_private_script(script_dir: &Path, extension: &str, contents: &[u8]) -> Result<TempScriptGuard> {
    fs::create_dir_all(script_dir)
        .with_context(|| format!("cannot create shell script directory {}", script_dir.display()))?;
    for _ in 0..8 {
        let name = format!("flint-shell-{}.{extension}", uuid::Uuid::new_v4().simple());
        let path = script_dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(contents)
                    .with_context(|| format!("cannot write shell script {}", path.display()))?;
                file.flush()?;
                return Ok(TempScriptGuard(path));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot create shell script {}", path.display()));
            }
        }
    }
    anyhow::bail!("cannot allocate a unique shell script path")
}

/// Runs `code` using `runtime`, invoking `on_started` with the process-tree handle BEFORE
/// the child begins executing, streaming stdout/stderr to `output_tx`, and returning the outcome.
pub fn run_shell_script(
    runtime: &ShellRuntime,
    script_dir: &Path,
    code: &str,
    output_tx: mpsc::UnboundedSender<ShellOutput>,
    on_started: impl FnOnce(ShellJobHandle),
) -> Result<ShellOutcome> {
    #[cfg(windows)]
    {
        windows_impl::run(runtime, script_dir, code, output_tx, on_started)
    }
    #[cfg(not(windows))]
    {
        posix_impl::run(runtime, script_dir, code, output_tx, on_started)
    }
}

fn spawn_pipe_reader(
    mut reader: fs::File,
    is_stderr: bool,
    tx: mpsc::UnboundedSender<ShellOutput>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; PIPE_CHUNK_BYTES];
        let mut pending = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    let chunk = drain_valid_utf8(&mut pending);
                    if !chunk.is_empty() {
                        let msg = if is_stderr {
                            ShellOutput::Stderr(chunk)
                        } else {
                            ShellOutput::Stdout(chunk)
                        };
                        if tx.send(msg).is_err() {
                            break;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if !pending.is_empty() {
            let chunk = String::from_utf8_lossy(&pending).into_owned();
            let msg = if is_stderr {
                ShellOutput::Stderr(chunk)
            } else {
                ShellOutput::Stdout(chunk)
            };
            let _ = tx.send(msg);
        }
    })
}

fn drain_valid_utf8(pending: &mut Vec<u8>) -> String {
    match std::str::from_utf8(pending) {
        Ok(valid) => {
            let out = valid.to_owned();
            pending.clear();
            out
        }
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            let mut out = String::new();
            if valid_up_to > 0 {
                out.push_str(std::str::from_utf8(&pending[..valid_up_to]).unwrap());
                pending.drain(..valid_up_to);
            }
            if let Some(error_len) = err.error_len() {
                out.push('\u{FFFD}');
                pending.drain(..error_len);
                out.push_str(&drain_valid_utf8(pending));
            }
            out
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::{
        ffi::OsStr,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        },
        ptr::{null, null_mut},
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
        Security::SECURITY_ATTRIBUTES,
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
                TerminateJobObject,
            },
            Pipes::CreatePipe,
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess,
                INFINITE, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
                WaitForSingleObject,
            },
        },
    };

    pub(super) struct PlatformJob {
        handle: HANDLE,
        terminated: Arc<AtomicBool>,
    }

    // Safety: Win32 Job Object handles are kernel handles safe to send/close from any thread.
    unsafe impl Send for PlatformJob {}

    impl PlatformJob {
        fn new(terminated: Arc<AtomicBool>) -> Result<Self> {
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

        fn assign(&self, process: HANDLE) -> Result<()> {
            let ok = unsafe { AssignProcessToJobObject(self.handle, process) };
            if ok == 0 {
                return Err(std::io::Error::last_os_error()).context("cannot assign shell process to Job Object");
            }
            Ok(())
        }

        pub(super) fn terminate(self) -> Result<()> {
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

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
                self.0 = null_mut();
            }
        }
    }

    fn create_inheritable_pipe() -> Result<(fs::File, OwnedHandle)> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read_h: HANDLE = null_mut();
        let mut write_h: HANDLE = null_mut();
        let ok = unsafe { CreatePipe(&mut read_h, &mut write_h, &sa, 0) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("cannot create output pipe");
        }
        // Keep the parent's read end strictly non-inheritable so child/grandchild never retain it.
        let ok = unsafe { SetHandleInformation(read_h, HANDLE_FLAG_INHERIT, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                CloseHandle(read_h);
                CloseHandle(write_h);
            }
            return Err(err).context("cannot mark pipe read handle non-inheritable");
        }
        let read_file = unsafe { fs::File::from_raw_handle(read_h) };
        Ok((read_file, OwnedHandle(write_h)))
    }

    fn encode_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn build_command_line(runtime: &ShellRuntime, script_path: &Path) -> String {
        let exe = runtime.executable.to_string_lossy();
        let script = script_path.to_string_lossy();
        match runtime.kind {
            ShellKind::PowerShellCore | ShellKind::WindowsPowerShell => {
                // Single-quoted PowerShell literal escapes single quotes by doubling them.
                let ps_escaped = script.replace('\'', "''");
                // Outer wrapper sets UTF-8 encoding before invoking the user script so
                // `using` and `param(...)` at line 1 of the user script stay valid.
                let wrapper = format!(
                    "[Console]::InputEncoding = [Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new($false); $global:LASTEXITCODE = 0; & '{ps_escaped}'; $flintOk = $?; $flintCode = $LASTEXITCODE; if ($null -ne $flintCode -and $flintCode -ne 0) {{ exit $flintCode }}; if (-not $flintOk) {{ exit 1 }}; exit 0"
                );
                let wrapper_escaped = wrapper.replace('"', "\\\"");
                format!(
                    "\"{exe}\" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"{wrapper_escaped}\""
                )
            }
            ShellKind::Cmd | ShellKind::Posix => {
                format!("\"{exe}\" /d /s /c \"\"{script}\"\"")
            }
        }
    }

    pub(super) fn run(
        runtime: &ShellRuntime,
        script_dir: &Path,
        code: &str,
        output_tx: mpsc::UnboundedSender<ShellOutput>,
        on_started: impl FnOnce(ShellJobHandle),
    ) -> Result<ShellOutcome> {
        let script_guard = match runtime.kind {
            ShellKind::PowerShellCore => create_private_script(script_dir, "ps1", code.as_bytes())?,
            ShellKind::WindowsPowerShell => {
                // Windows PowerShell 5.1 requires a UTF-8 BOM to decode non-ASCII `.ps1` files as UTF-8.
                let mut bytes = Vec::with_capacity(3 + code.len());
                bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                bytes.extend_from_slice(code.as_bytes());
                create_private_script(script_dir, "ps1", &bytes)?
            }
            ShellKind::Cmd | ShellKind::Posix => {
                let normalized = code.replace("\r\n", "\n").replace('\n', "\r\n");
                let wrapped = format!("@echo off\r\nchcp 65001 >nul\r\n{normalized}\r\nexit /b %ERRORLEVEL%\r\n");
                create_private_script(script_dir, "cmd", wrapped.as_bytes())?
            }
        };

        let nul_in = fs::File::open("NUL").context("cannot open NUL for shell stdin")?;
        let ok = unsafe { SetHandleInformation(nul_in.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("cannot make NUL stdin inheritable");
        }
        let (stdout_read, stdout_write) = create_inheritable_pipe()?;
        let (stderr_read, stderr_write) = create_inheritable_pipe()?;

        let terminated = Arc::new(AtomicBool::new(false));
        let job = PlatformJob::new(terminated.clone())?;

        let app_wide = encode_wide(runtime.executable.as_os_str());
        let mut cmd_wide = encode_wide(OsStr::new(&build_command_line(runtime, &script_guard.0)));

        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = size_of::<STARTUPINFOW>() as u32;
        startup.dwFlags = STARTF_USESTDHANDLES;
        startup.hStdInput = nul_in.as_raw_handle();
        startup.hStdOutput = stdout_write.0;
        startup.hStdError = stderr_write.0;

        let mut proc_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let created = unsafe {
            CreateProcessW(
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                null(),
                null(),
                &startup,
                &mut proc_info,
            )
        };
        // Drop write ends in the parent immediately so EOF arrives once child exits.
        drop(stdout_write);
        drop(stderr_write);
        drop(nul_in);

        if created == 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("cannot start shell {}", runtime.executable.display()));
        }

        let proc_handle = OwnedHandle(proc_info.hProcess);
        let thread_handle = OwnedHandle(proc_info.hThread);

        if let Err(error) = job.assign(proc_handle.0) {
            unsafe { TerminateProcess(proc_handle.0, 1) };
            return Err(error);
        }

        let job_handle = ShellJobHandle {
            inner: Arc::new(Mutex::new(Some(job))),
        };
        on_started(job_handle.clone());

        let resumed = unsafe { ResumeThread(thread_handle.0) };
        if resumed == u32::MAX {
            let err = std::io::Error::last_os_error();
            let _ = job_handle.terminate();
            return Err(err).context("cannot resume shell process");
        }
        drop(thread_handle);

        let out_reader = spawn_pipe_reader(stdout_read, false, output_tx.clone());
        let err_reader = spawn_pipe_reader(stderr_read, true, output_tx);

        unsafe { WaitForSingleObject(proc_handle.0, INFINITE) };
        let mut raw_code: u32 = 1;
        unsafe { GetExitCodeProcess(proc_handle.0, &mut raw_code) };
        drop(proc_handle);

        // Drain stdout/stderr concurrently for at most PIPE_DRAIN_AFTER_EXIT after child exit
        // so a detached grandchild holding inherited pipe handles cannot hang the execution.
        let deadline = Instant::now() + PIPE_DRAIN_AFTER_EXIT;
        wait_join_until(out_reader, deadline);
        wait_join_until(err_reader, deadline);

        // Release the Job Object if not already explicitly terminated (cleans up any lingering
        // descendants via KILL_ON_JOB_CLOSE).
        let _ = job_handle.inner.lock().unwrap().take();

        drop(script_guard);
        Ok(ShellOutcome {
            exit_code: raw_code as i32,
            terminated: terminated.load(Ordering::SeqCst),
        })
    }

    fn wait_join_until(handle: std::thread::JoinHandle<()>, deadline: Instant) {
        while !handle.is_finished() {
            if Instant::now() >= deadline {
                // Leave the detached reader thread to finish once the OS closes pipes.
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = handle.join();
    }
}

#[cfg(not(windows))]
mod posix_impl {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    pub(super) struct PlatformJob {
        pid: u32,
        terminated: Arc<AtomicBool>,
    }

    impl PlatformJob {
        pub(super) fn terminate(self) -> Result<()> {
            self.terminated.store(true, Ordering::SeqCst);
            let _ = Command::new("kill").args(["-9", &self.pid.to_string()]).status();
            Ok(())
        }
    }

    pub(super) fn run(
        runtime: &ShellRuntime,
        script_dir: &Path,
        code: &str,
        output_tx: mpsc::UnboundedSender<ShellOutput>,
        on_started: impl FnOnce(ShellJobHandle),
    ) -> Result<ShellOutcome> {
        let script_guard = create_private_script(script_dir, "sh", code.as_bytes())?;
        let mut child = Command::new(&runtime.executable)
            .arg(&script_guard.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot start shell {}", runtime.executable.display()))?;
        let terminated = Arc::new(AtomicBool::new(false));
        let job_handle = ShellJobHandle {
            inner: Arc::new(Mutex::new(Some(PlatformJob {
                pid: child.id(),
                terminated: terminated.clone(),
            }))),
        };
        on_started(job_handle.clone());
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let out_reader = std::thread::spawn(move || {
            let mut r = stdout;
            let mut buf = vec![0u8; PIPE_CHUNK_BYTES];
            let mut pending = Vec::new();
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                pending.extend_from_slice(&buf[..n]);
                let chunk = drain_valid_utf8(&mut pending);
                if !chunk.is_empty() && output_tx.send(ShellOutput::Stdout(chunk)).is_err() {
                    break;
                }
            }
            if !pending.is_empty() {
                let _ = output_tx.send(ShellOutput::Stdout(String::from_utf8_lossy(&pending).into_owned()));
            }
        });
        let err_reader = std::thread::spawn(move || {
            let mut r = stderr;
            let mut buf = vec![0u8; PIPE_CHUNK_BYTES];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        });
        let status = child.wait()?;
        let deadline = Instant::now() + PIPE_DRAIN_AFTER_EXIT;
        while (!out_reader.is_finished() || !err_reader.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = job_handle.inner.lock().unwrap().take();
        drop(script_guard);
        Ok(ShellOutcome {
            exit_code: status.code().unwrap_or(1),
            terminated: terminated.load(Ordering::SeqCst),
        })
    }
}

#[cfg(windows)]
use windows_impl::PlatformJob;

#[cfg(not(windows))]
use posix_impl::PlatformJob;

#[cfg(test)]
mod tests;
