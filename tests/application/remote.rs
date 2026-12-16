use crate::support::*;
use anyhow::Result;
use flint_contracts::protocol::DEFAULT_WORKFLOW_ID;
use serde_json::Value;
use std::time::Duration;

#[test]
fn local_shell_executes_and_timeout_exits_124_without_killing_task() -> Result<()> {
    let app = App::new();
    let shell = app.await_instance("shell", None)?;
    assert_eq!(shell["node_id"], "local");
    assert_eq!(shell["local"], true);
    let shell_id = shell["instance_id"].as_str().unwrap();
    let workflow = app.workflow("local-shell")?;

    // 1. Synchronous execution succeeds and captures output.
    let res = app.execute(shell_id, &workflow, "Write-Output 'SHELL_OK'", 0)?;
    assert_eq!(res["status"], "succeeded");
    assert_eq!(res["workflow_id"], workflow);
    assert!(res.get("timed_out").is_none());
    let details = app.details(&workflow, &res, 0)?;
    assert!(details["stdout"].as_str().unwrap().contains("SHELL_OK"), "{details}");

    // 1b. Omitting --workflow-id appends to the built-in default workflow and returns its ID.
    let default_res = app.call(
        "exec",
        &["--instance-id", shell_id, "--code", "Write-Output 'DEFAULT_WF'"],
        0,
    )?;
    assert_eq!(default_res["status"], "succeeded");
    assert_eq!(default_res["workflow_id"], DEFAULT_WORKFLOW_ID);
    let default_details = app.details(DEFAULT_WORKFLOW_ID, &default_res, 0)?;
    assert!(
        default_details["stdout"].as_str().unwrap().contains("DEFAULT_WF"),
        "{default_details}"
    );

    // 2. Non-zero exit code maps to FAILED without extra exit_code protocol field.
    let failed = app.execute(shell_id, &workflow, "cmd /d /c exit 7", 1)?;
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["error"]["code"], "execution_failed");

    // 3. --timeout 0 and --detach + --timeout are rejected by CLI argument validation.
    let zero = app.call(
        "exec",
        &[
            "--instance-id",
            shell_id,
            "--workflow-id",
            &workflow,
            "--code",
            "Write-Output 1",
            "--timeout",
            "0",
        ],
        2,
    )?;
    assert_eq!(zero["error"]["code"], "invalid_arguments");

    let conflict = app.call(
        "exec",
        &[
            "--instance-id",
            shell_id,
            "--workflow-id",
            &workflow,
            "--code",
            "Write-Output 1",
            "-d",
            "--timeout",
            "5s",
        ],
        2,
    )?;
    assert_eq!(conflict["error"]["code"], "invalid_arguments");

    // 4. --timeout returns exit code 124 + RUNNING + timed_out: true without killing the task.
    let marker = app.directory.join("timeout-done.txt");
    let code = format!(
        "Start-Sleep -Milliseconds 1200; Set-Content -Path '{}' -Value 'COMPLETED'; Write-Output 'FINISHED_AFTER_TIMEOUT'",
        marker.display()
    );
    let timed = app.call(
        "exec",
        &[
            "--instance-id",
            shell_id,
            "--workflow-id",
            &workflow,
            "--code",
            &code,
            "--timeout",
            "300ms",
        ],
        124,
    )?;
    assert_eq!(timed["status"], "running");
    assert_eq!(timed["timed_out"], true);
    assert!(timed["execution_id"].as_str().is_some());

    // The task continues running on the host and completes cleanly.
    wait_until(Duration::from_secs(10), || {
        Ok(app.details(&workflow, &timed, 0)?["status"] == "succeeded")
    })?;
    let final_details = app.details(&workflow, &timed, 0)?;
    assert!(
        final_details["stdout"]
            .as_str()
            .unwrap()
            .contains("FINISHED_AFTER_TIMEOUT"),
        "{final_details}"
    );
    assert!(marker.is_file());
    Ok(())
}

#[test]
fn peer_remote_assistance_cli_end_to_end_over_pinned_tls() -> Result<()> {
    let a = App::new();
    let b = App::new();

    // 1. A creates a one-time LAN invite (with pinned TLS SPKI fingerprint).
    let invite_resp = a.call("remote", &["invite", "--name", "Initiator-A"], 0)?;
    let peer_id = invite_resp["peer_id"].as_str().unwrap().to_string();
    let invite_uri = invite_resp["invite"].as_str().unwrap().to_string();
    assert!(invite_uri.starts_with("flint://assist?v=1&p="));

    // 2. B inspects via --stdin (does not consume the invite).
    let inspected = b.input("remote", &["inspect", "--stdin"], 0, Some(&invite_uri))?;
    assert_eq!(inspected["peer_id"], peer_id);
    assert_eq!(inspected["initiator_name"], "Initiator-A");

    // 3. B joins via --stdin --yes.
    let joined = b.input(
        "remote",
        &["join", "--stdin", "--name", "Helper-B", "--yes"],
        0,
        Some(&invite_uri),
    )?;
    assert_eq!(joined["state"], "connected");

    // 4. A sees B in `flint nodes` and `flint apps --node <peer_id>`.
    let nodes = a.call("nodes", &[], 0)?;
    assert!(
        nodes["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["node_id"] == peer_id && n["state"] == "connected"),
        "{nodes}"
    );
    let remote_apps = a.call("apps", &["--node", &peer_id], 0)?;
    let b_shell: &Value = remote_apps["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["host"] == "shell")
        .expect("remote shell must appear under B's node");
    let b_shell_id = b_shell["instance_id"].as_str().unwrap();

    // 5. A executes a command on B's shell and records output in A's workflow.
    let wf = a.workflow("remote-e2e")?;
    let exec = a.execute(b_shell_id, &wf, "Write-Output 'REMOTE_TLS_OK'", 0)?;
    assert_eq!(exec["status"], "succeeded");
    let details = a.details(&wf, &exec, 0)?;
    assert!(
        details["stdout"].as_str().unwrap().contains("REMOTE_TLS_OK"),
        "{details}"
    );

    // 6. B pauses -> A receives peer_paused; B resumes -> A can list apps again.
    let paused = b.call("remote", &["pause"], 0)?;
    assert_eq!(paused["state"], "paused");
    let blocked = a.call("apps", &["--node", &peer_id], 1)?;
    assert_eq!(blocked["error"]["code"], "peer_paused");

    let resumed = b.call("remote", &["resume"], 0)?;
    assert_eq!(resumed["state"], "connected");
    wait_until(Duration::from_secs(5), || {
        let peers = a.call("remote", &["list"], 0)?;
        Ok(peers["outbound"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["peer_id"] == peer_id && p["state"] == "connected"))
    })?;
    assert!(
        a.call("apps", &["--node", &peer_id], 0)?["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["host"] == "shell")
    );

    // 7. B checks its in-memory activity audit log.
    let activity = b.call("remote", &["activity", "--limit", "20"], 0)?;
    assert!(!activity["entries"].as_array().unwrap().is_empty());

    // 8. B leaves -> A's outbound peer ends cleanly.
    let left = b.call("remote", &["leave"], 0)?;
    assert_eq!(left["state"], "ended");
    wait_until(Duration::from_secs(5), || {
        let peers = a.call("remote", &["list"], 0)?;
        Ok(peers["outbound"].as_array().unwrap().is_empty())
    })?;
    Ok(())
}
