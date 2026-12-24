//! Python runtime resolution and per-host isolated package provisioning for Companion Bridges.

use anyhow::{Context, Result, bail, ensure};
use flint_contracts::config::StateDir;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const READY_MARKER: &str = ".flint-env-ready";
const MIN_PYTHON_MINOR: u32 = 9;

#[derive(Debug, Clone)]
pub struct ResolvedPython {
    pub executable: PathBuf,
    pub version: String,
    pub abi_tag: String,
}

#[derive(Debug, Clone)]
pub struct PreparedPythonEnv {
    pub python: ResolvedPython,
    pub packages_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrepareEnvOutcome {
    pub host: String,
    pub python: String,
    pub python_version: String,
    pub packages_dir: Option<PathBuf>,
    pub already_prepared: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    #[error("host {host:?} environment is not prepared; run `flint host prepare {host}` first")]
    NotPrepared { host: String },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn is_windows_store_stub(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let lowered = path.to_string_lossy().to_ascii_lowercase();
        lowered.contains(r"\microsoft\windowsapps\")
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn probe_python(candidate: &Path) -> Option<ResolvedPython> {
    if is_windows_store_stub(candidate) {
        return None;
    }
    let mut cmd = Command::new(candidate);
    cmd.args([
        "-I",
        "-c",
        "import sys, sysconfig; print(sys.executable); print(f'{sys.version_info[0]}.{sys.version_info[1]}.{sys.version_info[2]}'); print(f'cp{sys.version_info[0]}{sys.version_info[1]}-{sysconfig.get_platform()}')",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    hide_window(&mut cmd);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines().map(str::trim);
    let exe = PathBuf::from(lines.next()?);
    let version = lines.next()?.to_owned();
    let abi_tag = lines.next()?.to_owned();
    let mut parts = version.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    if major != 3 || minor < MIN_PYTHON_MINOR || is_windows_store_stub(&exe) {
        return None;
    }
    Some(ResolvedPython {
        executable: exe,
        version,
        abi_tag,
    })
}

fn scan_python_root(root: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    // Prefer higher lexicographical versions first (e.g. 3.12 over 3.11).
    dirs.sort();
    dirs.reverse();
    for dir in dirs {
        #[cfg(windows)]
        {
            for rel in ["python.exe", "python/python.exe"] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
        #[cfg(not(windows))]
        {
            for rel in ["bin/python3", "python/bin/python3"] {
                let candidate = dir.join(rel);
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
    }
}

fn bundled_python_runtimes_dir() -> Option<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("runtimes").join("python")))
}

fn managed_python_candidates(state: &StateDir) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if let Some(bundled) = bundled_python_runtimes_dir() {
        scan_python_root(&bundled, &mut found);
    }
    scan_python_root(&state.python_runtimes(), &mut found);
    found
}

fn system_python_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    #[cfg(windows)]
    {
        let mut py_cmd = Command::new("py");
        py_cmd
            .args(["-3", "-c", "import sys; print(sys.executable)"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide_window(&mut py_cmd);
        if let Ok(output) = py_cmd.output() {
            if output.status.success() {
                if let Ok(text) = String::from_utf8(output.stdout) {
                    let path = PathBuf::from(text.trim());
                    if path.is_file() {
                        candidates.push(path);
                    }
                }
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        #[cfg(windows)]
        let names = ["python3.exe", "python.exe"];
        #[cfg(not(windows))]
        let names = ["python3", "python"];
        for dir in env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() && !is_windows_store_stub(&candidate) {
                    candidates.push(candidate);
                }
            }
        }
    }
    candidates
}

/// Resolves the base Python 3.9+ interpreter in priority order:
/// `FLINT_PYTHON` -> bundled/managed runtimes (`<exe_dir>/runtimes/python/`, `state_dir/runtimes/python/`) -> verified system Python.
pub fn resolve_base_python(state: &StateDir) -> Result<ResolvedPython> {
    if let Some(explicit) = env::var_os("FLINT_PYTHON").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(&explicit);
        return probe_python(&path).with_context(|| {
            format!(
                "FLINT_PYTHON={} is not a valid Python 3.{MIN_PYTHON_MINOR}+ interpreter",
                path.display()
            )
        });
    }
    for candidate in managed_python_candidates(state) {
        if let Some(resolved) = probe_python(&candidate) {
            return Ok(resolved);
        }
    }
    for candidate in system_python_candidates() {
        if let Some(resolved) = probe_python(&candidate) {
            return Ok(resolved);
        }
    }
    bail!(
        "no Python 3.{MIN_PYTHON_MINOR}+ runtime found; install Python 3.{MIN_PYTHON_MINOR}+, place a standalone runtime in runtimes/python next to flint or in {}, or set FLINT_PYTHON",
        state.python_runtimes().display()
    )
}

fn env_hash(python: &ResolvedPython, packages: &[String]) -> String {
    let mut sorted = packages.to_vec();
    sorted.sort();
    let canonical = fs::canonicalize(&python.executable).unwrap_or_else(|_| python.executable.clone());
    let exe_key = {
        let text = canonical.to_string_lossy();
        if cfg!(windows) {
            text.to_ascii_lowercase()
        } else {
            text.into_owned()
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(b"flint-python-host-env-v2\0");
    hasher.update(python.abi_tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(exe_key.as_bytes());
    hasher.update(b"\0");
    for package in &sorted {
        hasher.update(package.as_bytes());
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    digest.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

fn packages_dir(state: &StateDir, host_id: &str, python: &ResolvedPython, packages: &[String]) -> PathBuf {
    state.host_envs().join(host_id).join(env_hash(python, packages))
}

/// Returns the ready Python environment for a Companion host without downloading or installing packages.
pub fn resolve_prepared_env(
    state: &StateDir,
    host_id: &str,
    packages: &[String],
) -> Result<PreparedPythonEnv, EnvError> {
    let python = resolve_base_python(state)?;
    if packages.is_empty() {
        return Ok(PreparedPythonEnv {
            python,
            packages_dir: None,
        });
    }
    let dir = packages_dir(state, host_id, &python, packages);
    if !dir.join(READY_MARKER).is_file() {
        return Err(EnvError::NotPrepared {
            host: host_id.to_owned(),
        });
    }
    Ok(PreparedPythonEnv {
        python,
        packages_dir: Some(dir),
    })
}

/// Materializes an isolated package directory for a Companion host atomically.
pub fn prepare_host_env(state: &StateDir, host_id: &str, packages: &[String]) -> Result<PrepareEnvOutcome> {
    let python = resolve_base_python(state)?;
    if packages.is_empty() {
        return Ok(PrepareEnvOutcome {
            host: host_id.to_owned(),
            python: python.executable.display().to_string(),
            python_version: python.version,
            packages_dir: None,
            already_prepared: true,
        });
    }
    let target = packages_dir(state, host_id, &python, packages);
    if target.join(READY_MARKER).is_file() {
        return Ok(PrepareEnvOutcome {
            host: host_id.to_owned(),
            python: python.executable.display().to_string(),
            python_version: python.version,
            packages_dir: Some(target),
            already_prepared: true,
        });
    }

    let parent = target.parent().expect("host env dir has parent");
    fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    let staged = parent.join(format!(
        "{}.{}.tmp",
        target.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staged);
    fs::create_dir_all(&staged).with_context(|| format!("cannot create {}", staged.display()))?;

    let install_result = install_packages(&python, &staged, packages);
    if let Err(error) = install_result {
        let _ = fs::remove_dir_all(&staged);
        return Err(error);
    }
    if let Err(error) = fs::write(staged.join(READY_MARKER), format!("{}\n", python.abi_tag)) {
        let _ = fs::remove_dir_all(&staged);
        return Err(error).context("cannot mark host environment ready");
    }

    match fs::rename(&staged, &target) {
        Ok(()) => {}
        Err(_) if target.join(READY_MARKER).is_file() => {
            let _ = fs::remove_dir_all(&staged);
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staged);
            return Err(error).with_context(|| format!("cannot publish host environment {}", target.display()));
        }
    }

    Ok(PrepareEnvOutcome {
        host: host_id.to_owned(),
        python: python.executable.display().to_string(),
        python_version: python.version,
        packages_dir: Some(target),
        already_prepared: false,
    })
}

fn install_packages(python: &ResolvedPython, target: &Path, packages: &[String]) -> Result<()> {
    let wheel_dir = env::var_os("FLINT_WHEEL_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let index_url = env::var("FLINT_PIP_INDEX_URL").ok().filter(|v| !v.trim().is_empty());

    // Prefer `python -m pip` when available; fall back to `uv pip install` when pip is absent (e.g. minimal venvs).
    if has_pip(&python.executable) {
        let mut cmd = Command::new(&python.executable);
        cmd.args(["-I", "-m", "pip", "install", "--disable-pip-version-check", "--target"])
            .arg(target);
        if let Some(dir) = &wheel_dir {
            cmd.arg("--no-index").arg("--find-links").arg(dir);
        } else if let Some(url) = &index_url {
            cmd.arg("--index-url").arg(url);
        }
        for package in packages {
            cmd.arg(package);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        hide_window(&mut cmd);
        let output = cmd.output().context("cannot run pip to install host packages")?;
        ensure!(
            output.status.success(),
            "pip install failed for {:?}: {}",
            packages,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        return Ok(());
    }

    let mut cmd = Command::new("uv");
    cmd.args(["pip", "install", "--python"])
        .arg(&python.executable)
        .arg("--target")
        .arg(target);
    if let Some(dir) = &wheel_dir {
        cmd.arg("--no-index").arg("--find-links").arg(dir);
    } else if let Some(url) = &index_url {
        cmd.arg("--index-url").arg(url);
    }
    for package in packages {
        cmd.arg(package);
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide_window(&mut cmd);
    let output = cmd
        .output()
        .context("neither `python -m pip` nor `uv` is available to install host packages")?;
    ensure!(
        output.status.success(),
        "uv pip install failed for {:?}: {}",
        packages,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn has_pip(python: &Path) -> bool {
    let mut cmd = Command::new(python);
    cmd.args(["-I", "-m", "pip", "--version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_window(&mut cmd);
    cmd.status().is_ok_and(|s| s.success())
}
