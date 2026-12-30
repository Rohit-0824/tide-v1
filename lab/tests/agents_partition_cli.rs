use std::io::Write;
use std::process::{Command, Output, Stdio};

fn math_eval(input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agents"))
        .arg("--math-eval")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("launch agents math bridge");
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn purged_cv_command_reads_all_header_fields_and_interval_payload() {
    let output = math_eval("PURGED_CV  2\t0 0  0, 1, 1 | 10, 11, 11\n");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "OK_FOLDS 2 0:1:0:: 1:0:1::"
    );
}

#[test]
fn cpcv_command_reads_all_header_fields_and_interval_payload() {
    let output = math_eval("CPCV 3 2 0 0 3 0,1,1|10,11,11|20,21,21\n");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "OK_FOLDS 3 0:2:0,1:: 1:1:0,2:: 2:0:1,2::"
    );
}

#[test]
fn partition_commands_reject_incomplete_headers_and_invalid_intervals() {
    let output = math_eval("PURGED_CV 2 0\n");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("PURGED_CV expects:"));

    let output = math_eval("CPCV 3 2 0 0 3 0,1|10,11,11|20,21,21\n");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interval 0 expects start,end,label_ms"));
}
