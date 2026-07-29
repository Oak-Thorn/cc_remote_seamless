//! Liveness tracking for the Feishu sidecar's inbound channel.
//!
//! Process liveness is not health: outbound sends use a separate HTTP path and
//! keep succeeding while the inbound websocket is dead, which is exactly how the
//! 2026-07-28 message loss went unnoticed. The sidecar therefore reports its
//! websocket state on a heartbeat, and this module decides when that report has
//! gone stale enough to warrant a respawn.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long to tolerate silence from the sidecar before treating it as dead.
/// The sidecar heartbeats every 20s; three missed ticks allows for scheduler
/// jitter and the machine waking from sleep without spurious respawns.
pub(super) const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(70);

/// Why the inbound channel is considered unhealthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unhealthy {
    /// No heartbeat has ever arrived, or the last one is older than the timeout.
    HeartbeatStale,
    /// The sidecar is alive and reporting, but says its websocket is down.
    WebsocketDown,
}

/// Sidecar-reported health, as of the last heartbeat.
#[derive(Debug)]
pub(super) struct SidecarHealth {
    inner: Mutex<State>,
}

#[derive(Debug)]
struct State {
    last_heartbeat: Option<Instant>,
    ws_connected: bool,
}

impl SidecarHealth {
    /// A freshly spawned sidecar: no heartbeat yet, websocket not yet up.
    pub(super) fn new() -> Self {
        Self {
            inner: Mutex::new(State {
                last_heartbeat: None,
                ws_connected: false,
            }),
        }
    }

    /// Record a heartbeat. `ws_connected` is the sidecar's own view of its
    /// inbound websocket.
    pub(super) fn record_heartbeat(&self, ws_connected: bool, now: Instant) {
        let mut state = self.inner.lock().unwrap();
        state.last_heartbeat = Some(now);
        state.ws_connected = ws_connected;
    }

    /// Note that the websocket came up, without waiting for the next heartbeat.
    /// Lets a `connected` protocol event clear the initial unhealthy state.
    pub(super) fn record_connected(&self, now: Instant) {
        self.record_heartbeat(true, now);
    }

    /// Forget everything the previous sidecar process reported. Called on
    /// respawn so a stale "healthy" verdict cannot outlive the process it
    /// described.
    pub(super) fn reset(&self) {
        let mut state = self.inner.lock().unwrap();
        state.last_heartbeat = None;
        state.ws_connected = false;
    }

    /// The reason this sidecar is unhealthy, or `None` if it is fine.
    pub(super) fn diagnose(&self, now: Instant) -> Option<Unhealthy> {
        let state = self.inner.lock().unwrap();
        match state.last_heartbeat {
            None => Some(Unhealthy::HeartbeatStale),
            Some(last) if now.saturating_duration_since(last) > HEARTBEAT_TIMEOUT => {
                Some(Unhealthy::HeartbeatStale)
            }
            Some(_) if !state.ws_connected => Some(Unhealthy::WebsocketDown),
            Some(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_sidecar_is_unhealthy_until_it_reports() {
        // Arrange
        let health = SidecarHealth::new();

        // Act / Assert — no heartbeat yet means nothing is proven.
        assert_eq!(health.diagnose(Instant::now()), Some(Unhealthy::HeartbeatStale));
    }

    #[test]
    fn a_recent_heartbeat_with_a_live_websocket_is_healthy() {
        // Arrange
        let health = SidecarHealth::new();
        let now = Instant::now();

        // Act
        health.record_heartbeat(true, now);

        // Assert
        assert_eq!(health.diagnose(now + Duration::from_secs(20)), None);
    }

    #[test]
    fn a_recent_heartbeat_reporting_a_dead_websocket_is_unhealthy() {
        // Arrange — the incident case: the process is alive and talking, but its
        // inbound channel is gone, so messages silently vanish.
        let health = SidecarHealth::new();
        let now = Instant::now();

        // Act
        health.record_heartbeat(false, now);

        // Assert
        assert_eq!(
            health.diagnose(now + Duration::from_secs(1)),
            Some(Unhealthy::WebsocketDown)
        );
    }

    #[test]
    fn heartbeats_going_silent_is_unhealthy_even_if_the_last_one_was_good() {
        // Arrange
        let health = SidecarHealth::new();
        let now = Instant::now();
        health.record_heartbeat(true, now);

        // Act / Assert — just inside the window is still fine.
        assert_eq!(health.diagnose(now + HEARTBEAT_TIMEOUT), None);

        // Act / Assert — past it, the sidecar is presumed dead.
        assert_eq!(
            health.diagnose(now + HEARTBEAT_TIMEOUT + Duration::from_secs(1)),
            Some(Unhealthy::HeartbeatStale)
        );
    }

    #[test]
    fn a_connected_event_clears_the_initial_unhealthy_state() {
        // Arrange — `connected` arrives well before the first heartbeat tick, so
        // the watchdog must not respawn a sidecar that just came up.
        let health = SidecarHealth::new();
        let now = Instant::now();

        // Act
        health.record_connected(now);

        // Assert
        assert_eq!(health.diagnose(now + Duration::from_secs(1)), None);
    }

    #[test]
    fn reset_discards_the_previous_processs_verdict() {
        // Arrange — without this, a respawned sidecar would inherit "healthy"
        // and the watchdog would never notice it failed to come up.
        let health = SidecarHealth::new();
        let now = Instant::now();
        health.record_heartbeat(true, now);

        // Act
        health.reset();

        // Assert
        assert_eq!(health.diagnose(now), Some(Unhealthy::HeartbeatStale));
    }
}
