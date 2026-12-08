use crate::agent::{AgentConnector, AgentEvent, EventSender, SessionInfo, SessionState};
use crate::hook::server::HookEvent;
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};
use tracing::info;

struct PiSession {
    session_id: String,
    state: SessionState,
    working_dir: Option<String>,
    pid: Option<i32>,
    inject_port: Option<u16>,
}

pub struct PiConnector {
    sessions: RwLock<HashMap<String, PiSession>>,
    event_senders: Mutex<Vec<EventSender>>,
}

impl PiConnector {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            event_senders: Mutex::new(vec![]),
        }
    }

    pub fn handle_hook_event(&self, event: HookEvent) {
        match event {
            HookEvent::PiSessionStart { session_id, cwd, pid, inject_port } => {
                self.upsert(&session_id, SessionState::Idle, cwd, pid, inject_port);
            }
            HookEvent::PiSessionEnd { session_id } => {
                self.sessions.write().unwrap().remove(&session_id);
                self.emit(AgentEvent::StateChange { session_id, state: SessionState::Idle });
            }
            HookEvent::PiInput { session_id, cwd, .. } => {
                // Mirrors claude_code's PromptSubmit: submitting a prompt only
                // moves the session to Busy.
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            HookEvent::PiPreToolUse { session_id, cwd, .. } => {
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            HookEvent::PiPostToolUse { session_id, cwd, .. } => {
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            HookEvent::PiPermissionRequest { session_id, tool, input, cwd, .. } => {
                // Mirror the claude_code path: skip WaitingPermission (and its
                // sound) when the auto-approve toggle will resolve this request
                // immediately in the lib.rs hook loop. Tools that require user
                // input are never auto-approved, so they still wait here.
                let will_auto_approve = crate::auto_approve::is_enabled()
                    && !crate::auto_approve::requires_user_input(&tool);
                if !will_auto_approve {
                    self.upsert(&session_id, SessionState::WaitingPermission, cwd, None, None);
                }
                self.emit(AgentEvent::PermissionRequest { session_id, tool, input });
            }
            HookEvent::PiStop { session_id, cwd, .. } => {
                self.upsert(&session_id, SessionState::Idle, cwd, None, None);
            }
            HookEvent::PiAgentStart { session_id, cwd } => {
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            HookEvent::PiPreCompact { session_id, cwd } => {
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            HookEvent::PiPostCompact { session_id, cwd } => {
                self.upsert(&session_id, SessionState::Busy, cwd, None, None);
            }
            _ => {}
        }
    }

    fn upsert(&self, session_id: &str, state: SessionState, cwd: Option<String>, pid: Option<i32>, inject_port: Option<u16>) {
        let mut sessions = self.sessions.write().unwrap();
        let prev = sessions.get(session_id).map(|s| s.state.clone());
        let entry = sessions.entry(session_id.to_string()).or_insert_with(|| PiSession {
            session_id: session_id.to_string(),
            state: state.clone(),
            working_dir: cwd.clone(),
            pid,
            inject_port,
        });
        if cwd.is_some() {
            entry.working_dir = cwd;
        }
        if pid.is_some() {
            entry.pid = pid;
        }
        if inject_port.is_some() {
            entry.inject_port = inject_port;
        }
        entry.state = state.clone();
        drop(sessions);

        if prev.as_ref() != Some(&state) {
            self.emit(AgentEvent::StateChange { session_id: session_id.to_string(), state });
        }
    }

    pub fn discover_existing_sessions(&self) {
        let home = match std::env::var("HOME") {
            Ok(h) => h,
            Err(_) => return,
        };
        let registry_dir = std::path::Path::new(&home).join(".cc-remote").join("pi-sessions");
        let entries = match std::fs::read_dir(&registry_dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(_) => continue,
            };
            let info: serde_json::Value = match serde_json::from_str(&content) {
                Ok(v) => v,
                Err(_) => { let _ = std::fs::remove_file(&path); continue; }
            };
            let session_id = info.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let pid = info.get("pid").and_then(|v| v.as_i64()).map(|p| p as i32);
            // Require the pid to actually be a live `pi` process, not merely
            // alive: a long-lived pi-web `next-server` that loaded this
            // extension days ago (or a recycled pid) would otherwise be counted
            // as an open session forever.
            let alive = pid.map(|p| p > 0 && is_pi_process(p)).unwrap_or(false);
            if !alive || session_id.is_empty() {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let cwd = info.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
            let inject_port = info.get("inject_port").and_then(|v| v.as_u64()).map(|p| p as u16);
            info!("Discovered existing Pi session: {} (pid={:?}, cwd={:?})", session_id, pid, cwd);
            self.upsert(&session_id, SessionState::Idle, cwd, pid, inject_port);
        }
    }

    pub fn reap_stale(&self) {
        // Reap a session once its pid is no longer a live `pi` process. We do
        // not use an idle timeout (that wrongly dropped quiet-but-alive real
        // sessions and replayed the finish sound). Checking for a live *pi*
        // process — rather than any live pid — also drops entries whose pid was
        // recycled or that belong to a non-CLI process (e.g. a pi-web server).
        let stale: Vec<String> = {
            let sessions = self.sessions.read().unwrap();
            sessions.iter()
                .filter(|(_, s)| s.pid.map(|p| !is_pi_process(p)).unwrap_or(false))
                .map(|(id, _)| id.clone())
                .collect()
        };
        for id in stale {
            self.sessions.write().unwrap().remove(&id);
            info!("Pi session {} stale, removed", id);
            self.emit(AgentEvent::StateChange { session_id: id, state: SessionState::Idle });
        }
    }

    fn emit(&self, event: AgentEvent) {
        let senders = self.event_senders.lock().unwrap();
        for tx in senders.iter() {
            let _ = tx.send(event.clone());
        }
    }
}

#[async_trait::async_trait]
impl AgentConnector for PiConnector {
    fn id(&self) -> &str {
        "pi"
    }

    async fn discover_sessions(&self) -> Vec<SessionInfo> {
        let mut result: Vec<SessionInfo> = self.sessions.read().unwrap().values().map(|s| SessionInfo {
            id: s.session_id.clone(),
            agent: "pi".to_string(),
            state: s.state.clone(),
            working_dir: s.working_dir.clone(),
            index: crate::agent::index::index_for(&s.session_id),
        }).collect();
        result.sort_unstable_by_key(|s| s.index);
        result
    }

    async fn inject_input(&self, session_id: &str, text: &str) -> Result<(), String> {
        tracing::info!("Inject to pi (app->agent): session={} text_len={}", session_id, text.len());
        let (port, pid) = {
            let sessions = self.sessions.read().unwrap();
            let s = sessions.get(session_id)
                .ok_or_else(|| format!("pi session {} not found", session_id))?;
            (s.inject_port, s.pid)
        };
        if let Some(p) = port {
            match inject_via_http(p, text).await {
                Ok(()) => return Ok(()),
                Err(e) => tracing::warn!("pi http inject failed (port={}): {}, falling back to TTY", p, e),
            }
        }
        let pid = pid.ok_or_else(|| format!("pi session {} has no pid for fallback", session_id))?;
        inject_via_tty(pid, text).await
    }

    fn subscribe(&self, sender: EventSender) {
        self.event_senders.lock().unwrap().push(sender);
    }

    fn rediscover(&self) {
        self.discover_existing_sessions();
    }
}

/// True when `pid` is alive *and* is actually a `pi` process. This guards the
/// session list against pid reuse and against unrelated long-lived processes
/// that once loaded the cc-remote extension (e.g. a pi-web `next-server` that
/// registered a session and never exits) being reported as open pi sessions.
fn is_pi_process(pid: i32) -> bool {
    if !process_alive(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        match std::process::Command::new("ps")
            .args(["-o", "comm=", "-p", &pid.to_string()])
            .output()
        {
            Ok(o) if o.status.success() => {
                let comm = String::from_utf8_lossy(&o.stdout);
                let first = comm.trim().split_whitespace().next().unwrap_or("");
                let base = std::path::Path::new(first)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(first);
                base == "pi"
            }
            // If ps can't tell us, don't wrongly drop a session we know is alive.
            _ => true,
        }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn process_alive(pid: i32) -> bool {
    #[cfg(unix)]
    { unsafe { libc::kill(pid, 0) == 0 } }
    #[cfg(windows)]
    {
        use std::process::Command;
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid), "/NH"])
            .output()
            .map(|o| !String::from_utf8_lossy(&o.stdout).contains("No tasks"))
            .unwrap_or(false)
    }
}

async fn inject_via_http(port: u16, text: &str) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{}/inject", port);
    let body = serde_json::json!({ "text": text }).to_string();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("client build: {}", e))?;
    let res = client.post(&url)
        .header("content-type", "application/json")
        .body(body)
        .send().await
        .map_err(|e| format!("post failed: {}", e))?;
    if !res.status().is_success() {
        return Err(format!("inject status {}", res.status()));
    }
    info!("Injected to pi via http port={}", port);
    Ok(())
}

async fn inject_via_tty(pid: i32, text: &str) -> Result<(), String> {
    let tty_output = tokio::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "tty="])
        .output()
        .await
        .map_err(|e| format!("ps failed: {}", e))?;
    let tty_name = String::from_utf8_lossy(&tty_output.stdout).trim().to_string();
    if tty_name.is_empty() || tty_name == "??" {
        return Err(format!("cannot find TTY for pi (pid={})", pid));
    }
    let tty_path = format!("/dev/{}", tty_name);

    let terminal_app = detect_terminal_app(pid).await;
    let escaped_text = text.replace('\\', "\\\\").replace('"', "\\\"");

    let script = match terminal_app.as_str() {
        "iTerm2" | "iTerm" => format!(
            r#"
tell application "iTerm2"
    repeat with w in windows
        repeat with t in tabs of w
            repeat with s in sessions of t
                if tty of s is "{tty}" then
                    tell s to write text "{text}"
                    return "ok"
                end if
            end repeat
        end repeat
    end repeat
end tell
return "not_found"
"#,
            tty = tty_path, text = escaped_text,
        ),
        _ => format!(
            r#"
set the clipboard to "{text}"
tell application "Terminal"
    set found to false
    repeat with w in windows
        repeat with t in tabs of w
            if tty of t is "{tty}" then
                set selected of t to true
                set frontmost of w to true
                set found to true
                exit repeat
            end if
        end repeat
        if found then exit repeat
    end repeat
    if not found then return "not_found"
    activate
end tell
delay 0.15
tell application "System Events"
    tell process "Terminal"
        keystroke "v" using command down
        delay 0.1
        keystroke return
    end tell
end tell
return "ok"
"#,
            tty = tty_path, text = escaped_text,
        ),
    };

    let output = tokio::process::Command::new("osascript")
        .args(["-e", &script])
        .output()
        .await
        .map_err(|e| format!("osascript failed: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("AppleScript inject failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout == "not_found" {
        return Err(format!("TTY {} not found in {} tabs", tty_path, terminal_app));
    }

    info!("Injected input to pi session pid={} via {}", pid, terminal_app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn pi_stop_transitions_busy_to_idle() {
        let connector = PiConnector::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        connector.subscribe(tx);

        // Start session and make it busy
        connector.handle_hook_event(HookEvent::PiSessionStart {
            session_id: "s1".into(), cwd: Some("/tmp".into()), pid: Some(1234), inject_port: None,
        });
        connector.handle_hook_event(HookEvent::PiInput {
            session_id: "s1".into(), text: "hello".into(), cwd: None,
        });

        // Drain events so far
        while rx.try_recv().is_ok() {}

        // Send PiStop — should transition to Idle
        connector.handle_hook_event(HookEvent::PiStop {
            session_id: "s1".into(), cwd: None, response: None,
        });

        let event = rx.try_recv().expect("should emit StateChange to Idle");
        match event {
            AgentEvent::StateChange { session_id, state } => {
                assert_eq!(session_id, "s1");
                assert_eq!(state, SessionState::Idle);
            }
            _ => panic!("expected StateChange, got {:?}", event),
        }
    }

    #[test]
    fn discovered_sessions_are_sorted_by_index() {
        // 序号先分配好，且与 HashMap 无关：交给 discover_sessions 现场分配的话序号
        // 天然跟遍历顺序一致，删掉排序也照样升序。
        let ids = ["pi-sort-d", "pi-sort-a", "pi-sort-c", "pi-sort-e", "pi-sort-b"];
        for id in ids {
            crate::agent::index::index_for(id);
        }

        let connector = PiConnector::new();
        for id in ids {
            connector.handle_hook_event(HookEvent::PiSessionStart {
                session_id: id.into(), cwd: None, pid: None, inject_port: None,
            });
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        let sessions = rt.block_on(connector.discover_sessions());

        // index_for 按调用顺序递增，所以 ids 本身就是期望的序号升序。
        let got: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            got, ids,
            "discover_sessions must return index-ascending; indices were {:?}",
            sessions.iter().map(|s| s.index).collect::<Vec<_>>(),
        );
    }
}

async fn detect_terminal_app(pid: i32) -> String {
    let mut current = pid;
    for _ in 0..10 {
        let output = tokio::process::Command::new("ps")
            .args(["-p", &current.to_string(), "-o", "ppid=,comm="])
            .output()
            .await;
        let output = match output {
            Ok(o) => o,
            Err(_) => break,
        };
        let line = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let parts: Vec<&str> = line.splitn(2, char::is_whitespace).collect();
        if parts.len() < 2 { break; }
        let ppid: i32 = match parts[0].trim().parse() {
            Ok(p) => p,
            Err(_) => break,
        };
        let comm = parts[1].trim();
        if comm.contains("iTerm") { return "iTerm2".to_string(); }
        if comm.contains("Terminal") { return "Terminal".to_string(); }
        if comm.contains("Alacritty") { return "Alacritty".to_string(); }
        if comm.contains("kitty") { return "kitty".to_string(); }
        if ppid <= 1 { break; }
        current = ppid;
    }
    "Terminal".to_string()
}
