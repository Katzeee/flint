use super::{DEFAULT_BRIDGE_PORT, RuntimeEndpoints, StateDir};
use crate::host_settings::HostSettings;
use std::fs;
use uuid::Uuid;

#[test]
fn runtime_endpoints_publish_overwrite_reject_invalid_and_clear() {
    let root = std::env::temp_dir().join(format!("flint-endpoints-{}", Uuid::new_v4().simple()));
    let runtime = StateDir::new(root.clone()).runtime();

    assert_eq!(runtime.endpoints().unwrap(), None);
    assert_eq!(runtime.bridge_port(), DEFAULT_BRIDGE_PORT);
    assert!(!root.exists());

    let first = RuntimeEndpoints {
        control: 40001,
        bridge: 31234,
        tool_dir: None,
    };
    runtime.publish_endpoints(first.clone()).unwrap();
    assert_eq!(runtime.endpoints().unwrap(), Some(first));
    assert_eq!(runtime.bridge_port(), 31234);

    let second = RuntimeEndpoints {
        control: 40002,
        bridge: 31235,
        tool_dir: None,
    };
    runtime.publish_endpoints(second.clone()).unwrap();
    assert_eq!(runtime.endpoints().unwrap(), Some(second));
    assert_eq!(runtime.bridge_port(), 31235);

    let path = root.join("runtime").join("endpoints.json");
    for invalid in [
        r#"{"control":0,"bridge":31235}"#,
        r#"{"control":40002,"bridge":0}"#,
        "{",
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(runtime.endpoints().is_err(), "{invalid}");
        assert_eq!(runtime.bridge_port(), DEFAULT_BRIDGE_PORT);
    }

    runtime.clear_endpoints().unwrap();
    assert_eq!(runtime.endpoints().unwrap(), None);
    assert_eq!(runtime.bridge_port(), DEFAULT_BRIDGE_PORT);
    runtime.clear_endpoints().unwrap();

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn host_settings_port_is_optional_and_rejects_explicit_zero() {
    let local: HostSettings = serde_json::from_str(r#"{"address":"127.0.0.1","name":"Maya"}"#).unwrap();
    assert!(local.valid());
    assert_eq!(local.port, None);
    assert!(!serde_json::to_string(&local).unwrap().contains("\"port\""));

    let zero: HostSettings = serde_json::from_str(r#"{"address":"127.0.0.1","port":0,"name":"Maya"}"#).unwrap();
    assert!(!zero.valid());

    let explicit: HostSettings = serde_json::from_str(r#"{"address":"127.0.0.1","port":12345,"name":"Maya"}"#).unwrap();
    assert!(explicit.valid());
    assert_eq!(explicit.port, Some(12345));
}
