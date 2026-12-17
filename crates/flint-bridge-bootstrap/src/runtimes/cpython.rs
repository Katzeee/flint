//! Enter Flint's Python attach adapter on the host's CPython runtime.

use crate::os::{export, find_module_by, list_modules};
use anyhow::{Context, Result};
use flint_contracts::attach::CpythonPlan;
use std::{ffi::CString, mem::transmute, os::raw::c_char, path::Path};
use windows_sys::Win32::Foundation::HMODULE;

/// Complete CPython C-API subset required to execute bootstrap source in a host process.
struct CpythonApi {
    is_initialized: unsafe extern "C" fn() -> i32,
    gil_ensure: unsafe extern "C" fn() -> i32,
    gil_release: unsafe extern "C" fn(i32),
    run_string: unsafe extern "C" fn(*const c_char) -> i32,
}

impl CpythonApi {
    unsafe fn try_load(module: HMODULE) -> Option<Self> {
        Some(Self {
            is_initialized: transmute::<*const (), unsafe extern "C" fn() -> i32>(
                export(module, b"Py_IsInitialized\0").ok()?,
            ),
            gil_ensure: transmute::<*const (), unsafe extern "C" fn() -> i32>(
                export(module, b"PyGILState_Ensure\0").ok()?,
            ),
            gil_release: transmute::<*const (), unsafe extern "C" fn(i32)>(
                export(module, b"PyGILState_Release\0").ok()?,
            ),
            run_string: transmute::<*const (), unsafe extern "C" fn(*const c_char) -> i32>(
                export(module, b"PyRun_SimpleString\0").ok()?,
            ),
        })
    }
}

pub(crate) fn attach(plan: &CpythonPlan, report_path: &Path) -> Result<()> {
    unsafe {
        // Injecting this library just changed the module list, so an immediate
        // enumeration can miss the interpreter; retry until a loaded module
        // exposes the full required CPython API and reports initialized. This
        // skips partial/Limited API shims such as python3.dll.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let api = loop {
            if let Some(api) =
                find_module_by(|module| CpythonApi::try_load(module).filter(|a| (a.is_initialized)() != 0))
            {
                break api;
            }
            if std::time::Instant::now() >= deadline {
                return Err(anyhow::anyhow!(
                    "no initialized CPython runtime is loaded in the host; modules seen: {}",
                    list_modules().join(", ")
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };

        let source = CString::new(source(plan, report_path)?).context("attach source contains a NUL byte")?;
        let gil = (api.gil_ensure)();
        let code = (api.run_string)(source.as_ptr());
        (api.gil_release)(gil);
        if code != 0 {
            return Err(anyhow::anyhow!("the host CPython runtime rejected the attach source"));
        }
        Ok(())
    }
}

/// Encode at the Python boundary so paths and names remain data in the plan.
fn source(plan: &CpythonPlan, report_path: &Path) -> Result<String> {
    Ok(format!(
        "import sys\n\
         if {root} not in sys.path:\n    sys.path.insert(0, {root})\n\
         from flint_bridge.attach import start\n\
         start({plan}, {report_path})\n",
        root = serde_json::to_string(&plan.import_root)?,
        plan = serde_json::to_string(&serde_json::to_string(plan)?)?,
        report_path = serde_json::to_string(report_path)?,
    ))
}

#[cfg(test)]
mod tests;
