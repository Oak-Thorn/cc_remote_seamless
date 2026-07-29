use crate::platform::{IMMessage, IMPlatform, MessageSender};
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, error, info, warn};

mod health;

use health::{SidecarHealth, Unhealthy};

/// How often the watchdog checks inbound health. Shorter than
/// [`health::HEARTBEAT_TIMEOUT`] so a stale sidecar is caught within roughly one
/// extra interval rather than a whole timeout window later.
const WATCHDOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Severity of a line the sidecar wrote to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidecarLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// Split a sidecar stderr line into its level and message body.
///
/// The Go side emits `[Level] message`. Anything without a recognized leading
/// marker (a runtime panic, say) is surfaced as a warning rather than dropped.
fn classify_sidecar_log(line: &str) -> (SidecarLogLevel, &str) {
    const PREFIXES: [(&str, SidecarLogLevel); 4] = [
        ("[Debug] ", SidecarLogLevel::Debug),
        ("[Info] ", SidecarLogLevel::Info),
        ("[Warn] ", SidecarLogLevel::Warn),
        ("[Error] ", SidecarLogLevel::Error),
    ];
    for (prefix, level) in PREFIXES {
        if let Some(body) = line.strip_prefix(prefix) {
            return (level, body);
        }
    }
    (SidecarLogLevel::Warn, line)
}

#[derive(Debug, Serialize)]
struct SidecarCommand {
    #[serde(rename = "type")]
    cmd_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    app_secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    card: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct SidecarEvent {
    #[serde(rename = "type")]
    event_type: String,
    chat_id: Option<String>,
    text: Option<String>,
    sender: Option<String>,
    #[allow(dead_code)]
    message_id: Option<String>,
    reason: Option<String>,
    message: Option<String>,
    ws_connected: Option<bool>,
}
pub struct FeishuPlatform {
    id: String,
    app_id: String,
    app_secret: String,
    sidecar_path: String,
    stdin_tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    child: Mutex<Option<Child>>,
    message_senders: Mutex<Vec<MessageSender>>,
    // Serializes (re)connect attempts so concurrent sends never spawn
    // duplicate sidecar processes.
    reconnect_lock: AsyncMutex<()>,
    // Sidecar-reported liveness of the inbound websocket. Shared with the
    // stdout reader task, which updates it from heartbeat events.
    health: Arc<SidecarHealth>,
}

impl FeishuPlatform {
    pub fn new(id: &str, app_id: &str, app_secret: &str, sidecar_path: &str) -> Self {
        Self {
            id: id.to_string(),
            app_id: app_id.to_string(),
            app_secret: app_secret.to_string(),
            sidecar_path: sidecar_path.to_string(),
            stdin_tx: Mutex::new(None),
            child: Mutex::new(None),
            message_senders: Mutex::new(vec![]),
            reconnect_lock: AsyncMutex::new(()),
            health: Arc::new(SidecarHealth::new()),
        }
    }

    fn send_command(&self, cmd: SidecarCommand) -> Result<(), String> {
        let guard = self.stdin_tx.lock().unwrap();
        let tx = guard.as_ref().ok_or("sidecar not running")?;
        let mut line = serde_json::to_string(&cmd).map_err(|e| e.to_string())?;
        line.push('\n');
        tx.send(line).map_err(|e| e.to_string())
    }
    /// True when the sidecar process is running with an open stdin pipe. This is
    /// necessary but NOT sufficient for health — see [`Self::inbound_health`].
    fn process_alive(&self) -> bool {
        let tx_open = self
            .stdin_tx
            .lock()
            .unwrap()
            .as_ref()
            .map(|tx| !tx.is_closed())
            .unwrap_or(false);
        if !tx_open {
            return false;
        }
        let mut guard = self.child.lock().unwrap();
        match guard.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Why the inbound channel is unusable, or `None` if it is fine.
    ///
    /// Checked separately from [`Self::process_alive`] because the two failures
    /// need different responses: a dead process blocks outbound sends too, while
    /// a dead websocket only silences inbound and must be found by polling.
    fn inbound_health(&self) -> Option<Unhealthy> {
        if !self.process_alive() {
            return Some(Unhealthy::HeartbeatStale);
        }
        self.health.diagnose(Instant::now())
    }

    /// Ensure the sidecar process is up, respawning if it died. Deliberately
    /// does not consider websocket health: an outbound send goes over HTTP and
    /// must not be blocked (or delayed by a respawn) by a dead inbound channel.
    async fn ensure_connected(&self) -> Result<(), String> {
        if self.process_alive() {
            return Ok(());
        }
        let _lock = self.reconnect_lock.lock().await;
        // Re-check under the lock: another task may have just reconnected.
        if self.process_alive() {
            return Ok(());
        }
        warn!("Feishu sidecar process gone, respawning: {}", self.id);
        self.spawn_sidecar()
    }

    /// Send a command, reconnecting once and retrying if the pipe is broken.
    async fn dispatch<F>(&self, build: F) -> Result<(), String>
    where
        F: Fn() -> SidecarCommand,
    {
        self.ensure_connected().await?;
        if let Err(e) = self.send_command(build()) {
            warn!("Feishu send failed ({}); reconnecting and retrying once", e);
            {
                let _lock = self.reconnect_lock.lock().await;
                self.spawn_sidecar()?;
            }
            return self.send_command(build());
        }
        Ok(())
    }
    /// Spawn (or respawn) the sidecar process and wire up its I/O tasks.
    fn spawn_sidecar(&self) -> Result<(), String> {
        // A new process has proven nothing yet; discard the old one's verdict so
        // a stale "healthy" cannot carry over across a respawn.
        self.health.reset();

        // Tear down any stale child/pipe first to avoid orphaned processes.
        if let Some(mut old) = self.child.lock().unwrap().take() {
            let _ = old.start_kill();
        }
        *self.stdin_tx.lock().unwrap() = None;

        let mut child = Command::new(&self.sidecar_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn sidecar failed: {}", e))?;

        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });

        // Forward the sidecar's own diagnostics (websocket connect, reconnect
        // attempts, read failures) into the app log. Without this the inbound
        // channel can die silently: outbound sends use a separate HTTP path and
        // keep succeeding.
        let stderr_platform_id = self.id.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let (level, body) = classify_sidecar_log(&line);
                match level {
                    SidecarLogLevel::Debug => {
                        debug!("Feishu sidecar [{}]: {}", stderr_platform_id, body)
                    }
                    SidecarLogLevel::Info => {
                        info!("Feishu sidecar [{}]: {}", stderr_platform_id, body)
                    }
                    SidecarLogLevel::Warn => {
                        warn!("Feishu sidecar [{}]: {}", stderr_platform_id, body)
                    }
                    SidecarLogLevel::Error => {
                        error!("Feishu sidecar [{}]: {}", stderr_platform_id, body)
                    }
                }
            }
        });

        let senders = self.message_senders.lock().unwrap().clone();
        let platform_id = self.id.clone();
        let health = self.health.clone();
        tokio::spawn(async move {
            let reader = BufReader::new(stdout);
            let mut lines = reader.lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let event = match serde_json::from_str::<SidecarEvent>(&line) {
                    Ok(event) => event,
                    Err(e) => {
                        // Never drop unparseable output: it is the only trace of
                        // a sidecar writing something unexpected to stdout.
                        warn!(
                            "Feishu sidecar [{}] unparseable stdout ({}): {}",
                            platform_id, e, line
                        );
                        continue;
                    }
                };
                match event.event_type.as_str() {
                    "connected" => {
                        info!("Feishu sidecar connected: {}", platform_id);
                        health.record_connected(Instant::now());
                    }
                    "heartbeat" => {
                        // Absent ws_connected means an older sidecar build that
                        // cannot report websocket state; treat as down so the
                        // watchdog surfaces the mismatch rather than trusting it.
                        let ws_connected = event.ws_connected.unwrap_or(false);
                        debug!(
                            "Feishu sidecar [{}] heartbeat: ws_connected={}",
                            platform_id, ws_connected
                        );
                        health.record_heartbeat(ws_connected, Instant::now());
                    }
                    "message_received" => {
                        let msg = IMMessage {
                            chat_id: event.chat_id.unwrap_or_default(),
                            text: event.text.unwrap_or_default(),
                            sender: event.sender.unwrap_or_default(),
                            platform: platform_id.clone(),
                            timestamp: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_secs(),
                        };
                        for tx in &senders {
                            let _ = tx.send(msg.clone());
                        }
                    }
                    "disconnected" => {
                        warn!(
                            "Feishu sidecar disconnected: {} reason={}",
                            platform_id,
                            event.reason.unwrap_or_default()
                        );
                    }
                    "error" => {
                        error!("Feishu sidecar error: {}", event.message.unwrap_or_default());
                    }
                    other => {
                        warn!(
                            "Feishu sidecar [{}] unknown event type: {}",
                            platform_id, other
                        );
                    }
                }
            }
            warn!("Feishu sidecar [{}] stdout closed", platform_id);
        });

        *self.child.lock().unwrap() = Some(child);
        *self.stdin_tx.lock().unwrap() = Some(stdin_tx);

        self.send_command(SidecarCommand {
            cmd_type: "connect".into(),
            app_id: Some(self.app_id.clone()),
            app_secret: Some(self.app_secret.clone()),
            chat_id: None,
            text: None,
            card: None,
        })
    }

    /// Poll inbound health and respawn the sidecar when it is dead.
    ///
    /// This is the piece that would have caught the 2026-07-28 loss: nothing
    /// else notices a dead inbound websocket, because outbound sends keep
    /// working and the process stays alive.
    pub fn spawn_watchdog(self: Arc<Self>) {
        self.spawn_watchdog_with_interval(WATCHDOG_INTERVAL);
    }

    /// [`Self::spawn_watchdog`] with an explicit poll interval, so tests need not
    /// wait out the production cadence.
    pub fn spawn_watchdog_with_interval(self: Arc<Self>, interval: std::time::Duration) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // The first tick fires immediately; skip it so a sidecar that has
            // only just been spawned is not judged before it can report.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let Some(reason) = self.inbound_health() else {
                    continue;
                };
                let _lock = self.reconnect_lock.lock().await;
                // Re-check under the lock: a send may have just respawned it.
                if self.inbound_health().is_none() {
                    continue;
                }
                warn!(
                    "Feishu sidecar [{}] inbound channel unhealthy ({:?}), respawning",
                    self.id, reason
                );
                if let Err(e) = self.spawn_sidecar() {
                    error!("Feishu sidecar [{}] respawn failed: {}", self.id, e);
                }
            }
        });
    }
}
#[async_trait::async_trait]
impl IMPlatform for FeishuPlatform {
    fn id(&self) -> &str {
        &self.id
    }

    async fn connect(&self) -> Result<(), String> {
        self.spawn_sidecar()
    }

    async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
        info!("Feishu send_text: chat_id={} text_len={}", chat_id, text.len());
        let result = self
            .dispatch(|| SidecarCommand {
                cmd_type: "send_text".into(),
                app_id: None,
                app_secret: None,
                chat_id: Some(chat_id.to_string()),
                text: Some(text.to_string()),
                card: None,
            })
            .await;
        match &result {
            Ok(()) => info!("Feishu send_text command queued successfully"),
            Err(e) => error!("Feishu send_text command failed: {}", e),
        }
        result
    }

    async fn send_card(&self, chat_id: &str, card: serde_json::Value) -> Result<(), String> {
        info!("Feishu send_card: chat_id={}", chat_id);
        self.dispatch(|| SidecarCommand {
            cmd_type: "send_card".into(),
            app_id: None,
            app_secret: None,
            chat_id: Some(chat_id.to_string()),
            text: None,
            card: Some(card.clone()),
        })
        .await
    }

    fn subscribe(&self, sender: MessageSender) {
        self.message_senders.lock().unwrap().push(sender);
    }

    async fn disconnect(&self) {
        let _ = self.send_command(SidecarCommand {
            cmd_type: "disconnect".into(),
            app_id: None,
            app_secret: None,
            chat_id: None,
            text: None,
            card: None,
        });
        *self.stdin_tx.lock().unwrap() = None;
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.start_kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_sidecar_log, FeishuPlatform, SidecarLogLevel};
    use crate::platform::IMPlatform;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn maps_each_sidecar_level_prefix_to_a_tracing_level() {
        // Arrange / Act / Assert
        let cases = [
            ("[Debug] ping success", SidecarLogLevel::Debug, "ping success"),
            ("[Info] connected to wss://x", SidecarLogLevel::Info, "connected to wss://x"),
            ("[Warn] ping failed, err: eof", SidecarLogLevel::Warn, "ping failed, err: eof"),
            ("[Error] receive message failed", SidecarLogLevel::Error, "receive message failed"),
        ];
        for (line, level, body) in cases {
            assert_eq!(classify_sidecar_log(line), (level, body), "line: {}", line);
        }
    }

    #[test]
    fn treats_unprefixed_output_as_warning_and_keeps_it_verbatim() {
        // Arrange — a Go runtime panic reaches stderr with no level prefix.
        let line = "panic: send on closed channel";

        // Act
        let (level, body) = classify_sidecar_log(line);

        // Assert
        assert_eq!(level, SidecarLogLevel::Warn);
        assert_eq!(body, line);
    }

    #[test]
    fn ignores_a_prefix_that_is_not_at_the_start() {
        // Arrange — only a leading marker is a level; a quoted one is content.
        let line = "connect failed, err: [Error] upstream";

        // Act
        let (level, body) = classify_sidecar_log(line);

        // Assert
        assert_eq!(level, SidecarLogLevel::Warn);
        assert_eq!(body, line);
    }

    /// Write an executable stub that stands in for the Go sidecar.
    fn write_stub(dir: &std::path::Path, body: &str) -> String {
        let path = dir.join("stub-sidecar.sh");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "#!/bin/sh\n{}", body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().to_string()
    }

    #[tokio::test]
    async fn delivers_inbound_messages_while_the_sidecar_also_writes_to_stderr() {
        // Arrange — a sidecar that interleaves stderr diagnostics with protocol
        // events, to prove piping stderr does not starve the stdout reader.
        let dir = tempfile::tempdir().unwrap();
        let stub = write_stub(
            dir.path(),
            r#"echo "[Info] connected to wss://example" >&2
echo '{"type":"connected"}'
echo "[Error] receive message failed, err: eof" >&2
echo '{"type":"message_received","chat_id":"oc_1","text":"hi","sender":"ou_1"}'
sleep 5"#,
        );
        let platform = FeishuPlatform::new("feishu-test", "cli_x", "sec_x", &stub);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        platform.subscribe(tx);

        // Act
        platform.connect().await.unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for the inbound message")
            .expect("channel closed");

        // Assert
        assert_eq!(received.chat_id, "oc_1");
        assert_eq!(received.text, "hi");
        assert_eq!(received.platform, "feishu-test");

        platform.disconnect().await;
    }

    #[tokio::test]
    async fn survives_non_json_stdout_and_keeps_reading() {
        // Arrange — a stray non-protocol line used to end up silently dropped.
        let dir = tempfile::tempdir().unwrap();
        let stub = write_stub(
            dir.path(),
            r#"echo 'not json at all'
echo '{"type":"message_received","chat_id":"oc_2","text":"after garbage"}'
sleep 5"#,
        );
        let platform = FeishuPlatform::new("feishu-test", "cli_x", "sec_x", &stub);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        platform.subscribe(tx);

        // Act
        platform.connect().await.unwrap();
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out: the garbage line stopped the reader")
            .expect("channel closed");

        // Assert
        assert_eq!(received.text, "after garbage");

        platform.disconnect().await;
    }
}

