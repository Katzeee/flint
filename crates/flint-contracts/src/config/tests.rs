use super::{DEFAULT_BRIDGE_PORT, RuntimeEndpoints, StateDir, local_bridge_port_in};
use std::fs;
use uuid::Uuid;

#[test]
fn runtime_endpoints_publish_overwrite_and_clear_without_touching_missing_dirs() {
    let root = std::env::temp_dir().join(format!("flint-endpoints-{}", Uuid::new_v4().simple()));
    let state = StateDir::new(root.clone());
    let runtime = state.runtime();

    assert_eq!(runtime.endpoints().unwrap(), None);
    assert_eq!(local_bridge_port_in(&state), DEFAULT_BRIDGE_PORT);
    assert!(!root.exists());

    let first = RuntimeEndpoints {
        control: 40001,
        bridge: 31234,
    };
    runtime.publish_endpoints(first).unwrap();
    assert_eq!(runtime.endpoints().unwrap(), Some(first));
    assert_eq!(local_bridge_port_in(&state), 31234);

    let second = RuntimeEndpoints {
        control: 40002,
        bridge: 31235,
    };
    runtime.publish_endpoints(second).unwrap();
    assert_eq!(runtime.endpoints().unwrap(), Some(second));
    assert_eq!(local_bridge_port_in(&state), 31235);

    runtime.clear_endpoints().unwrap();
    assert_eq!(runtime.endpoints().unwrap(), None);
    assert_eq!(local_bridge_port_in(&state), DEFAULT_BRIDGE_PORT);
    runtime.clear_endpoints().unwrap();

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn invalid_runtime_endpoints_file_is_rejected_and_local_bridge_port_falls_back() {
    let root = std::env::temp_dir().join(format!("flint-endpoints-invalid-{}", Uuid::new_v4().simple()));
    let state = StateDir::new(root.clone());
    let runtime = state.runtime();
    fs::create_dir_all(root.join("runtime")).unwrap();
    let path = root.join("runtime").join("endpoints.json");

    for invalid in [
        r#"{"control":0,"bridge":26321}"#,
        r#"{"control":40001,"bridge":0}"#,
        "{",
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(runtime.endpoints().is_err(), "{invalid}");
        assert_eq!(local_bridge_port_in(&state), DEFAULT_BRIDGE_PORT);
    }

    fs::remove_dir_all(&root).unwrap();
}
