//! `vinosearch doctor --json` prints one JSON document on stdout and exits as
//! plain `doctor` does, with no OpenVINO runtime to load.

use std::process::{Command, Output};

fn doctor(args: &[&str]) -> Output {
    let home = std::env::temp_dir().join(format!("vinosearch-doctor-{}", std::process::id()));
    Command::new(env!("CARGO_BIN_EXE_vinosearch"))
        .arg("doctor")
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("VINOSEARCH_OPENVINO_DIR", home.join("no-runtime"))
        .env_remove("VINOSEARCH_CONFIG")
        .output()
        .unwrap()
}

#[test]
fn a_missing_runtime_is_a_failed_check_with_the_same_exit_code() {
    let plain = doctor(&[]);
    let json = doctor(&["--json"]);
    assert!(!plain.status.success());
    assert_eq!(json.status.code(), plain.status.code());
    let got: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(got["failed"], serde_json::json!(["error"]));
    let last = got["checks"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["status"], "FAIL");
    assert!(
        last["detail"]
            .as_str()
            .unwrap()
            .contains("install-runtime.sh"),
        "{last}"
    );
    assert!(String::from_utf8_lossy(&plain.stdout).starts_with("npu:       "));
}
