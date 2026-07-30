//! How long a clarification request waits for a human.
//!
//! Mirrors the process-wide flag pattern used by `auto_approve` and `logging`:
//! initialised from `config.toml` at startup, driven by the settings window at
//! runtime, and read per request so a change takes effect without a restart.

use std::sync::atomic::{AtomicU64, Ordering};

/// Shortest allowed wait. Anything less and a user cannot realistically reach
/// their phone before the default fires.
pub const MIN_SECS: u64 = 30;

/// Longest allowed wait, bounded by the `timeout: 600` we install on Claude
/// Code's PermissionRequest/Elicitation hooks: past that CC drops the
/// connection and our waiting is wasted.
pub const MAX_SECS: u64 = 590;

/// Default wait: ~10 minutes, i.e. as long as the hook ceiling permits.
pub const DEFAULT_SECS: u64 = 590;

static SECS: AtomicU64 = AtomicU64::new(DEFAULT_SECS);

/// Bring `secs` into the allowed range. A 0 or 1 second timeout would make
/// every request auto-answer before anyone could reach their phone.
pub fn clamp_secs(secs: u64) -> u64 {
    secs.clamp(MIN_SECS, MAX_SECS)
}

/// Set the wait, clamped into `MIN_SECS..=MAX_SECS`.
pub fn set_secs(secs: u64) {
    SECS.store(clamp_secs(secs), Ordering::Relaxed);
}

/// The current wait in seconds.
pub fn secs() -> u64 {
    SECS.load(Ordering::Relaxed)
}

/// The current wait as a `Duration`, for `tokio::time::timeout`.
pub fn duration() -> std::time::Duration {
    std::time::Duration::from_secs(secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_ten_minutes_within_the_hook_ceiling() {
        // 590 < CC hook 的 timeout=600：超过就等于白等
        assert_eq!(DEFAULT_SECS, 590);
        assert_eq!(MAX_SECS, 590);
        assert_eq!(MIN_SECS, 30);
        assert!(DEFAULT_SECS <= MAX_SECS && DEFAULT_SECS >= MIN_SECS);
    }

    #[test]
    fn clamp_keeps_an_in_range_value() {
        assert_eq!(clamp_secs(120), 120);
        assert_eq!(clamp_secs(MIN_SECS), MIN_SECS);
        assert_eq!(clamp_secs(MAX_SECS), MAX_SECS);
    }

    #[test]
    fn clamp_caps_a_value_above_the_ceiling() {
        assert_eq!(clamp_secs(9_999), MAX_SECS);
    }

    #[test]
    fn clamp_raises_a_value_below_the_floor() {
        // 0 也必须变成 MIN_SECS：把超时设成 0 等于立刻自动放行
        assert_eq!(clamp_secs(0), MIN_SECS);
        assert_eq!(clamp_secs(1), MIN_SECS);
    }

    #[test]
    fn set_then_read_round_trips() {
        // 唯一触碰全局状态的测试。其余用 clamp_secs 断言，避免同进程内的
        // 并行测试互相覆盖这个 static。
        set_secs(120);
        assert_eq!(secs(), 120);
        assert_eq!(duration(), std::time::Duration::from_secs(120));
        set_secs(DEFAULT_SECS);
    }
}
