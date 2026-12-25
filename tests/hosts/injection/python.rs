use crate::support::*;
use anyhow::Result;
use serde_json::Value;
use std::{
    fs,
    process::{Command, Stdio},
    time::Duration,
};

/// Start a target interpreter that runs `setup`, then signals readiness and
/// sleeps. Its stderr is captured so a failed injection can be diagnosed.
fn start_target(app: &App, setup: &str) -> Result<OwnedProcess> {
    let ready = app.directory.join("target-ready");
    let host_temp = app.directory.join("host-temp");
    fs::create_dir_all(&host_temp)?;
    let script = format!("import sys, time\n{setup}\nopen(sys.argv[1], 'w').close()\ntime.sleep(120)\n");
    let mut command = Command::new(base_python()?);
    command
        .args(["-I", "-c", &script])
        .arg(&ready)
        // The injector and host must not need matching temporary directories.
        .env("TEMP", &host_temp)
        .env("TMP", &host_temp)
        .current_dir(&app.directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(app.directory.join("target.stderr"))?);
    hidden(&mut command);
    let mut target = OwnedProcess(command.spawn()?);
    wait_until(Duration::from_secs(15), || {
        anyhow::ensure!(
            target.0.try_wait()?.is_none(),
            "target exited: {}",
            fs::read_to_string(app.directory.join("target.stderr"))?
        );
        Ok(ready.is_file())
    })?;
    Ok(target)
}

/// Attach into a plain CPython process with flint's own injector — no host
/// application and no third-party injector — then execute through it and confirm
/// a second attach is idempotent. This is Windows-only and does real process
/// injection, so it runs in the host suite.
#[cfg(windows)]
#[test]
#[ignore = "real injection: run `cargo xtask test hosts` on Windows"]
fn attaches_a_plain_python_process_and_executes() -> Result<()> {
    let app = App::evidence("attach-python");
    let target = start_target(&app, "")?;
    let pid = target.0.id();

    let attached = app
        .call(
            "attach",
            &[
                "--pid",
                &pid.to_string(),
                "--host-kind",
                "standalone_python",
                "--name",
                "Injected",
            ],
            0,
        )
        .map_err(|error| {
            let stderr = fs::read_to_string(app.directory.join("target.stderr")).unwrap_or_default();
            anyhow::anyhow!("{error}\ntarget stderr: {stderr}")
        })?;
    anyhow::ensure!(attached["pid"].as_u64() == Some(pid as u64), "wrong pid: {attached}");
    let instance = attached["instance_id"].as_str().unwrap().to_string();

    // The injected Bridge executes host code and reports the target's own pid.
    let workflow = app.workflow("Attach")?;
    let execution = app.execute(&instance, &workflow, "import os; print('attached', os.getpid())", 0)?;
    let mut detail = Value::Null;
    wait_until(Duration::from_secs(30), || {
        detail = app.details(&workflow, &execution, 0)?;
        Ok(matches!(detail["status"].as_str(), Some("succeeded" | "failed")))
    })?;
    anyhow::ensure!(detail["status"] == "succeeded", "execution failed: {detail}");
    anyhow::ensure!(
        detail["stdout"].as_str().unwrap().contains(&format!("attached {pid}")),
        "unexpected output: {detail}"
    );

    // Re-attaching with the same configuration reuses the instance and adds no
    // second one.
    let again = app.call(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "standalone_python",
            "--name",
            "Injected",
        ],
        0,
    )?;
    anyhow::ensure!(again["instance_id"] == instance, "re-attach changed instance: {again}");
    let instances = app.connected("standalone_python")?;
    anyhow::ensure!(instances.len() == 1, "expected one instance: {instances:?}");

    // A new name requires the bootstrap to dispatch another plan; finding the
    // existing instance cannot make this attach succeed.
    let renamed = app.call(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "standalone_python",
            "--name",
            "Reattached",
        ],
        0,
    )?;
    let instances = app.connected("standalone_python")?;
    anyhow::ensure!(
        instances.len() == 1,
        "expected one instance after rename: {instances:?}"
    );
    anyhow::ensure!(
        instances[0]["pid"].as_u64() == Some(pid as u64)
            && instances[0]["registration"]["name"] == "Reattached"
            && instances[0]["instance_id"] == renamed["instance_id"],
        "attach did not register the new name in the target: {instances:?}"
    );

    // While host code runs the session is Busy (`execution_ready = true`), so
    // `flint attach` succeeds without altering settings; `--force` detaches and re-attaches.
    let release = app.directory.join("release-busy-execution");
    let code = format!(
        "import time\nfrom pathlib import Path\nprint('busy', flush=True)\nwhile not Path({}).exists():\n    time.sleep(0.05)",
        serde_json::json!(release.to_string_lossy().as_ref())
    );
    let busy = app.call(
        "exec",
        &[
            "--instance-id",
            renamed["instance_id"].as_str().unwrap(),
            "--workflow-id",
            &workflow,
            "--detach",
            "--code",
            &code,
        ],
        0,
    )?;
    wait_until(Duration::from_secs(30), || {
        Ok(app.details(&workflow, &busy, 0)?["stdout"]
            .as_str()
            .is_some_and(|stdout| stdout.contains("busy")))
    })?;
    let while_busy = app.call(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "standalone_python",
            "--name",
            "ShouldNotApplyWhileBusy",
        ],
        0,
    )?;
    anyhow::ensure!(
        while_busy["registration"]["name"] == "Reattached"
            && while_busy["registration"]["execution_ready"] == true
            && while_busy["registration"]["session_state"] == "busy",
        "attach while Busy must succeed without changing settings: {while_busy}"
    );
    let forced = app.call(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "standalone_python",
            "--name",
            "ForcedReattached",
            "--force",
        ],
        0,
    )?;
    anyhow::ensure!(
        forced["registration"]["name"] == "ForcedReattached"
            && forced["registration"]["execution_ready"] == true
            && forced["registration"]["session_state"] == "ready",
        "attach --force must detach and re-attach cleanly: {forced}"
    );
    wait_until(Duration::from_secs(30), || {
        Ok(app.details(&workflow, &busy, 1)?["status"] == "failed")
    })?;
    fs::write(&release, b"release")?;
    let after_force = app.execute(
        forced["instance_id"].as_str().unwrap(),
        &workflow,
        "print('after-force')",
        0,
    )?;
    anyhow::ensure!(
        app.details(&workflow, &after_force, 0)?["stdout"] == "after-force\n",
        "execution must succeed after attach --force"
    );
    Ok(())
}

/// A process whose claim is held outside the attach path cannot receive a
/// Bridge, and attach reports the injected side's reason instead of timing out.
#[cfg(windows)]
#[test]
#[ignore = "real injection: run `cargo xtask test hosts` on Windows"]
fn attach_reports_why_the_injected_bridge_could_not_start() -> Result<()> {
    let app = App::evidence("attach-python-claimed");
    app.call("start", &[], 0)?;
    let bundle = serde_json::to_string(&app.export("python")?.to_string_lossy())?;
    // A core created directly, not through the interpreter's Bridge, holds the
    // claim where the injected host Bridge cannot reuse it.
    let target = start_target(
        &app,
        &format!(
            "sys.path.insert(0, {bundle})\n\
             from flint_bridge.connection.native_core import NativeCore\n\
             from flint_bridge.execution.session import ExecutionSession\n\
             from flint_bridge.execution.executor import CodeExecutor\n\
             from flint_bridge.execution.scheduling import CallbackQueue\n\
             core = NativeCore({{'host': 'standalone_python', 'runtime_version': 'holder',\n\
                                 'settings': {{'address': '127.0.0.1', 'port': 1, 'name': 'holder'}}}},\n\
                               ExecutionSession(CodeExecutor(), CallbackQueue()))"
        ),
    )?;
    let failed = app.call(
        "attach",
        &["--pid", &target.0.id().to_string(), "--host-kind", "standalone_python"],
        1,
    )?;
    anyhow::ensure!(
        failed["error"]["code"] == "attach_failed",
        "unexpected attach result: {failed}"
    );
    let message = failed["error"]["message"].as_str().unwrap_or_default();
    anyhow::ensure!(
        message.contains("another Bridge already owns this process") && message.contains("runtime_version=holder"),
        "unexpected attach failure: {failed}"
    );
    Ok(())
}
