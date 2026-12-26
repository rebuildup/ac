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
    // The bound must stay below HEARTBEAT to prove `finish` did not
    // wait out a full period, but thread spawn/scheduling jitter on
    // shared CI runners can add a few hundred ms — 100ms of margin
    // still discriminates a full-heartbeat wait.
    assert!(
        started.elapsed() < HEARTBEAT.saturating_sub(Duration::from_millis(100)),
        "finish blocked {:?} on the heartbeat join",
        started.elapsed()
    );
}
