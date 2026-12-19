use super::*;
use std::time::Instant;

#[cfg(windows)]
#[test]
fn powershell_preserves_param_unicode_and_native_exit_codes() -> Result<()> {
    let runtime = resolve_shell()?;
    let dir = tempfile::tempdir()?;

    // 1. `param(...)` at line 1 + Unicode output
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = run_shell_script(
        &runtime,
        dir.path(),
        "param([string]$Greeting = '你好 Flint')\nWrite-Output $Greeting\n",
        tx,
        |_| {},
    )?;
    assert_eq!(outcome.exit_code, 0);
    assert!(!outcome.terminated);
    let mut stdout = String::new();
    while let Ok(item) = rx.try_recv() {
        if let ShellOutput::Stdout(s) = item {
            stdout.push_str(&s);
        }
    }
    assert!(stdout.contains("你好 Flint"), "unexpected stdout: {stdout:?}");

    // 2. Native non-zero exit code propagation
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = run_shell_script(&runtime, dir.path(), "cmd /d /c exit 7", tx, |_| {})?;
    assert_eq!(outcome.exit_code, 7);

    // 3. Script temp file is cleaned up after execution
    assert_eq!(fs::read_dir(dir.path())?.count(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn job_object_termination_kills_running_shell_and_grandchild_pipe_does_not_hang() -> Result<()> {
    let runtime = resolve_shell()?;
    let dir = tempfile::tempdir()?;

    // 1. Terminating via Job Object aborts a sleeping shell promptly
    let (tx, _rx) = mpsc::unbounded_channel();
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();
    let runtime_clone = runtime.clone();
    let dir_path = dir.path().to_path_buf();
    let runner = std::thread::spawn(move || {
        run_shell_script(&runtime_clone, &dir_path, "Start-Sleep -Seconds 30", tx, move |h| {
            let _ = handle_tx.send(h);
        })
    });
    let handle = handle_rx.recv_timeout(Duration::from_secs(5))?;
    let start = Instant::now();
    handle.terminate()?;
    let outcome = runner.join().unwrap()?;
    assert!(outcome.terminated);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "termination took {:?}",
        start.elapsed()
    );

    // 2. Grandchild holding inherited stdout pipe exits bounded by PIPE_DRAIN_AFTER_EXIT
    let (tx, mut rx) = mpsc::unbounded_channel();
    let start = Instant::now();
    let outcome = run_shell_script(
        &runtime,
        dir.path(),
        "Write-Output 'PARENT_DONE'; Start-Process -NoNewWindow -FilePath cmd.exe -ArgumentList '/d /c ping -n 10 127.0.0.1 >nul'",
        tx,
        |_| {},
    )?;
    assert_eq!(outcome.exit_code, 0);
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "grandchild pipe drain hung: {:?}",
        start.elapsed()
    );
    let mut stdout = String::new();
    while let Ok(item) = rx.try_recv() {
        if let ShellOutput::Stdout(s) = item {
            stdout.push_str(&s);
        }
    }
    assert!(stdout.contains("PARENT_DONE"), "stdout: {stdout:?}");
    Ok(())
}
