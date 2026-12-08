use std::process::{Command, Output};

fn cabin(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cabin"))
        .env_remove("CABIN_HOME")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn lists_apps_as_json() {
    let out = cabin(&["apps", "--json"]);
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let apps = value["apps"].as_array().unwrap();
    assert!(
        apps.iter()
            .any(|a| a["name"] == "juxable" && a["ram_mb"] == 768)
    );
}

#[test]
fn reports_errors_as_json() {
    let out = cabin(&["apps", "--json", "--home", "does-not-exist"]);
    assert!(!out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["error"].as_str().unwrap().contains("cabin.toml"));
}
