//! The request the launcher writes and the result it reads back.

use epic_prerequisite_runner::Config;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

/// A private folder of this test's own, and a request whose result goes there.
fn request(name: &str) -> (PathBuf, Value) {
    let dir = std::env::temp_dir().join(format!("epic-runner-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let request = json!({
        "schemaVersion": 1,
        "kind": "exe",
        "executable": "C:\\Game\\setup.exe",
        "args": [],
        "cwd": "C:\\Game",
        "nonce": "attempt-id",
        "resultPath": dir.join("result.json"),
    });
    (dir, request)
}

fn read(dir: &std::path::Path, request: &Value) -> std::io::Result<Config> {
    let file = dir.join("request.json");
    fs::write(&file, request.to_string()).unwrap();
    Config::read(&file)
}

#[test]
fn a_request_is_read_and_its_whole_exit_code_published() {
    let (dir, request) = request("outcome");
    let config = read(&dir, &request).unwrap();
    config.write_outcome(0xC000_0005).unwrap();
    let result: Value =
        serde_json::from_slice(&fs::read(dir.join("result.json")).unwrap()).unwrap();
    assert_eq!(
        result,
        json!({"schemaVersion": 1, "nonce": "attempt-id", "exitCode": 0xC000_0005_u32})
    );
    // a result is published once
    assert!(config.write_outcome(0).is_err());
    assert!(read(&dir, &request).is_err());
}

#[test]
fn a_reboot_takes_no_command_of_the_callers() {
    let (dir, mut request) = request("reboot");
    request["kind"] = json!("reboot");
    assert!(read(&dir, &request).is_err(), "with an executable");
    request["executable"] = json!("");
    assert!(read(&dir, &request).is_ok());
    request["args"] = json!(["-s"]);
    assert!(read(&dir, &request).is_err(), "with arguments");
}

#[test]
fn what_does_not_fit_the_protocol_is_refused() {
    let (dir, good) = request("refused");
    let elsewhere = std::env::temp_dir().join("result.json");
    for (key, value) in [
        ("schemaVersion", json!(2)),
        ("kind", json!("cmd")),
        ("executable", json!("")),
        ("nonce", json!("../escape")),
        ("nonce", json!("")),
        ("cwd", json!("")),
        ("resultPath", json!(elsewhere)),
        ("unknownField", json!(true)),
    ] {
        let mut bad = good.clone();
        bad[key] = value.clone();
        assert!(read(&dir, &bad).is_err(), "{key} = {value}");
    }
}
