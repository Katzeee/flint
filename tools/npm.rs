use std::process::Command;

/// Pass only fixed build arguments because cmd interprets shell syntax.
pub fn command() -> Command {
    if cfg!(windows) {
        // Let Windows resolve npm.cmd or npm.exe in PATH order.
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "npm"]);
        cmd
    } else {
        Command::new("npm")
    }
}
