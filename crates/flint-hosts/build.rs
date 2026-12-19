use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

fn sources(directory: &Path, extension: &str, prefix: &str) -> Vec<(String, PathBuf)> {
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut found: Vec<_> = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|value| value == extension))
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (format!("{prefix}{name}"), path)
        })
        .collect();
    found.sort();
    found
}

/// The Python platform library declared by `bridges/pyproject.toml`.
fn python_library(bridges: &Path) -> Vec<(String, PathBuf)> {
    let manifest = bridges.join("pyproject.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let manifest: toml::Table = fs::read_to_string(&manifest).unwrap().parse().unwrap();
    manifest["tool"]["setuptools"]["package-dir"]
        .as_table()
        .unwrap()
        .iter()
        .flat_map(|(package, directory)| {
            let directory = directory.as_str().unwrap();
            sources(
                &bridges.join(directory),
                "py",
                &format!("{}/", package.replace('.', "/")),
            )
        })
        .collect()
}

fn table(output: &mut String, name: &str, files: &[(String, PathBuf)]) {
    writeln!(output, "pub(crate) static {name}: &[(&str, &[u8])] = &[").unwrap();
    for (path, source) in files {
        writeln!(
            output,
            "    ({path:?}, include_bytes!({:?})),",
            source.display().to_string()
        )
        .unwrap();
    }
    writeln!(output, "];").unwrap();
}

/// Compile a `.csproj` host adapter into `out` and return its `<ProjectName>.dll` output.
fn build_dotnet_adapter(host_dir: &Path, csproj: &Path, bridges: &Path, out: &Path) -> (String, PathBuf) {
    println!("cargo:rerun-if-changed={}", bridges.join("global.json").display());
    let stem = host_dir.file_name().unwrap().to_string_lossy();
    let build = out.join(format!("{stem}-adapter"));
    let status = std::process::Command::new("dotnet")
        .current_dir(host_dir)
        .args([
            "build",
            "-c",
            "Release",
            "-p:RestoreLockedMode=true",
            "--nologo",
            "-v",
            "quiet",
            "-o",
        ])
        .arg(&build)
        .status()
        .expect("dotnet (from bridges/global.json) is required to build .NET host adapters");
    assert!(status.success(), ".NET adapter build failed in {}", host_dir.display());
    let assembly = format!("{}.dll", csproj.file_stem().unwrap().to_string_lossy());
    (assembly.clone(), build.join(&assembly))
}

fn collect_host_tree(root: &Path, directory: &Path, out: &mut BTreeMap<String, PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut entries: Vec<_> = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", directory.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().and_then(|v| v.to_str()).unwrap_or_default();
        if path.is_dir() {
            if matches!(name, "tests" | "__pycache__" | "bin" | "obj") {
                continue;
            }
            collect_host_tree(root, &path, out);
        } else if path.is_file() {
            if path.extension().is_some_and(|ext| ext == "pyc") {
                continue;
            }
            println!("cargo:rerun-if-changed={}", path.display());
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.insert(rel, path);
        }
    }
}

/// Embed every built-in host directory under `bridges/hosts/*/` verbatim without interpreting `host.toml`.
fn builtin_hosts(bridges: &Path, out: &Path, os: &str, arch: &str) -> Vec<(String, Vec<(String, PathBuf)>)> {
    let hosts_root = bridges.join("hosts");
    println!("cargo:rerun-if-changed={}", hosts_root.display());
    let mut dirs: Vec<_> = fs::read_dir(&hosts_root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir() && p.join("host.toml").is_file())
        .collect();
    dirs.sort();

    let mut result = Vec::new();
    for host_dir in dirs {
        let id = host_dir.file_name().unwrap().to_string_lossy().into_owned();
        let mut files = BTreeMap::<String, PathBuf>::new();
        collect_host_tree(&host_dir, &host_dir, &mut files);

        if os == "windows" && arch == "x86_64" {
            let mut csprojs: Vec<PathBuf> = fs::read_dir(&host_dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "csproj"))
                .collect();
            csprojs.sort();
            for csproj in csprojs {
                let (assembly, built_path) = build_dotnet_adapter(&host_dir, &csproj, bridges, out);
                files.insert(assembly, built_path);
            }
        }

        result.push((id, files.into_iter().collect()));
    }
    result
}

/// Build a workspace cdylib for the current target in its own target directory,
/// since the outer build holds the workspace's.
fn workspace_library(root: &Path, out: &Path, package: &str, rustflags: &str) -> PathBuf {
    for input in ["Cargo.toml", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
    for directory in ["flint-contracts", "flint-bridge-core", "flint-bridge-bootstrap"] {
        println!(
            "cargo:rerun-if-changed={}",
            root.join("crates").join(directory).display()
        );
    }
    let target = std::env::var("TARGET").unwrap();
    let target_dir = out.join(package);
    let status = std::process::Command::new(std::env::var_os("CARGO").unwrap())
        .current_dir(root)
        // Cargo gives build scripts CARGO_ENCODED_RUSTFLAGS, which overrides RUSTFLAGS.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env("RUSTFLAGS", rustflags)
        .args(["build", "--locked", "--release", "-p", package, "--target", &target])
        .arg("--target-dir")
        .arg(&target_dir)
        .status()
        .unwrap_or_else(|error| panic!("cannot build {package}: {error}"));
    assert!(status.success(), "{package} build failed");
    let name = package.replace('-', "_");
    let file = match std::env::var("CARGO_CFG_TARGET_OS").unwrap().as_str() {
        "windows" => format!("{name}.dll"),
        "macos" => format!("lib{name}.dylib"),
        _ => format!("lib{name}.so"),
    };
    target_dir.join(&target).join("release").join(file)
}

fn binary(output: &mut String, name: &str, path: &Path) {
    writeln!(
        output,
        "pub(crate) static {name}: &[u8] = include_bytes!({:?});",
        path.display().to_string()
    )
    .unwrap();
}

fn main() {
    let bridges = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../bridges")
        .canonicalize()
        .unwrap();
    // include_bytes! reads ordinary paths; keep Windows verbatim prefixes out of them.
    let bridges = PathBuf::from(bridges.to_string_lossy().trim_start_matches(r"\\?\"));
    let mut output = String::new();
    table(&mut output, "PYTHON_LIBRARY", &python_library(&bridges));
    table(
        &mut output,
        "DOTNET_BINDING",
        &sources(&bridges.join("platforms/dotnet/src/Flint.Bridge"), "cs", ""),
    );
    let root = bridges.parent().unwrap();
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let hosts = builtin_hosts(&bridges, &out, &os, &arch);
    writeln!(output, "pub(crate) static BUILTIN_HOSTS: &[EmbeddedHost] = &[").unwrap();
    for (id, files) in &hosts {
        writeln!(output, "    ({id:?}, &[").unwrap();
        for (path, source) in files {
            writeln!(
                output,
                "        ({path:?}, include_bytes!({:?})),",
                source.display().to_string()
            )
            .unwrap();
        }
        writeln!(output, "    ]),").unwrap();
    }
    writeln!(output, "];").unwrap();

    binary(
        &mut output,
        "NATIVE_CORE",
        &workspace_library(root, &out, "flint-bridge-core", ""),
    );
    if os == "windows" {
        // The bootstrap links the C runtime statically so it needs none in the target host.
        let bootstrap = workspace_library(root, &out, "flint-bridge-bootstrap", "-C target-feature=+crt-static");
        binary(&mut output, "BOOTSTRAP", &bootstrap);
    }
    fs::write(out.join("embedded.rs"), output).unwrap();
}
