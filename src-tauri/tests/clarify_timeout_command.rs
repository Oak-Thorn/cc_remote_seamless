//! The settings window reads back the timeout the hook server will actually
//! wait, not the raw number that was typed — otherwise the UI could show 30s
//! while requests wait 590s, and the user would think the Agent had hung.

use cc_remote_seamless_lib::{clarify_timeout, commands};

#[tokio::test]
async fn get_clarify_timeout_reports_the_effective_wait() {
    clarify_timeout::set_secs(240);
    assert_eq!(commands::get_clarify_timeout().await.unwrap(), 240);
    clarify_timeout::set_secs(clarify_timeout::DEFAULT_SECS);
}

#[tokio::test]
async fn get_clarify_timeout_reports_the_clamped_value() {
    // 越界值由后端钳制；命令必须回报钳制后的秒数
    clarify_timeout::set_secs(10_000);
    assert_eq!(
        commands::get_clarify_timeout().await.unwrap(),
        clarify_timeout::MAX_SECS
    );
    clarify_timeout::set_secs(clarify_timeout::DEFAULT_SECS);
}
