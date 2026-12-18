use super::*;
use flint_contracts::config::StateDir;

#[test]
fn every_builtin_host_and_platform_declaration_builds() {
    let registry = HostRegistry::builtin();
    assert!(registry.hosts().count() >= 8);
    for host in registry.hosts() {
        if let Some(attach) = host.attach().unwrap() {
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
                    let expected = format!("{}/__init__.py", companion.module.replace('.', "/"));
                    assert!(
                        companion.layout.files().any(|(path, _)| path == expected),
                        "Companion attach entry {expected} missing from staged layout for {}",
                        host.id()
                    );
                }
            }
        }
        let _ = host.install().unwrap();
    }
    for platform in Platform::iter() {
        let _ = platform.install().unwrap();
    }
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn the_unity_package_manifest_carries_flint_version() {
    let registry = HostRegistry::builtin();
    let install = registry.get("unity").unwrap().install().unwrap().unwrap();
    let (_, manifest) = install
        .layout
        .files()
        .find(|(path, _)| *path == "package/package.json")
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(manifest).unwrap();
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn external_companion_plugin_loads_and_assembles_under_flint_bridge() {
    let temp = tempfile::tempdir().unwrap();
    let state = StateDir::new(temp.path().to_path_buf());
    let plugin_dir = state.host_plugins().join("demo_audio");
    fs::create_dir_all(plugin_dir.join("python")).unwrap();
    fs::write(
        plugin_dir.join("host.toml"),
        r#"
id = "demo_audio"
display_name = "Demo Audio"
executables = ["DemoAudio.exe"]

[attach]
mode = "companion"
runtime = "python"
python_dir = "python"
packages = ["demo-sdk==1.0.0"]
"#,
    )
    .unwrap();
    fs::write(
        plugin_dir.join("python").join("__init__.py"),
        "def create_manager(target_pid, listening_ports): pass\n",
    )
    .unwrap();

    // Duplicate of a built-in host must be ignored rather than overriding built-ins.
    let dup_dir = state.host_plugins().join("maya_override");
    fs::create_dir_all(dup_dir.join("python")).unwrap();
    fs::write(
        dup_dir.join("host.toml"),
        "id = \"maya\"\ndisplay_name = \"Hijacked Maya\"\n",
    )
    .unwrap();

    let registry = HostRegistry::load(&state);
    assert_eq!(registry.display_name("maya"), Some("Maya"));
    assert_eq!(registry.display_name("demo_audio"), Some("Demo Audio"));
    assert_eq!(registry.display_name("shell"), Some("Shell"));
    assert_eq!(
        registry
            .classify_executable(OsStr::new("demoaudio.exe"))
            .map(HostPlugin::id),
        Some("demo_audio")
    );
    let Attach::Companion(companion) = registry.attachment("demo_audio").unwrap() else {
        panic!("expected companion attach");
    };
    assert_eq!(companion.module, "flint_bridge.demo_audio");
    assert_eq!(companion.packages, vec!["demo-sdk==1.0.0"]);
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
            .any(|(path, _)| path == "flint_bridge/__init__.py")
    );
}
