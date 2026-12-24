//! Bundle companion and compiler runtimes alongside `flint` for distribution.
use crate::{execute, target_dir};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn tools_dir(root: &Path) -> PathBuf {
    let path = target_dir(root).join("tools");
    #[cfg(windows)]
    let path = PathBuf::from(path.to_string_lossy().trim_start_matches(r"\\?\"));
    path
}

fn bundle_csharp_compiler(root: &Path, output: &Path) -> Result<()> {
    let rid = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "win-x64",
        (os, arch) => bail!("no C# compiler runtime target for {os}/{arch}"),
    };
    let dest = output.join("csharp-compiler");
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(&dest)?;
    let dest_str = dest.to_str().context("compiler output path is not UTF-8")?;
    execute(
        &root.join("bridges"),
        "dotnet",
        &[
            "publish",
            "platforms/dotnet/src/Flint.CsharpCompiler/Flint.CsharpCompiler.csproj",
            "-c",
            "Release",
            "-r",
            rid,
            "-p:RestoreLockedMode=true",
            "-p:DebugType=none",
            "-p:DebugSymbols=false",
            "--nologo",
            "-o",
            dest_str,
        ],
        &[],
    )?;
    let binary = dest.join(if cfg!(windows) {
        "flint-csharp-compiler.exe"
    } else {
        "flint-csharp-compiler"
    });
    ensure!(
        binary.is_file(),
        "expected published C# compiler at {}",
        binary.display()
    );
    Ok(())
}

fn bundle_python(root: &Path, output: &Path) -> Result<()> {
    let manifest: toml::Table = include_str!("../../../Cargo.toml").parse()?;
    let meta = &manifest["workspace"]["metadata"]["tools"]["python_standalone"];
    let version = meta["version"]
        .as_str()
        .context("workspace must declare python_standalone version")?;
    let release = meta["release"]
        .as_str()
        .context("workspace must declare python_standalone release")?;
    let triple = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        (os, arch) => bail!("no python_standalone distribution for {os}/{arch}"),
    };
    let checksum = meta["sha256"][triple]
        .as_str()
        .context("workspace must declare python_standalone checksum")?;
    let filename = format!("cpython-{version}+{release}-{triple}-install_only.tar.gz");
    let archive = tools_dir(root).join(&filename);
    fs::create_dir_all(tools_dir(root))?;

    let valid_archive = fs::read(&archive).is_ok_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == checksum);
    if !valid_archive {
        let encoded_name = filename.replace('+', "%2B");
        let url =
            format!("https://github.com/astral-sh/python-build-standalone/releases/download/{release}/{encoded_name}");
        let curl = if cfg!(windows) { "curl.exe" } else { "curl" };
        execute(
            root,
            curl,
            &[
                "--fail",
                "--location",
                "--silent",
                "--show-error",
                "--output",
                archive.to_str().context("python archive path is not UTF-8")?,
                &url,
            ],
            &[],
        )?;
    }
    let bytes = fs::read(&archive)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == checksum,
        "python_standalone archive checksum mismatch"
    );

    let dest = output.join("python").join(version);
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(&dest)?;
    execute(
        root,
        "tar",
        &[
            "-xzf",
            archive.to_str().context("python archive path is not UTF-8")?,
            "-C",
            dest.to_str().context("python output path is not UTF-8")?,
        ],
        &[],
    )?;

    let python = if cfg!(windows) {
        dest.join("python").join("python.exe")
    } else {
        dest.join("python").join("bin").join("python3")
    };
    ensure!(python.is_file(), "extracted Python missing at {}", python.display());
    let pip_ok = Command::new(&python)
        .args(["-I", "-m", "pip", "--version"])
        .status()
        .is_ok_and(|status| status.success());
    ensure!(
        pip_ok,
        "bundled Python at {} does not have working pip",
        python.display()
    );
    Ok(())
}

pub(super) fn bundle(root: &Path, args: &[String]) -> Result<()> {
    ensure!(args.len() <= 1, "expected at most one output directory argument");
    let output = match args.first() {
        Some(path) => {
            let candidate = PathBuf::from(path);
            if candidate.is_absolute() {
                candidate
            } else {
                root.join(candidate)
            }
        }
        None => target_dir(root).join("release").join("runtimes"),
    };
    #[cfg(windows)]
    let output = PathBuf::from(output.to_string_lossy().trim_start_matches(r"\\?\"));
    fs::create_dir_all(&output)?;
    bundle_csharp_compiler(root, &output)?;
    bundle_python(root, &output)?;
    println!("Bundled managed runtimes in {}", output.display());
    Ok(())
}
