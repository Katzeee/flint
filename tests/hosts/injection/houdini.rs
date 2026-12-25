use crate::hosts::host_executable;
use crate::support::*;
use anyhow::Result;
use std::{
    fs,
    process::{Command, Stdio},
    time::Duration,
};

#[test]
#[ignore = "real host: set FLINT_HOUDINI_EXE and run `cargo xtask test hosts`"]
fn attach_executes_on_houdinis_main_thread() -> Result<()> {
    let executable = host_executable("FLINT_HOUDINI_EXE")?;
    let app = App::evidence("houdini-attach");
    app.call("start", &[], 0)?;
    let profile = app.directory.join("profile");
    fs::create_dir_all(&profile)?;
    let mut command = Command::new(&executable);
    command
        .current_dir(&app.directory)
        .env("HOUDINI_USER_PREF_DIR", profile.join("__HVER__"))
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONHOME")
        .env_remove("QT_QPA_PLATFORM")
        .stdin(Stdio::null())
        .stdout(fs::File::create(app.directory.join("host.stdout"))?)
        .stderr(fs::File::create(app.directory.join("host.stderr"))?);
    hidden(&mut command);
    let mut host = OwnedProcess(command.spawn()?);
    wait_until(Duration::from_secs(90), || {
        anyhow::ensure!(host.0.try_wait()?.is_none(), "Houdini exited before attach");
        let info = app.call("apps", &["info", "--pid", &host.0.id().to_string()], 0)?;
        Ok(!info["window"].is_null())
    })?;
    app.call("attach", &["--pid", &host.0.id().to_string()], 0)?;
    let mut instance = None;
    wait_until(Duration::from_secs(120), || {
        anyhow::ensure!(host.0.try_wait()?.is_none(), "Houdini exited before registration");
        instance = app.instance("houdini")?;
        Ok(instance.is_some())
    })?;
    let instance = instance.unwrap();
    let id = instance["instance_id"].as_str().unwrap();
    let workflow = app.workflow("houdini")?;
    let execution = app.execute(id, &workflow, include_str!("../../fixtures/houdini_scene.py"), 0)?;
    let detail = app.details(&workflow, &execution, 0)?;
    assert_eq!(detail["stdout"], "HOUDINI_SCENE_OK\n");
    let failure = app.execute(id, &workflow, "raise ValueError('HOUDINI_EXPECTED')", 1)?;
    assert_eq!(failure["error"]["code"], "execution_failed");
    let failure = app.execute(id, &workflow, "if :", 1)?;
    assert_eq!(failure["error"]["code"], "preparation_failed");
    assert_eq!(app.execute(id, &workflow, "print('alive')", 0)?["status"], "succeeded");
    Ok(())
}
