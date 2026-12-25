use super::*;

/// `finish` joins the heartbeat thread; it must observe `stop`
/// within a sleep slice, not wait out a full HEARTBEAT period.
#[test]
fn finish_does_not_wait_out_heartbeat() {
    let dir = tempfile::tempdir().expect("tempdir");
    let atc_dir = dir.path().join(".atc");
    fs::create_dir_all(&atc_dir).expect("mkdir .atc");
    let project = WorkspaceRoot {
        root: dir.path().to_path_buf(),
        atc_dir,
    };
    let started = std::time::Instant::now();
    ActivityWriter::begin(&project, "test", Some("a")).finish();
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "finish blocked {:?} on the heartbeat join",
        started.elapsed()
    );
}
