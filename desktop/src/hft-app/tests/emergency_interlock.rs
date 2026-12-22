use hft_app::{save_config, AppConfig, ControlCommand, ControlResponse, ControlService};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
fn cli_persists_emergency_while_account_owner_is_active() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = workspace.join("verify").join(format!("emergency-{}-{unique}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.jsonl");
    let lock = dir.join("emergency.lock");
    let config = AppConfig {
        data_dir: dir.to_str().unwrap().into(),
        journal_path: journal.to_str().unwrap().into(),
        emergency_lock_path: lock.to_str().unwrap().into(),
        ..AppConfig::default()
    };
    let config_path = dir.join("config.json");
    save_config(&config, &config_path).unwrap();

    let mut owner = ControlService::open(config.clone()).unwrap();
    assert!(ControlService::open(config.clone()).is_err());
    let mut request = Command::new(env!("CARGO_BIN_EXE_hft-app"))
        .arg("--config")
        .arg(&config_path)
        .args(["emergency-stop", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while request.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            request.kill().unwrap();
            request.wait().unwrap();
            panic!("emergency CLI did not finish within the deadline");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = request.wait_with_output().unwrap();
    assert!(output.status.success());
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["emergency_lock_engaged"], true);
    assert_eq!(response["cancellation_confirmed"], false);
    assert!(!lock.exists(), "legacy mirror is created by the account owner");

    let ControlResponse::Snapshot(locked) = owner
        .handle_command_now(ControlCommand::ReadAccountSnapshot).unwrap() else {
            panic!("expected account snapshot");
        };
    assert!(locked.emergency_lock);
    assert!(lock.exists());
    drop(owner);
    let mut reopened = ControlService::open(config).unwrap();
    let ControlResponse::Snapshot(locked) = reopened
        .handle_command_now(ControlCommand::ReadAccountSnapshot).unwrap() else {
            panic!("expected recovered account snapshot");
        };
    assert!(locked.emergency_lock);
    drop(reopened);

    for filename in ["config.json", "journal.sqlite", "journal.sqlite.ownership.lock", "emergency.lock"] {
        fs::remove_file(dir.join(filename)).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}
