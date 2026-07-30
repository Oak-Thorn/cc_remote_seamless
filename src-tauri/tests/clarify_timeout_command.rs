//! The settings window reads back the timeout the hook server will actually
//! wait, not the raw number that was typed — otherwise the UI could show 30s
//! while requests wait 590s, and the user would think the Agent had hung.

use cc_remote_seamless_lib::{clarify_timeout, commands};

// Both cases live in one test fn because they mutate the process-wide
// clarify_timeout::SECS atomic; as separate #[tokio::test] fns they can run
// concurrently on different threads and interleave their set/assert pairs,
// producing flaky mismatches (e.g. left: 590, right: 240).
#[tokio::test]
async fn get_clarify_timeout_reports_the_effective_and_clamped_values() {
    clarify_timeout::set_secs(240);
    assert_eq!(commands::get_clarify_timeout().await.unwrap(), 240);

    // 越界值由后端钳制；命令必须回报钳制后的秒数
    clarify_timeout::set_secs(10_000);
    assert_eq!(
        commands::get_clarify_timeout().await.unwrap(),
        clarify_timeout::MAX_SECS
    );

    clarify_timeout::set_secs(clarify_timeout::DEFAULT_SECS);
}
