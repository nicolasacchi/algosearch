//! Runs the compiled binary on a temporary registry. All traffic goes to a
//! closed local port through HTTPS_PROXY, so every site is unreachable.

use std::process::{Command, Output};

fn search_all(name: &str, registry: serde_json::Value) -> Output {
    let home = std::env::temp_dir().join(format!("algosearch-{name}-{}", std::process::id()));
    // Linux reads XDG_CONFIG_HOME, macOS uses Library/Application Support.
    for dir in [
        home.join("algosearch"),
        home.join("Library/Application Support/algosearch"),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sites.json"), registry.to_string()).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_algosearch"))
        .args(["--json", "search", "--all", "mug"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&home).unwrap();
    output
}

fn site(indices: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "url": "https://shop.example", "name": "x", "indices": indices, "discovery_method": "manual",
        "discovered_at": "2026-01-01T00:00:00Z", "last_verified": "2026-01-01T00:00:00Z"
    })
}

#[test]
fn every_site_failing_is_an_error_that_names_the_sites() {
    let index = serde_json::json!([{
        "app_id": "TESTAPP", "api_key": "not-a-real-key", "index_name": "products", "is_default": true
    }]);
    let output = search_all(
        "all-fail",
        serde_json::json!({"version": 1, "sites": {
            "unreachable": site(index), "empty": site(serde_json::json!([]))
        }}),
    );
    assert_eq!(output.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&output.stdout).expect("one JSON document");
    let error = v["error"].as_str().unwrap();
    assert!(
        error.contains("site 'unreachable': network error"),
        "{error}"
    );
    assert!(error.contains("site 'empty': no indices"), "{error}");
    assert!(!error.contains("not-a-real-key"), "{error}");
}
