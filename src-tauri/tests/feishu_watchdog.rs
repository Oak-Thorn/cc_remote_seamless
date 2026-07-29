//! End-to-end watchdog behaviour against a stub sidecar.
//!
//! The 2026-07-28 message loss happened because nothing noticed a dead inbound
//! websocket: the process stayed alive and outbound sends kept succeeding. These
//! tests drive the real `FeishuPlatform` against stub sidecars that reproduce
//! both the healthy and the silently-dead cases.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use cc_remote_seamless_lib::platform::feishu::FeishuPlatform;
use cc_remote_seamless_lib::platform::IMPlatform;

/// Write an executable stub sidecar, and a file it appends to on each start so
/// the test can count how many times it was spawned.
fn write_stub(dir: &std::path::Path, body: &str) -> (String, std::path::PathBuf) {
    let marker = dir.join("starts.txt");
    let path = dir.join("stub-sidecar.sh");
    let mut f = std::fs::File::create(&path).unwrap();
    writeln!(
        f,
        "#!/bin/sh\necho start >> {}\n{}",
        marker.display(),
        body
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (path.to_string_lossy().to_string(), marker)
}

fn start_count(marker: &std::path::Path) -> usize {
    std::fs::read_to_string(marker)
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// Wait until the stub has been started at least `want` times.
///
/// `connect()` returns once the process is spawned, before the shell has run a
/// single line, so every count check must poll rather than read once.
async fn await_starts(marker: &std::path::Path, want: usize, context: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while start_count(marker) < want {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{} (saw {} of {} starts)",
            context,
            start_count(marker),
            want
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn respawns_the_sidecar_when_heartbeats_report_a_dead_websocket() {
    // Arrange — the incident shape: the process lives and heartbeats normally,
    // but every heartbeat says the inbound websocket is gone.
    let dir = tempfile::tempdir().unwrap();
    let (stub, marker) = write_stub(
        dir.path(),
        r#"echo '{"type":"connected"}'
while true; do
  echo '{"type":"heartbeat","ws_connected":false}'
  sleep 1
done"#,
    );
    let platform = Arc::new(FeishuPlatform::new("feishu-main", "cli_x", "sec_x", &stub));

    // Act
    platform.connect().await.unwrap();
    await_starts(&marker, 1, "stub sidecar never started").await;
    platform
        .clone()
        .spawn_watchdog_with_interval(Duration::from_millis(150));

    // Assert — the watchdog notices and respawns despite a live process.
    await_starts(
        &marker,
        2,
        "watchdog never respawned a sidecar with a dead websocket",
    )
    .await;

    platform.disconnect().await;
}

#[tokio::test]
async fn leaves_a_healthy_sidecar_alone() {
    // Arrange — heartbeats reporting a live websocket must not trigger churn.
    let dir = tempfile::tempdir().unwrap();
    let (stub, marker) = write_stub(
        dir.path(),
        r#"echo '{"type":"connected"}'
while true; do
  echo '{"type":"heartbeat","ws_connected":true}'
  sleep 1
done"#,
    );
    let platform = Arc::new(FeishuPlatform::new("feishu-main", "cli_x", "sec_x", &stub));

    // Act
    platform.connect().await.unwrap();
    await_starts(&marker, 1, "stub sidecar never started").await;
    platform
        .clone()
        .spawn_watchdog_with_interval(Duration::from_millis(150));
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Assert
    assert_eq!(
        start_count(&marker),
        1,
        "watchdog respawned a healthy sidecar"
    );

    platform.disconnect().await;
}

#[tokio::test]
async fn respawns_the_sidecar_when_it_exits() {
    // Arrange — a sidecar that dies immediately.
    let dir = tempfile::tempdir().unwrap();
    let (stub, marker) = write_stub(dir.path(), "exit 1");
    let platform = Arc::new(FeishuPlatform::new("feishu-main", "cli_x", "sec_x", &stub));

    // Act
    platform.connect().await.unwrap();
    platform
        .clone()
        .spawn_watchdog_with_interval(Duration::from_millis(150));

    // Assert
    await_starts(&marker, 2, "watchdog never respawned a dead process").await;

    platform.disconnect().await;
}
