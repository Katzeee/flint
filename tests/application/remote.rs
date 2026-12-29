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

    // 8. B leaves -> A's outbound peer ends cleanly and appears in recent_ended with end_reason.
    let left = b.call("remote", &["leave"], 0)?;
    assert_eq!(left["state"], "ended");
    assert_eq!(left["end_reason"], "revoked_by_helper");
    wait_until(Duration::from_secs(5), || {
        let peers = a.call("remote", &["list"], 0)?;
        Ok(peers["outbound"].as_array().unwrap().is_empty())
    })?;
    let a_peers = a.call("remote", &["list"], 0)?;
    assert!(
        a_peers["recent_ended"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["peer_id"] == peer_id && p["end_reason"] == "revoked_by_helper"),
        "{a_peers}"
    );
    Ok(())
}

#[test]
fn backend_holds_invites_pending_approvals_reachability_and_diagnostics() -> Result<()> {
    use flint_contracts::remote::{InvitePayload, encode_invite_unfiltered, generate_secret_256, sha256_base64url};

    let a = App::new();
    let b = App::new();

    // 1. Multiple CLI invites coexist in backend state with their full URIs and reachability metadata.
    let inv1 = a.call("remote", &["invite", "--name", "Desk-1"], 0)?;
    let inv2 = a.call("remote", &["invite", "--name", "Desk-2"], 0)?;
    let id1 = inv1["peer_id"].as_str().unwrap();
    let id2 = inv2["peer_id"].as_str().unwrap();
    let uri1 = inv1["invite"].as_str().unwrap();
    let uri2 = inv2["invite"].as_str().unwrap();

    let a_list = a.call("remote", &["list"], 0)?;
    let outbound = a_list["outbound"].as_array().unwrap();
    assert_eq!(outbound.len(), 2, "{a_list}");
    assert!(outbound.iter().any(|p| p["peer_id"] == id1 && p["invite"] == uri1));
    assert!(outbound.iter().any(|p| p["peer_id"] == id2 && p["invite"] == uri2));
    assert!(a_list["reachability"]["port"].as_u64().unwrap_or(0) > 0, "{a_list}");
    assert!(
        !a_list["reachability"]["addresses"].as_array().unwrap().is_empty(),
        "{a_list}"
    );

    // 2. Inspect on B stages pending_inbound on backend with per-address attempt diagnostics.
    let inspected = b.input("remote", &["inspect", "--stdin"], 0, Some(uri1))?;
    assert_eq!(inspected["peer_id"], id1);
    assert!(
        inspected["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attempt| attempt["ok"] == true),
        "{inspected}"
    );
    let b_staged = b.call("remote", &["list"], 0)?;
    assert_eq!(b_staged["pending_inbound"]["peer_id"], id1, "{b_staged}");

    // 3. Cancel pending clears it cleanly; re-inspect and approve via `flint remote join --yes` (no invite arg).
    let cancelled = b.call("remote", &["cancel-pending"], 0)?;
    assert_eq!(cancelled["cancelled"], true);
    assert!(b.call("remote", &["list"], 0)?["pending_inbound"].is_null());

    let _ = b.input("remote", &["inspect", "--stdin"], 0, Some(uri1))?;
    let joined = b.call("remote", &["join", "--name", "Helper-B", "--yes"], 0)?;
    assert_eq!(joined["state"], "connected");
    assert_eq!(joined["peer_id"], id1);

    // After pairing, inv1's invite URI is cleared while inv2's remains queryable.
    let a_after = a.call("remote", &["list"], 0)?;
    let p1 = a_after["outbound"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["peer_id"] == id1)
        .unwrap();
    let p2 = a_after["outbound"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["peer_id"] == id2)
        .unwrap();
    assert!(p1.get("invite").is_none(), "{p1}");
    assert_eq!(p2["invite"], uri2);

    // 4. Failed inspect with wrong fingerprint + disallowed public IP records structured diagnostics on both sides.
    let a_status = a.call("status", &[], 0)?;
    let a_port = a_status["bridge_port"].as_u64().unwrap();
    let bad_uri = encode_invite_unfiltered(&InvitePayload {
        v: 1,
        addrs: vec!["8.8.8.8:6321".into(), format!("127.0.0.1:{a_port}")],
        fp: sha256_base64url(b"mismatched-key"),
        secret: generate_secret_256()?,
        hint: Some("BadFP".into()),
    })?;
    let failed = b.input("remote", &["inspect", "--stdin"], 1, Some(&bad_uri))?;
    assert_eq!(failed["error"]["code"], "tls_identity_mismatch", "{failed}");

    let b_after = b.call("remote", &["list"], 0)?;
    let diag = b_after["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["operation"] == "dial" && d["ok"] == false)
        .expect("failed dial diagnostic recorded");
    assert_eq!(diag["error_code"], "tls_identity_mismatch");
    assert_eq!(diag["attempts"].as_array().unwrap().len(), 2, "{diag}");
    assert_eq!(diag["attempts"][0]["error_code"], "address_policy_blocked");
    assert_eq!(diag["attempts"][1]["error_code"], "tls_identity_mismatch");

    // Initiator A also sees the inbound handshake failure in its diagnostics.
    wait_until(Duration::from_secs(5), || {
        let peers = a.call("remote", &["list"], 0)?;
        Ok(peers["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["operation"] == "inbound_handshake" && d["ok"] == false))
    })?;

    let _ = b.call("remote", &["leave"], 0)?;
    Ok(())
}
