use crate::support::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    env, fs,
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn base_python() -> Result<PathBuf> {
    let output = Command::new(python())
        .args([
            "-I",
            "-c",
            "import sys; print(getattr(sys, '_base_executable', sys.executable))",
        ])
        .output()?;
    anyhow::ensure!(output.status.success(), "cannot resolve base Python interpreter");
    Ok(PathBuf::from(String::from_utf8(output.stdout)?.trim()))
}

fn call_wwise(app: &App, py: &Path, name: &str, args: &[&str], expected: i32, timeout: Duration) -> Result<Value> {
    let mut cmd = app.command(name);
    cmd.args(args).env("FLINT_PYTHON", py);
    let output = run(&mut cmd, timeout, None)?;
    anyhow::ensure!(
        output.status.code() == Some(expected),
        "{name} {args:?}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
        output.status,
        output.stdout,
        output.stderr
    );
    serde_json::from_str(&output.stdout).with_context(|| format!("invalid JSON: {}", output.stdout))
}

#[cfg(windows)]
#[test]
#[ignore = "real host: set FLINT_WWISE_CONSOLE_EXE to WwiseConsole.exe"]
fn attaches_wwise_console_on_custom_port_and_executes() -> Result<()> {
    let console_exe = super::host_executable("FLINT_WWISE_CONSOLE_EXE")?;
    let app = App::evidence("attach-wwise-console");
    let py = base_python()?;

    let wamp_port = free_port();
    let mut http_port = free_port();
    while http_port == wamp_port {
        http_port = free_port();
    }

    let stderr_path = app.directory.join("wwise-console.stderr");
    let mut cmd = Command::new(&console_exe);
    cmd.args([
        "waapi-server",
        "--wamp-port",
        &wamp_port.to_string(),
        "--http-port",
        &http_port.to_string(),
        "--quiet",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(fs::File::create(&stderr_path)?);
    hidden(&mut cmd);
    let mut target = OwnedProcess(cmd.spawn()?);
    let pid = target.0.id();

    wait_until(Duration::from_secs(30), || {
        anyhow::ensure!(
            target.0.try_wait()?.is_none(),
            "WwiseConsole exited early: {}",
            fs::read_to_string(&stderr_path).unwrap_or_default()
        );
        Ok(
            TcpStream::connect(("127.0.0.1", wamp_port)).is_ok()
                && TcpStream::connect(("127.0.0.1", http_port)).is_ok(),
        )
    })?;

    call_wwise(&app, &py, "start", &[], 0, Duration::from_secs(30))?;

    // Explicit one-time environment preparation installs pinned waapi-client==0.8.1 and is idempotent.
    let prep1 = call_wwise(&app, &py, "host", &["prepare", "wwise"], 0, Duration::from_secs(180))?;
    assert_eq!(prep1["host"], "wwise");
    let prep2 = call_wwise(&app, &py, "host", &["prepare", "wwise"], 0, Duration::from_secs(30))?;
    assert_eq!(prep2["already_prepared"], true);

    // Discovery automatically identifies WwiseConsole.exe as attachable host `wwise`.
    let apps = call_wwise(&app, &py, "apps", &[], 0, Duration::from_secs(30))?;
    let discovered = apps["apps"]
        .as_array()
        .and_then(|list| list.iter().find(|entry| entry["pid"].as_u64() == Some(u64::from(pid))))
        .with_context(|| format!("WwiseConsole PID {pid} not discovered in apps: {apps}"))?;
    assert_eq!(discovered["host"], "wwise");
    assert_eq!(discovered["host_display_name"], "Wwise");
    assert_eq!(discovered["candidate"]["attachable"], true);

    // Attach without `--host-kind`; Companion probes custom non-8080 WAMP port while skipping HTTP port.
    let attached = call_wwise(
        &app,
        &py,
        "attach",
        &["--pid", &pid.to_string(), "--name", "Wwise Console"],
        0,
        Duration::from_secs(60),
    )?;
    assert_eq!(attached["pid"].as_u64(), Some(u64::from(pid)));
    assert_eq!(attached["host"], "wwise");
    assert_eq!(attached["host_display_name"], "Wwise");
    let instance_id = attached["instance_id"].as_str().unwrap().to_owned();

    // Execute standard official `waapi.WaapiClient()` code (no URL needed) and verify WAMP call + subscribe.
    let workflow = app.workflow("WwiseConsole")?;
    let code = r#"
import os
from waapi import WaapiClient

counter = 41
with WaapiClient() as client:
    info = client.call("ak.wwise.core.getInfo")
    sub = client.subscribe("ak.wwise.core.log.itemAdded", lambda *a, **kw: None)
    assert sub is not None
    client.unsubscribe(sub)
    print(info["processId"], info["version"]["displayName"], os.getpid())
"#;
    let exec1 = app.execute(&instance_id, &workflow, code, 0)?;
    let detail1 = app.details(&workflow, &exec1, 0)?;
    assert_eq!(detail1["status"], "succeeded", "{detail1}");
    let out1 = detail1["stdout"].as_str().unwrap().trim();
    let parts: Vec<&str> = out1.split_whitespace().collect();
    assert_eq!(
        parts[0],
        pid.to_string(),
        "WaapiClient() connected to wrong Wwise PID: {out1}"
    );
    let companion_pid: u32 = parts.last().unwrap().parse()?;
    assert_ne!(companion_pid, pid, "Wwise Companion must run out-of-process");

    // Re-attach with a new name preserves Python REPL state in the same Companion process.
    let renamed = call_wwise(
        &app,
        &py,
        "attach",
        &["--pid", &pid.to_string(), "--name", "Wwise Renamed"],
        0,
        Duration::from_secs(30),
    )?;
    assert_eq!(renamed["instance_id"], instance_id);
    assert_eq!(renamed["registration"]["name"], "Wwise Renamed");

    let exec2 = app.execute(&instance_id, &workflow, "import os; print(counter + 1, os.getpid())", 0)?;
    let detail2 = app.details(&workflow, &exec2, 0)?;
    assert_eq!(detail2["status"], "succeeded", "{detail2}");
    assert_eq!(
        detail2["stdout"].as_str().unwrap().trim(),
        format!("42 {companion_pid}")
    );

    // Exiting WwiseConsole causes the Companion Bridge to disconnect automatically.
    let _ = target.0.kill();
    let _ = target.0.wait();
    wait_until(Duration::from_secs(15), || {
        let connected = app.connected("wwise")?;
        Ok(!connected.iter().any(|entry| entry["instance_id"] == instance_id))
    })?;

    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "real host: set FLINT_WWISE_PID to an already-running Wwise.exe PID (strictly read-only)"]
fn attaches_running_wwise_authoring_read_only() -> Result<()> {
    let pid: u32 = env::var("FLINT_WWISE_PID")
        .context("FLINT_WWISE_PID must be set to a running Wwise.exe PID")?
        .trim()
        .parse()
        .context("FLINT_WWISE_PID must be a valid integer PID")?;
    let app = App::evidence("attach-wwise-live-ro");
    let py = base_python()?;

    call_wwise(&app, &py, "start", &[], 0, Duration::from_secs(30))?;
    call_wwise(&app, &py, "host", &["prepare", "wwise"], 0, Duration::from_secs(180))?;

    let apps = call_wwise(&app, &py, "apps", &[], 0, Duration::from_secs(30))?;
    let discovered = apps["apps"]
        .as_array()
        .and_then(|list| list.iter().find(|entry| entry["pid"].as_u64() == Some(u64::from(pid))))
        .with_context(|| format!("Wwise PID {pid} not discovered in apps: {apps}"))?;
    assert_eq!(discovered["host"], "wwise");
    assert_eq!(discovered["host_display_name"], "Wwise");
    assert_eq!(discovered["candidate"]["attachable"], true);

    let attached = call_wwise(
        &app,
        &py,
        "attach",
        &["--pid", &pid.to_string()],
        0,
        Duration::from_secs(60),
    )?;
    assert_eq!(attached["pid"].as_u64(), Some(u64::from(pid)));
    let instance_id = attached["instance_id"].as_str().unwrap().to_owned();

    // Strictly read-only WAAPI inspection queries against the user's running Wwise Authoring instance.
    let workflow = app.workflow("WwiseReadOnly")?;
    let code = r#"
from waapi import WaapiClient

with WaapiClient() as client:
    info = client.call("ak.wwise.core.getInfo")
    project = client.call("ak.wwise.core.getProjectInfo")
    funcs = client.call("ak.wwise.waapi.getFunctions")
    print(info["processId"], info["version"]["displayName"], project.get("name"), len(funcs.get("functions", [])))
"#;
    let exec = app.execute(&instance_id, &workflow, code, 0)?;
    let detail = app.details(&workflow, &exec, 0)?;
    assert_eq!(detail["status"], "succeeded", "{detail}");
    let out = detail["stdout"].as_str().unwrap().trim();
    assert!(
        out.starts_with(&format!("{pid} ")),
        "unexpected read-only Wwise output: {out}"
    );

    // Stopping Flint cleanly tears down the Companion without touching Wwise.exe.
    call_wwise(&app, &py, "stop", &[], 0, Duration::from_secs(30))?;
    Ok(())
}
