use crate::support::*;
use anyhow::{Context, Result};
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

/// Build a valid pure-Python wheel (`mock_sdk-0.1.0-py3-none-any.whl`) locally for offline `host prepare`.
fn build_offline_wheel(py: &Path, wheel_dir: &Path) -> Result<()> {
    fs::create_dir_all(wheel_dir)?;
    let wheel_path = wheel_dir.join("mock_sdk-0.1.0-py3-none-any.whl");
    let script = r#"
import sys, zipfile
wheel_path = sys.argv[1]
init_py = '''
import json
import urllib.request

class MockClient:
    def __init__(self, port, pid, tag):
        self.port = port
        self.pid = pid
        self.tag = tag

    def ping(self):
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}/info", timeout=3) as resp:
            return json.loads(resp.read().decode("utf-8"))

_DEFAULT_CLIENT = None

def set_default(client):
    global _DEFAULT_CLIENT
    _DEFAULT_CLIENT = client

def client():
    if _DEFAULT_CLIENT is None:
        raise RuntimeError("no default mock client bound")
    return _DEFAULT_CLIENT

def probe(ports, expected_pid):
    for port in ports:
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/info", timeout=1.5) as resp:
                data = json.loads(resp.read().decode("utf-8"))
                if data.get("pid") == expected_pid and "tag" in data:
                    return MockClient(port, expected_pid, data["tag"])
        except Exception:
            continue
    raise RuntimeError(f"no mock service matching pid {expected_pid} on ports {ports}")
'''
metadata = "Metadata-Version: 2.1\nName: mock-sdk\nVersion: 0.1.0\n"
wheel_meta = "Wheel-Version: 1.0\nGenerator: flint-test\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
record = "mock_sdk/__init__.py,,\nmock_sdk-0.1.0.dist-info/METADATA,,\nmock_sdk-0.1.0.dist-info/WHEEL,,\nmock_sdk-0.1.0.dist-info/RECORD,,\n"
with zipfile.ZipFile(wheel_path, "w") as zf:
    zf.writestr("mock_sdk/__init__.py", init_py)
    zf.writestr("mock_sdk-0.1.0.dist-info/METADATA", metadata)
    zf.writestr("mock_sdk-0.1.0.dist-info/WHEEL", wheel_meta)
    zf.writestr("mock_sdk-0.1.0.dist-info/RECORD", record)
"#;
    let mut cmd = Command::new(py);
    cmd.args(["-I", "-c", script]).arg(&wheel_path);
    checked(&mut cmd, Duration::from_secs(10))?;
    Ok(())
}

/// Write an out-of-repo external Companion host plugin into `<state_dir>/plugins/hosts/mock_companion/`.
fn install_external_plugin(app: &App) -> Result<()> {
    let dir = app.directory.join("plugins").join("hosts").join("mock_companion");
    fs::create_dir_all(dir.join("python"))?;
    fs::write(
        dir.join("host.toml"),
        r#"
id = "mock_companion"
display_name = "Mock Companion"

[attach]
mode = "companion"
env = "python"
python_dir = "python"
packages = ["mock-sdk==0.1.0"]
probes = ["listening_ports"]
"#,
    )?;
    fs::write(
        dir.join("python").join("__init__.py"),
        r#"
from flint_bridge import BridgeManager
import mock_sdk


def create_manager(target):
    ports = target.context.get("listening_ports", [])
    mock_sdk.set_default(mock_sdk.probe(ports, target.pid))
    return BridgeManager.standard("mock_companion")
"#,
    )?;
    Ok(())
}

/// Launch a disposable target process serving `{"pid": own_pid, "tag": tag}` on an ephemeral loopback port,
/// plus a decoy non-HTTP listening port so port probing must identify the right listener.
fn start_mock_target(app: &App, py: &Path, tag: &str) -> Result<OwnedProcess> {
    let ready = app.directory.join(format!("target-{tag}.ready"));
    let script = r#"
import http.server, json, os, socket, sys, threading
tag, ready_path = sys.argv[1], sys.argv[2]
decoy = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
decoy.bind(("127.0.0.1", 0))
decoy.listen(1)

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"pid": os.getpid(), "tag": tag}).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass

srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
threading.Thread(target=srv.serve_forever, daemon=True).start()
with open(ready_path, "w", encoding="utf-8") as f:
    f.write(str(srv.server_address[1]))
try:
    threading.Event().wait(120)
finally:
    decoy.close()
    srv.shutdown()
"#;
    let mut cmd = Command::new(py);
    cmd.args(["-I", "-c", script, tag])
        .arg(&ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hidden(&mut cmd);
    let mut proc = OwnedProcess(cmd.spawn()?);
    wait_until(Duration::from_secs(10), || {
        anyhow::ensure!(proc.0.try_wait()?.is_none(), "mock target {tag} exited early");
        Ok(ready.is_file())
    })?;
    Ok(proc)
}

#[test]
fn external_companion_plugin_prepare_attach_execute_reconfigure_and_cleanup() -> Result<()> {
    let app = App::new();
    let py = base_python()?;
    let wheel_dir = app.directory.join("wheels");
    build_offline_wheel(&py, &wheel_dir)?;
    install_external_plugin(&app)?;

    let mut target_a = start_mock_target(&app, &py, "A")?;
    let mut target_b = start_mock_target(&app, &py, "B")?;
    let pid_a = target_a.0.id();
    let pid_b = target_b.0.id();

    let call_with_env = |name: &str, args: &[&str], expected: i32| -> Result<Value> {
        let mut cmd = app.command(name);
        cmd.args(args)
            .env("FLINT_PYTHON", &py)
            .env("FLINT_WHEEL_DIR", &wheel_dir);
        let output = run(&mut cmd, Duration::from_secs(60), None)?;
        anyhow::ensure!(
            output.status.code() == Some(expected),
            "{name} {args:?}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
            output.status,
            output.stdout,
            output.stderr
        );
        serde_json::from_str(&output.stdout).with_context(|| format!("invalid JSON: {}", output.stdout))
    };

    // Start backend with FLINT_PYTHON inherited so Companion launches use the exact test interpreter.
    call_with_env("start", &[], 0)?;

    // 1. Attaching before `host prepare` must refuse without downloading anything.
    let unprepared = call_with_env(
        "attach",
        &["--pid", &pid_a.to_string(), "--host-kind", "mock_companion"],
        1,
    )?;
    assert_eq!(unprepared["error"]["code"], "attach_failed");
    assert!(
        unprepared["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("not prepared"),
        "expected not-prepared message: {unprepared}"
    );

    // 2. Explicit `host prepare` installs the offline wheel atomically and is idempotent.
    let prep1 = call_with_env("host", &["prepare", "mock_companion"], 0)?;
    assert_eq!(prep1["host"], "mock_companion");
    assert_eq!(prep1["env"], "python");
    assert!(prep1["executable"].as_str().is_some());
    assert!(prep1["version"].as_str().is_some());
    assert_eq!(prep1["already_prepared"], false);
    assert!(prep1["env_dir"].as_str().is_some());

    let prep2 = call_with_env("host", &["prepare", "mock_companion"], 0)?;
    assert_eq!(prep2["already_prepared"], true);

    // 3. Attach both targets concurrently/independently; each binds to its own target PID & port.
    let app_a = call_with_env(
        "attach",
        &[
            "--pid",
            &pid_a.to_string(),
            "--host-kind",
            "mock_companion",
            "--name",
            "Alpha",
        ],
        0,
    )?;
    let app_b = call_with_env(
        "attach",
        &[
            "--pid",
            &pid_b.to_string(),
            "--host-kind",
            "mock_companion",
            "--name",
            "Beta",
        ],
        0,
    )?;
    assert_eq!(app_a["pid"].as_u64(), Some(u64::from(pid_a)));
    assert_eq!(app_b["pid"].as_u64(), Some(u64::from(pid_b)));
    assert_eq!(app_a["host"], "mock_companion");
    assert_eq!(app_a["host_display_name"], "Mock Companion");
    let id_a = app_a["instance_id"].as_str().unwrap().to_owned();
    let id_b = app_b["instance_id"].as_str().unwrap().to_owned();
    assert_ne!(id_a, id_b);

    // 4. Execute Python on both instances: verify target binding, isolation, and REPL persistence.
    let wf = app.workflow("Companion")?;
    let run_a1 = app.execute(
        &id_a,
        &wf,
        "import os, mock_sdk; state = 41; info = mock_sdk.client().ping(); print(info['tag'], info['pid'], os.getpid())",
        0,
    )?;
    let detail_a1 = app.details(&wf, &run_a1, 0)?;
    assert_eq!(detail_a1["status"], "succeeded", "{detail_a1}");
    let out_a1 = detail_a1["stdout"].as_str().unwrap().trim();
    let parts_a: Vec<&str> = out_a1.split_whitespace().collect();
    assert_eq!(parts_a[0], "A");
    assert_eq!(parts_a[1], pid_a.to_string());
    let companion_pid_a: u32 = parts_a[2].parse()?;
    assert_ne!(companion_pid_a, pid_a, "companion must run out-of-process");

    let run_b = app.execute(
        &id_b,
        &wf,
        "import os, mock_sdk; info = mock_sdk.client().ping(); print(info['tag'], info['pid'], os.getpid(), 'state' in globals())",
        0,
    )?;
    let detail_b = app.details(&wf, &run_b, 0)?;
    assert_eq!(detail_b["status"], "succeeded", "{detail_b}");
    let out_b = detail_b["stdout"].as_str().unwrap().trim();
    let parts_b: Vec<&str> = out_b.split_whitespace().collect();
    assert_eq!(parts_b[0], "B");
    assert_eq!(parts_b[1], pid_b.to_string());
    assert_eq!(parts_b[3], "False", "instances must have isolated namespaces");

    // 5. Re-attaching with a new name updates registration in place while preserving REPL variables.
    let renamed = call_with_env(
        "attach",
        &[
            "--pid",
            &pid_a.to_string(),
            "--host-kind",
            "mock_companion",
            "--name",
            "AlphaRenamed",
        ],
        0,
    )?;
    assert_eq!(renamed["instance_id"], id_a);
    assert_eq!(renamed["registration"]["name"], "AlphaRenamed");

    let run_a2 = app.execute(&id_a, &wf, "import os; print(state + 1, os.getpid())", 0)?;
    let detail_a2 = app.details(&wf, &run_a2, 0)?;
    assert_eq!(detail_a2["status"], "succeeded", "{detail_a2}");
    assert_eq!(
        detail_a2["stdout"].as_str().unwrap().trim(),
        format!("42 {companion_pid_a}"),
        "reconfigure must preserve Python state in the same companion process"
    );

    // 5b. Re-attaching while host code is executing succeeds without modifying settings or killing the Companion.
    let release = app.directory.join("release-busy-companion");
    let busy_code = format!(
        "import time\nfrom pathlib import Path\nprint('companion-busy', flush=True)\nwhile not Path({}).exists():\n    time.sleep(0.05)",
        serde_json::json!(release.to_string_lossy().as_ref())
    );
    let busy_exec = app.call(
        "exec",
        &[
            "--instance-id",
            &id_a,
            "--workflow-id",
            &wf,
            "--detach",
            "--code",
            &busy_code,
        ],
        0,
    )?;
    wait_until(Duration::from_secs(15), || {
        Ok(app.details(&wf, &busy_exec, 0)?["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("companion-busy")))
    })?;
    // During Busy, execution_ready remains true and session_state is "busy".
    let busy_apps = app.call("apps", &["--host", "mock_companion"], 0)?;
    let busy_a = busy_apps["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["instance_id"] == id_a)
        .expect("busy instance listed");
    assert_eq!(busy_a["registration"]["execution_ready"], true, "{busy_a}");
    assert_eq!(busy_a["registration"]["session_state"], "busy", "{busy_a}");

    let busy_attach = call_with_env(
        "attach",
        &[
            "--pid",
            &pid_a.to_string(),
            "--host-kind",
            "mock_companion",
            "--name",
            "ShouldNotApplyWhileBusy",
        ],
        0,
    )?;
    assert_eq!(busy_attach["instance_id"], id_a);
    assert_eq!(
        busy_attach["registration"]["name"], "AlphaRenamed",
        "attach while Busy must succeed without altering settings: {busy_attach}"
    );
    assert_eq!(busy_attach["registration"]["execution_ready"], true);
    fs::write(&release, b"go")?;
    wait_until(Duration::from_secs(15), || {
        Ok(app.details(&wf, &busy_exec, 0)?["status"] == "succeeded")
    })?;
    // After busy execution finishes, the same Companion process still applies new settings.
    let after_busy = call_with_env(
        "attach",
        &[
            "--pid",
            &pid_a.to_string(),
            "--host-kind",
            "mock_companion",
            "--name",
            "AlphaAfterBusy",
        ],
        0,
    )?;
    assert_eq!(after_busy["instance_id"], id_a);
    assert_eq!(after_busy["registration"]["name"], "AlphaAfterBusy");
    let run_a3 = app.execute(&id_a, &wf, "import os; print(state, os.getpid())", 0)?;
    let detail_a3 = app.details(&wf, &run_a3, 0)?;
    assert_eq!(detail_a3["status"], "succeeded", "{detail_a3}");
    assert_eq!(
        detail_a3["stdout"].as_str().unwrap().trim(),
        format!("41 {companion_pid_a}")
    );

    // 6. Killing target A causes its companion to exit and disconnect automatically while target B stays online.
    let _ = target_a.0.kill();
    let _ = target_a.0.wait();
    wait_until(Duration::from_secs(10), || {
        let connected = app.connected("mock_companion")?;
        Ok(connected.len() == 1 && connected[0]["instance_id"] == id_b)
    })?;

    // 7. Stopping the backend tears down target B's companion while leaving target B itself alive.
    app.call("stop", &[], 0)?;
    assert!(
        target_b.0.try_wait()?.is_none(),
        "stopping backend must leave the target host process running"
    );
    Ok(())
}

/// Install a Python-hosted Companion plugin that executes a non-Python target language via a custom executor,
/// bundles a non-`.py` bootstrap asset, declares no probes/packages, and reports structured `ExecutionError`s.
fn install_foreign_runtime_companion_plugin(app: &App) -> Result<()> {
    let dir = app.directory.join("plugins").join("hosts").join("mock_foreign");
    fs::create_dir_all(dir.join("python"))?;
    fs::write(
        dir.join("host.toml"),
        r#"
id = "mock_foreign"
display_name = "Mock Foreign"

[attach]
mode = "companion"
env = "python"
python_dir = "python"
"#,
    )?;
    fs::write(
        dir.join("python").join("bootstrap.lua"),
        "-- mock lua bootstrap asset\nreturn 'LUA_ASSET_OK'\n",
    )?;
    fs::write(
        dir.join("python").join("__init__.py"),
        r#"
from pathlib import Path
from flint_bridge import BridgeManager, ExecutionError


class ForeignExecutor:
    def __init__(self, target, asset_text):
        self._target = target
        self._asset = asset_text.strip()

    def prepare(self, request):
        code = request["code"].strip()
        if code == "syntax_error":
            raise ExecutionError(
                "unexpected symbol near '}'",
                traceback='[string "probe.lua"]:1: syntax error',
                code="lua_syntax",
            )
        return code

    def run(self, code, out, err):
        if code == "runtime_error":
            raise ExecutionError(
                "attempt to index a nil value",
                traceback="stack traceback:\n\tprobe.lua:4: in main chunk",
                code="lua_runtime",
            )
        out.write(f"pid={self._target.pid}\n")
        out.write(f"exe={bool(self._target.executable)}\n")
        out.write(f"context_keys={sorted(self._target.context.keys())}\n")
        out.write(f"asset={self._asset.splitlines()[-1]}\n")
        out.write(f"code={code}\n")


def create_manager(target):
    asset = Path(__file__).with_name("bootstrap.lua").read_text(encoding="utf-8")
    return BridgeManager.standard(
        "mock_foreign",
        create_executor=lambda: ForeignExecutor(target, asset),
        runtime_version="MockLua 5.4",
    )
"#,
    )?;
    Ok(())
}

#[test]
fn companion_custom_executor_reports_runtime_assets_and_structured_error() -> Result<()> {
    let app = App::new();
    let py = base_python()?;
    install_foreign_runtime_companion_plugin(&app)?;

    let mut target = start_mock_target(&app, &py, "Foreign")?;
    let pid = target.0.id();

    let call_with_env = |name: &str, args: &[&str], expected: i32| -> Result<Value> {
        let mut cmd = app.command(name);
        cmd.args(args).env("FLINT_PYTHON", &py);
        let output = run(&mut cmd, Duration::from_secs(60), None)?;
        anyhow::ensure!(
            output.status.code() == Some(expected),
            "{name} {args:?}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
            output.status,
            output.stdout,
            output.stderr
        );
        serde_json::from_str(&output.stdout).with_context(|| format!("invalid JSON: {}", output.stdout))
    };

    call_with_env("start", &[], 0)?;

    // No packages declared: attach succeeds without `host prepare` and reports the target's custom runtime_version.
    let attached = call_with_env(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "mock_foreign",
            "--name",
            "LuaTarget",
        ],
        0,
    )?;
    assert_eq!(attached["host"], "mock_foreign");
    assert_eq!(attached["registration"]["runtime_version"], "MockLua 5.4");
    let instance_id = attached["instance_id"].as_str().unwrap().to_owned();

    // Execute non-Python syntax: custom executor receives raw code, bundled `.lua` asset, executable, and empty context.
    let wf = app.workflow("ForeignRuntime")?;
    let run_ok = app.execute(&instance_id, &wf, "local x = { 1, 2 }; return x", 0)?;
    let detail_ok = app.details(&wf, &run_ok, 0)?;
    assert_eq!(detail_ok["status"], "succeeded", "{detail_ok}");
    let stdout = detail_ok["stdout"].as_str().unwrap();
    assert!(stdout.contains(&format!("pid={pid}")), "missing pid: {stdout}");
    assert!(stdout.contains("exe=True"), "missing target executable: {stdout}");
    assert!(stdout.contains("context_keys=[]"), "unexpected probes run: {stdout}");
    assert!(
        stdout.contains("asset=return 'LUA_ASSET_OK'"),
        "missing bundled asset: {stdout}"
    );
    assert!(
        stdout.contains("code=local x = { 1, 2 }; return x"),
        "missing raw code: {stdout}"
    );

    // Structured ExecutionError in both prepare and run preserves host code, message, and target traceback.
    let run_syntax = app.execute(&instance_id, &wf, "syntax_error", 1)?;
    let detail_syntax = app.details(&wf, &run_syntax, 1)?;
    assert_eq!(detail_syntax["status"], "failed", "{detail_syntax}");
    assert_eq!(detail_syntax["error"]["code"], "lua_syntax", "{detail_syntax}");
    assert_eq!(
        detail_syntax["error"]["message"], "unexpected symbol near '}'",
        "{detail_syntax}"
    );
    assert_eq!(
        detail_syntax["traceback"].as_str().unwrap_or_default(),
        r#"[string "probe.lua"]:1: syntax error"#
    );

    let run_err = app.execute(&instance_id, &wf, "runtime_error", 1)?;
    let detail_err = app.details(&wf, &run_err, 1)?;
    assert_eq!(detail_err["status"], "failed", "{detail_err}");
    assert_eq!(detail_err["error"]["code"], "lua_runtime", "{detail_err}");
    assert_eq!(
        detail_err["error"]["message"], "attempt to index a nil value",
        "{detail_err}"
    );
    let trace = detail_err["traceback"].as_str().unwrap_or_default();
    assert_eq!(trace, "stack traceback:\n\tprobe.lua:4: in main chunk");
    assert!(!trace.contains("Traceback (most recent call last)"));

    app.call("stop", &[], 0)?;
    assert!(target.0.try_wait()?.is_none());
    Ok(())
}

/// Install a Companion plugin with a file-controlled ExecutionSession for testing idle Lost,
/// execution-time Lost, restart_session recovery, detach, and attach --force.
fn install_session_lifecycle_plugin(app: &App, control_dir: &Path) -> Result<()> {
    let dir = app.directory.join("plugins").join("hosts").join("mock_session");
    fs::create_dir_all(dir.join("python"))?;
    fs::write(
        dir.join("host.toml"),
        r#"
id = "mock_session"
display_name = "Mock Session"

[attach]
mode = "companion"
env = "python"
python_dir = "python"
"#,
    )?;
    let control_dir_json = serde_json::json!(control_dir.to_string_lossy().as_ref());
    fs::write(
        dir.join("python").join("__init__.py"),
        format!(
            r#"
import os
from pathlib import Path
import threading
import time
from flint_bridge import BridgeManager, ExecutionError, ExecutionSession
from flint_bridge.execution.scheduling import WorkerThread

CONTROL_DIR = Path({control_dir_json})
_COUNTER = 0


class ControllableSession(ExecutionSession):
    def __init__(self, generation):
        super().__init__(scheduler=WorkerThread(), runtime_version=f"MockSession v{{generation}}")
        self.generation = generation
        self._closed = threading.Event()
        self._lost = threading.Event()
        self._monitor = threading.Thread(target=self._watch, daemon=True)
        self._monitor.start()

    def _watch(self):
        idle_flag = CONTROL_DIR / f"lose-gen-{{self.generation}}"
        while not self._closed.wait(0.03):
            if idle_flag.is_file():
                try:
                    reason = idle_flag.read_text(encoding="utf-8").strip() or "simulated_loss"
                    idle_flag.unlink()
                except OSError:
                    reason = "simulated_loss"
                self._lost.set()
                self._mark_lost("mock_session_lost", reason)
                return

    def submit(self, request, out, err):
        code = request["code"].strip()
        if code == "info":
            out.write(f"gen={{self.generation}} pid={{os.getpid()}}\n")
            return
        if code == "hang":
            out.write(f"hung-gen-{{self.generation}}\n")
            while not self._closed.wait(0.05):
                if self._lost.is_set():
                    raise ExecutionError("lost during hang", code="host_session_lost")
            return
        if code == "lose_mid_exec":
            out.write("before-loss\n")
            self._lost.set()
            self._mark_lost("mock_session_lost", "died mid execution")
            raise ExecutionError("died mid execution", code="host_session_lost")
        out.write(f"ok:{{code}}\n")

    def close(self):
        self._closed.set()
        super().close()


def create_manager(target):
    def create_session():
        global _COUNTER
        _COUNTER += 1
        return ControllableSession(_COUNTER)

    return BridgeManager("mock_session", create_session=create_session, dispatch_initialization=lambda cb: cb())
"#
        ),
    )?;
    Ok(())
}

#[test]
fn companion_session_lost_recovery_detach_and_force_attach() -> Result<()> {
    let app = App::new();
    let py = base_python()?;
    let control_dir = app.directory.join("session-ctrl");
    fs::create_dir_all(&control_dir)?;
    install_session_lifecycle_plugin(&app, &control_dir)?;

    let mut target = start_mock_target(&app, &py, "SessionLife")?;
    let pid = target.0.id();

    let call_with_env = |name: &str, args: &[&str], expected: i32| -> Result<Value> {
        let mut cmd = app.command(name);
        cmd.args(args).env("FLINT_PYTHON", &py);
        let output = run(&mut cmd, Duration::from_secs(60), None)?;
        anyhow::ensure!(
            output.status.code() == Some(expected),
            "{name} {args:?}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
            output.status,
            output.stdout,
            output.stderr
        );
        serde_json::from_str(&output.stdout).with_context(|| format!("invalid JSON: {}", output.stdout))
    };

    call_with_env("start", &[], 0)?;
    let attached = call_with_env(
        "attach",
        &[
            "--pid",
            &pid.to_string(),
            "--host-kind",
            "mock_session",
            "--name",
            "Sess",
        ],
        0,
    )?;
    let instance_id = attached["instance_id"].as_str().unwrap().to_owned();
    assert_eq!(attached["registration"]["execution_ready"], true);
    assert_eq!(attached["registration"]["session_state"], "ready");
    assert_eq!(attached["registration"]["runtime_version"], "MockSession v1");

    let wf = app.workflow("SessionLifecycle")?;
    let r1 = app.execute(&instance_id, &wf, "info", 0)?;
    let d1 = app.details(&wf, &r1, 0)?;
    let gen1_out = d1["stdout"].as_str().unwrap().trim().to_owned();
    assert!(gen1_out.starts_with("gen=1 pid="), "{gen1_out}");

    // 1. Idle Lost: apps reports execution_ready=false + reason, exec rejects early, attach recovers via restart_session.
    fs::write(control_dir.join("lose-gen-1"), b"idle heartbeat lost")?;
    wait_until(Duration::from_secs(10), || {
        let apps = app.call("apps", &["--host", "mock_session"], 0)?;
        let Some(entry) = apps["apps"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["instance_id"] == instance_id))
        else {
            return Ok(false);
        };
        Ok(entry["registration"]["session_state"] == "lost"
            && entry["registration"]["execution_ready"] == false
            && entry["registration"]["session_reason"]["code"] == "mock_session_lost")
    })?;

    let rejected = app.call(
        "exec",
        &["--instance-id", &instance_id, "--workflow-id", &wf, "--code", "info"],
        1,
    )?;
    assert_eq!(rejected["error"]["code"], "host_session_lost", "{rejected}");
    assert!(
        rejected["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("idle heartbeat lost"),
        "{rejected}"
    );

    let recovered = call_with_env("attach", &["--pid", &pid.to_string(), "--host-kind", "mock_session"], 0)?;
    assert_eq!(recovered["registration"]["execution_ready"], true);
    assert_eq!(recovered["registration"]["session_state"], "ready");
    assert_eq!(recovered["registration"]["runtime_version"], "MockSession v2");

    let r2 = app.execute(&instance_id, &wf, "info", 0)?;
    let d2 = app.details(&wf, &r2, 0)?;
    let gen2_out = d2["stdout"].as_str().unwrap().trim().to_owned();
    assert!(gen2_out.starts_with("gen=2 pid="), "{gen2_out}");
    assert_eq!(
        gen1_out.split("pid=").nth(1),
        gen2_out.split("pid=").nth(1),
        "restart_session should reuse the live Companion process"
    );

    // 2. Execution-time Lost: fails immediately with host_session_lost, frees busy, does not replay, attach recovers.
    let mid_loss = app.execute(&instance_id, &wf, "lose_mid_exec", 1)?;
    let mid_det = app.details(&wf, &mid_loss, 1)?;
    assert_eq!(mid_det["status"], "failed");
    assert_eq!(mid_det["error"]["code"], "host_session_lost", "{mid_det}");
    wait_until(Duration::from_secs(10), || {
        let apps = app.call("apps", &["--host", "mock_session"], 0)?;
        let Some(entry) = apps["apps"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["instance_id"] == instance_id))
        else {
            return Ok(false);
        };
        Ok(entry["registration"]["session_state"] == "lost" && entry["registration"]["execution_ready"] == false)
    })?;
    let recovered2 = call_with_env("attach", &["--pid", &pid.to_string(), "--host-kind", "mock_session"], 0)?;
    assert_eq!(recovered2["registration"]["runtime_version"], "MockSession v3");

    // 3. Stuck execution + `flint attach --force` reclaims Companion and spawns a clean one without killing target.
    let hung = app.call(
        "exec",
        &[
            "--instance-id",
            &instance_id,
            "--workflow-id",
            &wf,
            "--detach",
            "--code",
            "hang",
        ],
        0,
    )?;
    wait_until(Duration::from_secs(10), || {
        Ok(app.details(&wf, &hung, 0)?["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("hung-gen-3")))
    })?;
    let forced = call_with_env(
        "attach",
        &["--pid", &pid.to_string(), "--host-kind", "mock_session", "--force"],
        0,
    )?;
    assert_eq!(forced["registration"]["execution_ready"], true);
    assert_eq!(forced["registration"]["session_state"], "ready");
    assert!(target.0.try_wait()?.is_none(), "attach --force must not kill target");
    wait_until(Duration::from_secs(10), || {
        Ok(app.details(&wf, &hung, 1)?["status"] == "failed")
    })?;
    let after_force = app.execute(&instance_id, &wf, "info", 0)?;
    assert_eq!(after_force["status"], "succeeded");

    // 4. `flint detach` while stuck reclaims Companion without killing target, and second detach is idempotent.
    let hung2 = app.call(
        "exec",
        &[
            "--instance-id",
            &instance_id,
            "--workflow-id",
            &wf,
            "--detach",
            "--code",
            "hang",
        ],
        0,
    )?;
    wait_until(Duration::from_secs(10), || {
        Ok(app.details(&wf, &hung2, 0)?["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("hung-gen-")))
    })?;
    let detached1 = app.call("detach", &["--instance-id", &instance_id], 0)?;
    assert_eq!(detached1["instance_id"], instance_id);
    assert_eq!(detached1["detached"], true);
    assert!(target.0.try_wait()?.is_none(), "detach must not kill target");
    assert!(app.connected("mock_session")?.is_empty());
    let detached2 = app.call("detach", &["--instance-id", &instance_id], 0)?;
    assert_eq!(detached2["detached"], false);

    app.call("stop", &[], 0)?;
    Ok(())
}
