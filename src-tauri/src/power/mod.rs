//! Keeping the machine reachable while the app is running.
//!
//! On 2026-07-28 three Feishu messages were lost because the Mac entered idle
//! sleep at 22:33: the Feishu websocket is a push channel, so events that arrive
//! while the host is asleep are never delivered and never replayed. No amount of
//! reconnect logic recovers a message the server already tried to push, which
//! makes holding a power assertion the only actual fix.
//!
//! The assertion is `PreventUserIdleSystemSleep`: the display may still sleep and
//! the user may still close the lid or sleep the machine explicitly — only the
//! *idle* timer is suppressed. Unlike shelling out to `caffeinate`, the assertion
//! is owned by this process and released by the kernel if it dies, so it can
//! never outlive the app.

use std::sync::Mutex;

use tracing::{info, warn};

#[cfg(target_os = "macos")]
mod imp;

#[cfg(not(target_os = "macos"))]
mod imp {
    /// Non-macOS placeholder: there is no equivalent assertion to hold.
    pub(super) type AssertionId = ();

    pub(super) fn create(_name: &str) -> Result<AssertionId, String> {
        Err("prevent-sleep is only implemented on macOS".to_string())
    }

    pub(super) fn release(_id: AssertionId) {}
}

/// Human-readable label shown by `pmset -g assertions`.
const ASSERTION_NAME: &str = "CC Remote Seamless: staying reachable for IM messages";

/// The process-wide prevent-sleep assertion, if currently held.
static ASSERTION: Mutex<Option<imp::AssertionId>> = Mutex::new(None);

/// Acquire or release the prevent-sleep assertion.
///
/// Idempotent: enabling while already held (or disabling while not held) is a
/// no-op, so callers may drive this straight from a settings toggle.
pub fn set_enabled(enabled: bool) {
    let mut held = ASSERTION.lock().unwrap();
    match (enabled, held.take()) {
        (true, Some(existing)) => {
            // Already holding one; keep it.
            *held = Some(existing);
        }
        (true, None) => match imp::create(ASSERTION_NAME) {
            Ok(id) => {
                *held = Some(id);
                info!("Prevent-sleep assertion acquired: the machine will not idle-sleep");
            }
            Err(e) => warn!("Failed to acquire prevent-sleep assertion: {}", e),
        },
        (false, Some(existing)) => {
            imp::release(existing);
            info!("Prevent-sleep assertion released: the machine may idle-sleep again");
        }
        (false, None) => {}
    }
}

/// Whether the assertion is currently held.
pub fn is_enabled() -> bool {
    ASSERTION.lock().unwrap().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Acquire/release is process-wide state, so this is one serial test rather
    /// than several that would race each other.
    #[test]
    fn toggling_is_idempotent_and_reversible() {
        // Arrange — start from a known state.
        set_enabled(false);
        assert!(!is_enabled());

        // Act / Assert — acquiring twice still leaves exactly one assertion.
        set_enabled(true);
        let acquired = is_enabled();
        set_enabled(true);
        assert_eq!(is_enabled(), acquired, "second enable changed the state");

        // Act / Assert — releasing twice is safe.
        set_enabled(false);
        assert!(!is_enabled());
        set_enabled(false);
        assert!(!is_enabled());
    }
}
