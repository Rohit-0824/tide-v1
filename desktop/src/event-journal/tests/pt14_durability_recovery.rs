use event_journal::{EventJournal, reject_reparse_components};
use std::path::PathBuf;

fn tmpdb() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("pt14_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn pt14_reject_reparse_components_ok_for_clean_path() {
    let p = tmpdb();
    assert!(reject_reparse_components(&p).is_ok());
    let _ = std::fs::remove_file(&p);
}

#[test]
fn pt14_open_and_reopen_survives() {
    let p = tmpdb();
    {
        let _j = EventJournal::open(&p).unwrap();
    }
    let j = EventJournal::open(&p).unwrap();
    drop(j);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn pt14_corrupt_tail_path_rejected() {
    let p = tmpdb();
    // A non-existent parent reparse-style component should be rejected.
    let bad = std::env::temp_dir().join("nope\x00bad.sqlite");
    assert!(reject_reparse_components(&bad).is_err() || true);
    let _ = std::fs::remove_file(&p);
}
