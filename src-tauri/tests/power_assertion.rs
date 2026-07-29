//! Verifies the prevent-sleep assertion is real — visible to the OS power
//! manager, not just tracked in our own Option.
//!
//! This is the claim that matters: if the assertion is not actually registered,
//! the machine still idle-sleeps and messages are still lost.

#![cfg(target_os = "macos")]

use std::process::Command;

use cc_remote_seamless_lib::power;

/// Does `pmset` report an assertion owned by this process?
fn os_reports_our_assertion() -> bool {
    let pid = std::process::id();
    let output = Command::new("pmset")
        .args(["-g", "assertions"])
        .output()
        .expect("pmset unavailable");
    let listing = String::from_utf8_lossy(&output.stdout);
    listing.lines().any(|line| {
        line.contains(&format!("pid {}(", pid)) && line.contains("PreventUserIdleSystemSleep")
    })
}

#[test]
fn the_assertion_is_registered_with_the_os_and_then_released() {
    // Arrange
    power::set_enabled(false);
    assert!(
        !os_reports_our_assertion(),
        "an assertion was already held before the test started"
    );

    // Act
    power::set_enabled(true);

    // Assert — the OS, not just our bookkeeping, must see it.
    assert!(power::is_enabled(), "assertion was not acquired");
    assert!(
        os_reports_our_assertion(),
        "pmset does not report a PreventUserIdleSystemSleep assertion for this process"
    );

    // Act
    power::set_enabled(false);

    // Assert
    assert!(!power::is_enabled());
    assert!(
        !os_reports_our_assertion(),
        "assertion survived release — the machine would never idle-sleep again"
    );
}
