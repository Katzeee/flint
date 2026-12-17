use crate::hosts::host_executable;
use crate::support::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// A zero-plugin Unreal Editor project starts with PythonScriptPlugin enabled,
/// is discovered automatically, attaches without explicit --host-kind, executes
/// Editor APIs on the Game Thread, survives exceptions and re-attaches, and
/// shuts down cleanly.
#[cfg(windows)]
#[test]
#[ignore = "real host: set FLINT_UNREAL_EXE and run `cargo xtask test hosts`"]
fn attaches_an_unreal_editor_and_executes_on_the_game_thread() -> Result<()> {
    let executable = host_executable("FLINT_UNREAL_EXE")?;
    let app = App::evidence("attach-unreal");
    app.call("start", &[], 0)?;

    let ue_path = |path: &Path| PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"));
    let project_dir = app.directory.join("unreal-project");
    fs::create_dir_all(&project_dir)?;
    let project_file = project_dir.join("FlintAttachTest.uproject");
    fs::write(
        &project_file,
        r#"{
  "FileVersion": 3,
  "EngineAssociation": "",
  "Category": "",
  "Description": "Flint Unreal attach test"
}"#,
    )?;

    let log = app.directory.join("unreal.log");
    let mut command = Command::new(executable);
    command
        .arg(ue_path(&project_file))
        .args(["-nosplash", "-nop4", "-unattended"])
        .arg(format!("-abslog={}", ue_path(&log).display()))
        .current_dir(ue_path(&project_dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(app.directory.join("unreal.stderr"))?);
    hidden(&mut command);
    let mut host = OwnedProcess(command.spawn()?);
    let pid = host.0.id();

    wait_until(Duration::from_secs(300), || {
        anyhow::ensure!(
            host.0.try_wait()?.is_none(),
            "Unreal Editor exited early; inspect {}",
            log.display()
        );
        let ready = fs::read_to_string(&log)
            .map(|text| text.contains("LogLoad: (Engine Initialization) Total time:"))
            .unwrap_or(false);
        Ok(ready)
    })
    .context("waiting for Unreal Editor initialization")?;

    // Process discovery recognizes UnrealEditor.exe as an attachable unreal host.
    wait_until(Duration::from_secs(30), || {
        let apps = app.call("apps", &[], 0)?;
        Ok(apps["apps"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["pid"].as_u64() == Some(pid as u64)
                    && entry["host"] == "unreal"
                    && entry["candidate"]["attachable"] == true
            })
        }))
    })
    .context("discovering UnrealEditor.exe")?;

    // Zero-config attach without --host-kind.
    let attached = app
        .call("attach", &["--pid", &pid.to_string()], 0)
        .context("initial Unreal attach")?;
    anyhow::ensure!(attached["host"] == "unreal", "unexpected host: {attached}");
    let instance = attached["instance_id"].as_str().unwrap().to_string();

    // Execute real Unreal Editor APIs on the Game Thread.
    let workflow = app.workflow("Unreal Attach")?;
    let script = app.directory.join("unreal_ops.py");
    fs::write(
        &script,
        r#"import threading, unreal

assert threading.current_thread() is threading.main_thread(), (
    f"expected main thread, got {threading.current_thread()} vs {threading.main_thread()}"
)
print("ENGINE:", unreal.SystemLibrary.get_engine_version())
sub = unreal.get_editor_subsystem(unreal.EditorActorSubsystem)
before = len(sub.get_all_level_actors())
actor = sub.spawn_actor_from_class(unreal.StaticMeshActor, unreal.Vector(10.0, 20.0, 30.0))
actor.set_actor_label("FlintAttachTestActor")
during = len(sub.get_all_level_actors())
destroyed = sub.destroy_actor(actor)
after = len(sub.get_all_level_actors())
print("ACTORS:", before, during, after, destroyed)
"#,
    )?;
    let exec = app.call(
        "exec",
        &[
            "--instance-id",
            &instance,
            "--workflow-id",
            &workflow,
            "--file",
            &script.to_string_lossy(),
        ],
        0,
    )?;
    let detail = app.details(&workflow, &exec, 0)?;
    anyhow::ensure!(detail["status"] == "succeeded", "execution failed: {detail}");
    let stdout = detail["stdout"].as_str().unwrap_or_default();
    anyhow::ensure!(
        stdout.contains("ENGINE:") && stdout.contains("ACTORS:") && stdout.contains("True"),
        "unexpected Unreal execution output: {detail}"
    );

    // Exception is reported cleanly and does not break subsequent executions.
    let failed = app.call(
        "exec",
        &[
            "--instance-id",
            &instance,
            "--workflow-id",
            &workflow,
            "--code",
            "raise ValueError('expected unreal error')",
        ],
        1,
    )?;
    anyhow::ensure!(failed["status"] == "failed", "expected failure: {failed}");
    let recovered = app.execute(&instance, &workflow, "print('recovered', unreal.is_editor())", 0)?;
    let mut detail = Value::Null;
    wait_until(Duration::from_secs(30), || {
        detail = app.details(&workflow, &recovered, 0)?;
        Ok(detail["status"] == "succeeded")
    })?;
    anyhow::ensure!(
        detail["stdout"]
            .as_str()
            .is_some_and(|text| text.contains("recovered True")),
        "unexpected recovery output: {detail}"
    );

    // Re-attaching with a new name reuses the same instance without adding a duplicate.
    let reattached = app.call("attach", &["--pid", &pid.to_string(), "--name", "Renamed Unreal"], 0)?;
    anyhow::ensure!(
        reattached["instance_id"] == instance && reattached["registration"]["name"] == "Renamed Unreal",
        "unexpected reattach result: {reattached}"
    );
    let instances = app.connected("unreal")?;
    anyhow::ensure!(instances.len() == 1, "expected one unreal instance: {instances:?}");

    // Clean Editor exit disconnects the Bridge via register_python_shutdown_callback.
    let quit_script = app.directory.join("unreal_quit.py");
    fs::write(
        &quit_script,
        r#"import unreal

def do_quit(_dt):
    unreal.SystemLibrary.execute_console_command(None, "QUIT_EDITOR")
    return False

unreal.register_ticker_callback(do_quit, 0.1)
"#,
    )?;
    app.call(
        "exec",
        &[
            "--instance-id",
            &instance,
            "--workflow-id",
            &workflow,
            "--file",
            &quit_script.to_string_lossy(),
        ],
        0,
    )?;
    wait_until(Duration::from_secs(60), || match host.0.try_wait()? {
        Some(status) => {
            anyhow::ensure!(
                status.success(),
                "Unreal shutdown failed: {status}; inspect {}",
                log.display()
            );
            Ok(true)
        }
        None => Ok(false),
    })
    .context("waiting for clean Unreal Editor shutdown")?;

    wait_until(Duration::from_secs(15), || Ok(app.instance("unreal")?.is_none()))
        .context("waiting for Unreal Bridge to disconnect after exit")?;
    Ok(())
}
