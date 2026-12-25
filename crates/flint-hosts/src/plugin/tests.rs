use super::*;
use crate::{
    companion::{CompanionEnv, TargetProbe},
    platform::PlatformEntry,
};
use flint_contracts::config::StateDir;
use std::fs;

#[test]
fn every_builtin_host_and_export_target_builds() {
    let registry = HostRegistry::builtin();
    assert!(registry.hosts().count() >= 10);
    assert_eq!(registry.display_name(SHELL_HOST_ID), Some("Shell"));
    assert_eq!(registry.display_name("wwise"), Some("Wwise"));

    for host in registry.hosts() {
        let materialized_attach = host.materialize_attach().unwrap();
        assert_eq!(
            host.capabilities().attachable,
            materialized_attach.is_some(),
            "capabilities.attachable diverged from materialize_attach for {}",
            host.id()
        );
        if let Some(attach) = materialized_attach {
            match attach {
                Attach::Inject(inject) => {
                    if let PlatformEntry::Python(entry) = inject.entry {
                        let expected = format!("{}/__init__.py", entry.module().replace('.', "/"));
                        assert!(
                            inject.layout.files().any(|(path, _)| path == expected),
                            "Python attach entry {expected} missing from staged layout for {}",
                            host.id()
                        );
                    }
                }
                Attach::Companion(companion) => {
                    let expected = format!("flint_bridge/{}/__init__.py", companion.host_id());
                    assert!(
                        companion.layout.files().any(|(path, _)| path == expected),
                        "Companion attach entry {expected} missing from staged layout for {}",
                        host.id()
                    );
                }
            }
        }
        let materialized_export = host.materialize_export().unwrap();
        assert_eq!(
            host.capabilities().exportable,
            materialized_export.is_some(),
            "capabilities.exportable diverged from materialize_export for {}",
            host.id()
        );
    }

    let targets = registry.export_targets();
    assert!(targets.iter().any(|t| t == "python"));
    if cfg!(windows) {
        assert!(targets.iter().any(|t| t == "dotnet"));
    }
    let py_export = registry
        .get("standalone_python")
        .unwrap()
        .materialize_export()
        .unwrap()
        .unwrap();
    assert!(
        py_export
            .layout
            .files()
            .any(|(path, _)| path == "flint_bridge/standalone_python/__init__.py")
    );
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn the_unity_package_manifest_carries_flint_version() {
    let registry = HostRegistry::builtin();
    let export = registry.get("unity").unwrap().materialize_export().unwrap().unwrap();
    let (_, manifest) = export
        .layout
        .files()
        .find(|(path, _)| *path == "package/package.json")
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(manifest).unwrap();
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn external_companion_plugin_loads_and_conflicts_or_unknown_fields_are_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let state = StateDir::new(temp.path().to_path_buf());
    let plugin_dir = state.host_plugins().join("demo_audio");
    fs::create_dir_all(plugin_dir.join("python").join("__pycache__")).unwrap();
    fs::write(
        plugin_dir.join("host.toml"),
        r#"
id = "demo_audio"
display_name = "Demo Audio"
executables = ["DemoAudio.exe"]

[attach]
mode = "companion"
env = "python"
python_dir = "python"
packages = ["demo-sdk==1.0.0"]
probes = ["listening_ports"]
"#,
    )
    .unwrap();
    fs::write(
        plugin_dir.join("python").join("__init__.py"),
        "def create_manager(target): pass\n",
    )
    .unwrap();
    fs::write(plugin_dir.join("python").join("bootstrap.lua"), "return 'hello'\n").unwrap();
    fs::write(plugin_dir.join("python").join("stale.pyc"), b"bytecode").unwrap();
    fs::write(
        plugin_dir.join("python").join("__pycache__").join("cached.pyc"),
        b"bytecode",
    )
    .unwrap();

    // Duplicate of a built-in host must be ignored rather than overriding built-ins.
    let dup_dir = state.host_plugins().join("maya_override");
    fs::create_dir_all(&dup_dir).unwrap();
    fs::write(
        dup_dir.join("host.toml"),
        "id = \"maya\"\ndisplay_name = \"Hijacked Maya\"\n",
    )
    .unwrap();

    // Reserved platform export name cannot be claimed by an external plugin ID.
    let platform_hijack = state.host_plugins().join("python_override");
    fs::create_dir_all(&platform_hijack).unwrap();
    fs::write(
        platform_hijack.join("host.toml"),
        "id = \"python\"\ndisplay_name = \"Hijacked Python\"\n",
    )
    .unwrap();

    // Typo inside `[attach]` must fail manifest deserialization.
    let typo_dir = state.host_plugins().join("typo_attach");
    fs::create_dir_all(&typo_dir).unwrap();
    fs::write(
        typo_dir.join("host.toml"),
        r#"
id = "typo_attach"
display_name = "Typo"

[attach]
mode = "companion"
env = "python"
python_dir = "python"
unknown_field = true
"#,
    )
    .unwrap();

    // Unknown probe name must fail manifest deserialization.
    let bad_probe_dir = state.host_plugins().join("bad_probe");
    fs::create_dir_all(&bad_probe_dir).unwrap();
    fs::write(
        bad_probe_dir.join("host.toml"),
        r#"
id = "bad_probe"
display_name = "Bad Probe"

[attach]
mode = "companion"
env = "python"
python_dir = "python"
probes = ["nonexistent_probe"]
"#,
    )
    .unwrap();

    let registry = HostRegistry::load(&state);
    assert_eq!(registry.display_name("maya"), Some("Maya"));
    assert_eq!(registry.display_name("demo_audio"), Some("Demo Audio"));
    assert_eq!(registry.display_name("shell"), Some("Shell"));
    assert!(registry.get("python").is_none());
    assert!(registry.get("typo_attach").is_none());
    assert!(registry.get("bad_probe").is_none());
    assert_eq!(
        registry
            .classify_executable(OsStr::new("demoaudio.exe"))
            .map(HostPlugin::id),
        Some("demo_audio")
    );
    let Attach::Companion(companion) = registry.attachment("demo_audio").unwrap() else {
        panic!("expected companion attach");
    };
    assert_eq!(companion.host_id(), "demo_audio");
    assert_eq!(companion.probes(), &[TargetProbe::ListeningPorts]);
    let CompanionEnv::Python { packages } = companion.env();
    assert_eq!(packages, &vec!["demo-sdk==1.0.0".to_string()]);
    assert!(
        companion
            .layout
            .files()
            .any(|(path, _)| path == "flint_bridge/demo_audio/__init__.py")
    );
    assert!(
        companion
            .layout
            .files()
            .any(|(path, _)| path == "flint_bridge/demo_audio/bootstrap.lua")
    );
    assert!(
        !companion
            .layout
            .files()
            .any(|(path, _)| path.ends_with(".pyc") || path.contains("__pycache__"))
    );
    assert!(
        companion
            .layout
            .files()
            .any(|(path, _)| path == "flint_bridge/__init__.py")
    );
}
