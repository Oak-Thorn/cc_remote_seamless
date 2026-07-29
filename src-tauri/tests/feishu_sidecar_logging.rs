//! Verifies that a Feishu sidecar's stderr diagnostics actually reach the
//! rolling log file under the configured log directory — not just the terminal.
//!
//! This is the claim that matters for the 2026-07-28 incident: the websocket
//! connect/reconnect/read-failure lines the SDK emits must be persisted, since
//! they are the only evidence the inbound channel died.
//!
//! `logging::init` installs a process-global subscriber, so this file holds
//! exactly one test.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use cc_remote_seamless_lib::logging;
use cc_remote_seamless_lib::platform::feishu::FeishuPlatform;
use cc_remote_seamless_lib::platform::IMPlatform;

/// Read the single rolling log file the appender created in `dir`.
fn read_log_file(dir: &std::path::Path) -> String {
    let entry = std::fs::read_dir(dir)
        .expect("log dir unreadable")
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("cc-remote."))
        .expect("no cc-remote.*.log file was created");
    std::fs::read_to_string(entry.path()).expect("log file unreadable")
}

#[tokio::test]
async fn sidecar_stderr_is_persisted_to_the_log_file() {
    // Arrange — a stub sidecar that writes the same shapes the lark SDK does.
    let log_dir = tempfile::tempdir().unwrap();
    let guard = logging::init(true, log_dir.path().to_path_buf());

    let stub_dir = tempfile::tempdir().unwrap();
    let stub_path = stub_dir.path().join("stub-sidecar.sh");
    let mut f = std::fs::File::create(&stub_path).unwrap();
    writeln!(
        f,
        r#"#!/bin/sh
echo "[Info] connected to wss://open.feishu.cn/x [conn_id=abc]" >&2
echo "[Error] receive message failed, err: unexpected EOF" >&2
echo "[Info] trying to reconnect: 1" >&2
echo '{{"type":"connected"}}'
sleep 5"#
    )
    .unwrap();
    std::fs::set_permissions(&stub_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let platform = FeishuPlatform::new(
        "feishu-main",
        "cli_x",
        "sec_x",
        &stub_path.to_string_lossy(),
    );

    // Act
    platform.connect().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    platform.disconnect().await;
    drop(guard); // flushes the non-blocking appender to disk

    // Assert — each severity survives the trip to the file, tagged and routed.
    let contents = read_log_file(log_dir.path());
    assert!(
        contents.contains("Feishu sidecar [feishu-main]: connected to wss://open.feishu.cn/x"),
        "INFO diagnostic missing from log file:\n{}",
        contents
    );
    assert!(
        contents.contains("ERROR")
            && contents.contains("receive message failed, err: unexpected EOF"),
        "ERROR diagnostic missing or not at error level:\n{}",
        contents
    );
    assert!(
        contents.contains("trying to reconnect: 1"),
        "reconnect diagnostic missing from log file:\n{}",
        contents
    );
    assert!(
        contents.contains("Feishu sidecar connected: feishu-main"),
        "protocol event missing from log file:\n{}",
        contents
    );
}
