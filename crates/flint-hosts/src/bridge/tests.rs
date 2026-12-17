use super::*;

#[test]
fn every_declaration_builds() {
    for host in HostKind::iter() {
        let declaration = bridge(host);
        if let Some(attach) = declaration.attach {
            if let PlatformEntry::Python(entry) = attach.entry {
                let expected = format!("{}/__init__.py", entry.module().replace('.', "/"));
                assert!(
                    attach.layout.files().any(|(path, _)| path == expected),
                    "Python attach entry {expected} missing from staged layout for {host}"
                );
            }
        }
    }
    for platform in Platform::iter() {
        platform.install();
    }
}

#[test]
#[cfg(all(windows, target_arch = "x86_64"))]
fn the_unity_package_manifest_carries_flint_version() {
    let install = bridge(HostKind::Unity).install.unwrap();
    let (_, manifest) = install
        .layout
        .files()
        .find(|(path, _)| *path == "package/package.json")
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(manifest).unwrap();
    assert_eq!(manifest["version"], env!("CARGO_PKG_VERSION"));
}
