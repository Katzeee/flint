use std::{
    env,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

use anyhow::{Context, Result};

#[path = "../../npm.rs"]
mod npm;
mod runtimes;
mod setup;

struct Suite {
    name: &'static str,
    default: bool,
    run: fn(&Path) -> Result<()>,
}

const SUITES: &[Suite] = &[
    Suite {
        name: "lint",
        default: true,
        run: lint,
    },
    Suite {
        name: "rust",
        default: true,
        run: rust,
    },
    Suite {
        name: "gui",
        default: true,
        run: gui,
    },
    Suite {
        name: "python",
        default: true,
        run: python,
    },
    Suite {
        name: "csharp",
        default: true,
        run: csharp,
    },
    Suite {
        name: "hosts",
        default: false,
        run: hosts,
    },
];

fn codegen(root: &Path, args: &[String]) -> Result<()> {
    let protoc = env::var_os("PROTOC").unwrap_or_else(|| setup::protoc_path(root).into_os_string());
    let mut command = vec!["run", "--locked", "--package", "contracts-codegen", "--"];
    command.extend(args.iter().map(String::as_str));
    execute(root, "cargo", &command, &[("PROTOC", &protoc)])
}

fn lint(root: &Path) -> Result<()> {
    execute(root, "cargo", &["fmt", "--all", "--", "--check"], &[])?;
    let target = target_dir(root).join("lint");
    #[cfg(windows)]
    let target = PathBuf::from(target.to_string_lossy().trim_start_matches(r"\\?\"));
    execute(
        root,
        "cargo",
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        &[("CARGO_TARGET_DIR", target.as_os_str())],
    )
}

fn rust(root: &Path) -> Result<()> {
    cargo_test(root, &["test", "--workspace", "--locked"])
}

fn gui_checks(root: &Path) -> Result<()> {
    let app = root.join("apps/flint");
    execute(&app, "npm", &["run", "format:check"], &[])?;
    execute(&app, "npm", &["run", "lint"], &[])?;
    execute(&app, "npm", &["run", "typecheck"], &[])
}

fn gui(root: &Path) -> Result<()> {
    let app = root.join("apps/flint");
    execute(&app, "npm", &["run", "build"], &[])?;
    gui_checks(root)?;
    execute(&app, "npm", &["test"], &[])
}

fn python_tool(root: &Path, command: &[&str]) -> Result<()> {
    let python = setup::python_request(root)?;
    let mut args = vec![
        "run",
        "--project",
        "bridges",
        "--locked",
        "--no-sync",
        "--all-groups",
        "--python",
        &python,
    ];
    args.extend_from_slice(command);
    execute(root, "uv", &args, &[])
}

fn python_checks(root: &Path) -> Result<()> {
    python_tool(
        root,
        &["ruff", "format", "--check", "--config", "bridges/pyproject.toml", "."],
    )?;
    python_tool(root, &["ruff", "check", "--config", "bridges/pyproject.toml", "."])
}

fn csharp_checks(root: &Path) -> Result<()> {
    let bridges = root.join("bridges");
    execute(
        &bridges,
        "dotnet",
        &["format", "Flint.slnx", "--verify-no-changes", "--no-restore"],
        &[],
    )?;
    for folder in ["hosts/unity/upm", "../tests/fixtures"] {
        execute(
            &bridges,
            "dotnet",
            &["format", "whitespace", folder, "--folder", "--verify-no-changes"],
            &[],
        )?;
    }
    execute(
        &bridges,
        "dotnet",
        &["build", "Flint.slnx", "--no-restore", "--warnaserror", "--nologo"],
        &[],
    )
}

fn check(root: &Path, names: &[String]) -> Result<()> {
    let selected: Vec<&str> = if names.is_empty() {
        vec!["rust", "gui", "python", "csharp"]
    } else {
        names.iter().map(String::as_str).collect()
    };
    for name in selected {
        match name {
            "rust" => lint(root),
            "gui" => gui_checks(root),
            "python" => python_checks(root),
            "csharp" => csharp_checks(root),
            "hooks" => setup::run_hooks(root),
            _ => anyhow::bail!("unknown check {name:?}; expected rust, gui, python, csharp, or hooks"),
        }
        .with_context(|| format!("[{name}]"))?;
    }
    Ok(())
}

fn python_environment(root: &Path, command: &[&str]) -> Result<()> {
    let python = setup::python_request(root)?;
    let mut args = vec![
        "run",
        "--directory",
        "bridges",
        "--locked",
        "--package",
        "flint-bridge",
        "--no-sync",
        "--all-groups",
        "--python",
        &python,
    ];
    args.extend_from_slice(command);
    execute(root, "uv", &args, &[])
}

fn python(root: &Path) -> Result<()> {
    python_checks(root)?;
    python_environment(root, &["pytest", "-q"])?;
    python_environment(
        root,
        &[
            "cargo",
            "test",
            "--locked",
            "--package",
            "flint-bridge-bootstrap",
            "--",
            "runtimes::cpython::",
            "--ignored",
        ],
    )?;
    cargo_test(
        root,
        &[
            "test",
            "--locked",
            "--package",
            "flint",
            "--test",
            "product",
            "--",
            "runtime::python::",
            "--ignored",
        ],
    )
}

fn csharp(root: &Path) -> Result<()> {
    csharp_checks(root)?;
    execute(
        &root.join("bridges/platforms/dotnet"),
        "dotnet",
        &[
            "test",
            "--project",
            "tests/Flint.Bridge.Tests/Flint.Bridge.Tests.csproj",
            "-p:RestoreLockedMode=true",
            "-p:NuGetAudit=false",
        ],
        &[],
    )?;
    cargo_test(
        root,
        &[
            "test",
            "--locked",
            "--package",
            "flint",
            "--test",
            "product",
            "--",
            "runtime::csharp::",
            "--ignored",
        ],
    )
}

fn hosts(root: &Path) -> Result<()> {
    cargo_test(
        root,
        &[
            "test",
            "--locked",
            "--package",
            "flint",
            "--test",
            "product",
            "--",
            "hosts::",
            "--ignored",
            "--test-threads=1",
        ],
    )
}

fn cargo_test(root: &Path, args: &[&str]) -> Result<()> {
    let mut args = args.to_vec();
    let options = args.iter().position(|arg| *arg == "--").unwrap_or(args.len());
    args.splice(options..options, ["--features", "flint/test-runtime"]);
    let target = target_dir(root).join("tests");
    // Tauri's permission globbing requires ordinary Windows paths.
    #[cfg(windows)]
    let target = PathBuf::from(target.to_string_lossy().trim_start_matches(r"\\?\"));
    execute(root, "cargo", &args, &[("CARGO_TARGET_DIR", target.as_os_str())])
}

fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR")
        .map(|path| root.join(path))
        .unwrap_or_else(|| root.join("target"))
}

fn execute(directory: &Path, program: &str, args: &[&str], envs: &[(&str, &OsStr)]) -> Result<()> {
    println!("> {program} {}", args.join(" "));
    let mut command = match program {
        "npm" => npm::command(),
        _ => Command::new(program),
    };
    let status = command
        .args(args)
        .envs(envs.iter().copied())
        .current_dir(directory)
        .status()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                anyhow::Error::new(error).context(format!("`{program}` is not on PATH; see docs/development.md"))
            }
            _ => anyhow::Error::from(error),
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow::anyhow!("{program} exited with {status}"))
    }
}

fn usage() -> String {
    let names: Vec<_> = SUITES.iter().map(|suite| suite.name).collect();
    format!(
        "Usage: cargo xtask setup\n       cargo codegen [--check]\n       cargo xtask test [{}]...\n       cargo xtask check [rust|gui|python|csharp|hooks]...\n       cargo xtask bundle-runtimes [output-dir]\nSetup prepares repository dependencies and installs Git hooks.\nWithout suite names, test runs every default suite.",
        names.join("|")
    )
}

fn test(root: &Path, names: &[String]) -> Result<()> {
    let selected: Vec<&Suite> = if names.is_empty() {
        SUITES.iter().filter(|suite| suite.default).collect()
    } else {
        names
            .iter()
            .map(|name| {
                SUITES
                    .iter()
                    .find(|suite| suite.name == name)
                    .ok_or_else(|| anyhow::anyhow!("unknown suite `{name}`\n{}", usage()))
            })
            .collect::<std::result::Result<_, _>>()?
    };
    for suite in selected {
        println!("[{}]", suite.name);
        (suite.run)(root).with_context(|| format!("[{}]", suite.name))?;
    }
    Ok(())
}

fn dispatch(args: &[String]) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize()?;
    match args.split_first() {
        Some((command, args)) if command == "codegen" => codegen(&root, args),
        Some((command, names)) if command == "test" => test(&root, names),
        Some((command, names)) if command == "check" => check(&root, names),
        Some((command, args)) if command == "bundle-runtimes" => runtimes::bundle(&root, args),
        Some((command, args)) if command == "setup" && args.is_empty() => setup::run(&root),
        _ => Err(anyhow::anyhow!(usage())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match dispatch(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
