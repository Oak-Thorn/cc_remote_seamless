pub mod ideas;
pub mod label;
pub mod router;
pub mod slash;
pub mod store;

use crate::agent::{AgentConnector, AgentEvent, SessionInfo};
use crate::hook::server::PermissionWaiters;
use crate::platform::IMMessage;
use router::BindingStore;
use store::MessageStore;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{info, warn};

static mut APP_START_TIME: Option<Instant> = None;

/// Characters kept at each end of a final answer pushed to IM; the middle is
/// omitted beyond `2 * FINAL_OUTPUT_KEEP_CHARS`.
const FINAL_OUTPUT_KEEP_CHARS: usize = 200;

/// How long an injected prompt stays eligible to be recognised as the source
/// of a prompt event. The event normally arrives within half a second; the
/// window only has to cover a prompt queued behind a turn that started between
/// the busy check and the injection.
const INJECTED_PROMPT_TTL: Duration = Duration::from_secs(60);

/// A prompt this app injected into a session from IM.
struct InjectedPrompt {
    text: String,
    at: Instant,
}

pub fn init_start_time() {
    unsafe { APP_START_TIME = Some(Instant::now()); }
}

fn should_play_sound() -> bool {
    unsafe {
        APP_START_TIME.map(|t| t.elapsed().as_secs() >= 5).unwrap_or(true)
    }
}

pub struct Engine {
    agents: HashMap<String, Arc<dyn AgentConnector>>,
    platforms: HashMap<String, Arc<dyn crate::platform::IMPlatform>>,
    agent_platforms: HashMap<String, Vec<String>>,
    platform_chat_ids: HashMap<String, String>,
    pub bindings: Arc<BindingStore>,
    pub messages: Arc<MessageStore>,
    pub permission_waiters: Option<PermissionWaiters>,
    pub last_binding_change: std::sync::Mutex<Option<String>>,
    /// Prompts injected from IM, keyed by session, waiting to be recognised
    /// when the agent reports them back.
    injected_prompts: std::sync::Mutex<HashMap<String, InjectedPrompt>>,
    idle_sound: String,
    permission_sound: String,
    resource_dir: Option<String>,
}

impl Engine {
    pub fn new(store_path: &str, idle_sound: String, permission_sound: String, resource_dir: Option<String>) -> Result<Self, String> {
        Ok(Self {
            agents: HashMap::new(),
            platforms: HashMap::new(),
            agent_platforms: HashMap::new(),
            platform_chat_ids: HashMap::new(),
            bindings: Arc::new(BindingStore::new()),
            messages: Arc::new(MessageStore::open(store_path)?),
            permission_waiters: None,
            last_binding_change: std::sync::Mutex::new(None),
            injected_prompts: std::sync::Mutex::new(HashMap::new()),
            idle_sound,
            permission_sound,
            resource_dir,
        })
    }

    pub fn register_agent(&mut self, agent: Arc<dyn AgentConnector>) {
        let id = agent.id().to_string();
        self.agents.insert(id, agent);
    }

    pub fn register_platform(&mut self, platform: Arc<dyn crate::platform::IMPlatform>) {
        let id = platform.id().to_string();
        self.platforms.insert(id, platform);
    }

    pub fn set_agent_platforms(&mut self, mapping: HashMap<String, Vec<String>>) {
        self.agent_platforms = mapping;
    }

    pub fn set_idle_sound(&mut self, name: String) {
        self.idle_sound = name;
    }

    pub fn set_permission_sound(&mut self, name: String) {
        self.permission_sound = name;
    }

    pub fn set_platform_chat_id(&mut self, platform_id: &str, chat_id: &str) {
        self.platform_chat_ids.insert(platform_id.to_string(), chat_id.to_string());
    }

    fn platforms_for_agent(&self, agent_id: &str) -> Vec<&str> {
        self.agent_platforms.get(agent_id)
            .map(|ids| ids.iter().map(|s| s.as_str()).collect())
            .unwrap_or_else(|| self.platforms.keys().map(|s| s.as_str()).collect())
    }

    pub fn agents_iter(&self) -> impl Iterator<Item = &Arc<dyn AgentConnector>> {
        self.agents.values()
    }

    /// Resolve a human-readable window label for a session by looking up its
    /// working dir across registered agents. Falls back to the short id alone
    /// when the session is no longer discoverable.
    async fn session_label(&self, session_id: &str) -> String {
        for agent in self.agents.values() {
            for s in agent.discover_sessions().await {
                if s.id == session_id {
                    return label::indexed_label(s.index, session_id, s.working_dir.as_deref());
                }
            }
        }
        label::window_label(session_id, None)
    }

    pub async fn forward_to_platforms(&self, agent_id: &str, session_id: &str, text: &str) {
        let platform_ids = self.platforms_for_agent(agent_id);
        let labeled = format!("[{}]\n{}", self.session_label(session_id).await, text);
        for pid in platform_ids {
            if let Some(platform) = self.platforms.get(pid) {
                if let Some(chat_id) = self.platform_chat_ids.get(pid) {
                    let binding = self.bindings.get(chat_id);
                    if binding.as_ref().map(|b| b.session_id.as_str()) == Some(session_id) {
                        tracing::info!("Forwarding to platform={} chat_id={} (app->im)", pid, chat_id);
                        if let Err(e) = platform.send_text(chat_id, &labeled).await {
                            warn!("Forward to {} failed: {}", pid, e);
                        }
                    }
                }
            }
        }
    }

    /// Forward a user prompt to IM, unless it is the echo of a prompt this app
    /// injected from IM — the user already has that message in the chat.
    pub async fn forward_user_prompt(&self, agent_id: &str, session_id: &str, text: &str) {
        if self.is_echo_of_injected_prompt(session_id, text) {
            return;
        }
        self.forward_to_platforms(agent_id, session_id, text).await;
    }

    /// Remember that `text` is being injected into `session_id` from IM, before
    /// the agent sees it. The agent's prompt event carries no origin, so this
    /// record is what lets [`Self::forward_user_prompt`] tell the echo of an
    /// IM-injected prompt from one typed in the terminal.
    pub fn remember_injected_prompt(&self, session_id: &str, text: &str) {
        let mut map = self.injected_prompts.lock().unwrap();
        map.retain(|_, injected| injected.at.elapsed() < INJECTED_PROMPT_TTL);
        map.insert(session_id.to_string(), InjectedPrompt { text: text.to_string(), at: Instant::now() });
    }

    /// Drop the record for `session_id` when the injection itself failed: no
    /// prompt event will come, and a later prompt with the same text is the
    /// user's own.
    pub fn forget_injected_prompt(&self, session_id: &str, text: &str) {
        let mut map = self.injected_prompts.lock().unwrap();
        if map.get(session_id).map(|injected| injected.text == text).unwrap_or(false) {
            map.remove(session_id);
        }
    }

    /// True when `prompt` is the agent reporting back a prompt this app
    /// injected from IM. Consumes the record on a match.
    fn is_echo_of_injected_prompt(&self, session_id: &str, prompt: &str) -> bool {
        let mut map = self.injected_prompts.lock().unwrap();
        let Some(injected) = map.get(session_id) else {
            return false;
        };
        if injected.at.elapsed() >= INJECTED_PROMPT_TTL {
            map.remove(session_id);
            return false;
        }
        // `contains`, not equality: the terminal may prepend an unsubmitted
        // draft, and Claude Code wraps a large paste in <pasted_content> tags.
        if !prompt.contains(&injected.text) {
            return false;
        }
        map.remove(session_id);
        true
    }

    /// Send a notice to every platform configured for `agent_id`, ignoring the
    /// live chat binding. Timeout notices exist so the user can see, in IM
    /// history, what got auto-approved while they were away — but the active
    /// binding drifts continuously (any session sharing the agent rebinds it
    /// on PromptSubmit/PermissionRequest/Stop/Elicitation/PiInput/etc.), so by
    /// the time a 30-590s wait elapses the binding has very likely moved on,
    /// and a session that was never bound fails the same way. Gating on the
    /// binding here would silently drop the exact notice this feature exists
    /// to guarantee. The session_label prefix still tells the user which
    /// session it refers to, so an unconditional send stays unambiguous.
    pub async fn notify_platforms_unconditionally(&self, agent_id: &str, session_id: &str, text: &str) {
        let platform_ids = self.platforms_for_agent(agent_id);
        let labeled = format!("[{}]\n{}", self.session_label(session_id).await, text);
        for pid in platform_ids {
            if let Some(platform) = self.platforms.get(pid) {
                if let Some(chat_id) = self.platform_chat_ids.get(pid) {
                    tracing::info!("Notifying platform={} chat_id={} unconditionally (app->im)", pid, chat_id);
                    if let Err(e) = platform.send_text(chat_id, &labeled).await {
                        warn!("Notify {} failed: {}", pid, e);
                    }
                }
            }
        }
    }

    pub async fn forward_card_to_platforms(&self, agent_id: &str, session_id: &str, card: serde_json::Value) {
        let platform_ids = self.platforms_for_agent(agent_id);
        for pid in platform_ids {
            if let Some(platform) = self.platforms.get(pid) {
                if let Some(chat_id) = self.platform_chat_ids.get(pid) {
                    let binding = self.bindings.get(chat_id);
                    if binding.as_ref().map(|b| b.session_id.as_str()) == Some(session_id) {
                        tracing::info!("Forwarding card to platform={} chat_id={} (app->im)", pid, chat_id);
                        if let Err(e) = platform.send_card(chat_id, card.clone()).await {
                            warn!("Forward card to {} failed: {}", pid, e);
                        }
                    }
                }
            }
        }
    }

    /// Push a main agent's final answer to IM. The desktop history and `/full`
    /// keep the full text; the pushed copy keeps only the head and tail of a
    /// long answer so it stays readable in a chat. Muted chats get nothing.
    pub async fn forward_final_output(&self, agent_id: &str, session_id: &str, text: &str) {
        let now = chrono::Utc::now().timestamp();
        self.messages.insert(session_id, "agent", text, now).ok();
        self.bindings.store_last_output_for_session(agent_id, session_id, text);
        if let Some(chat_id) = self.bindings.find_chat_for_session(agent_id, session_id) {
            if !self.bindings.is_muted(&chat_id) {
                let display_text = crate::truncate_middle(text, FINAL_OUTPUT_KEEP_CHARS);
                self.forward_to_platforms(agent_id, session_id, &display_text).await;
            }
        }
    }

    pub async fn get_sessions(&self) -> Vec<SessionInfo> {
        let mut all = vec![];
        for agent in self.agents.values() {
            all.extend(agent.discover_sessions().await);
        }
        // Each agent's discover_sessions() returns results sorted by index ascending,
        // but concatenating multiple agents' sorted lists does not maintain global order.
        // The user-visible session number (index) must be consistent across all platforms
        // (desktop widget, IM /list command, /switch command), so we sort the combined
        // list by index ascending before returning.
        all.sort_unstable_by_key(|s| s.index);
        all
    }

    pub async fn handle_im_message(&self, msg: IMMessage) {
        let timestamp = msg.timestamp as i64;

        // Slash command routing
        if msg.text.starts_with('/') {
            let waiters = self.permission_waiters.clone()
                .unwrap_or_else(|| Arc::new(tokio::sync::Mutex::new(HashMap::new())));
            let result = slash::execute(&msg.text, &msg.chat_id, &self.bindings, &self.agents, &waiters, &self.messages).await;
            match result {
                slash::SlashResult::Reply(text) => {
                    if let Some(platform) = self.platforms.get(&msg.platform) {
                        let _ = platform.send_text(&msg.chat_id, &text).await;
                    }
                    return;
                }
                slash::SlashResult::BindingChanged { reply, session_id } => {
                    if let Some(platform) = self.platforms.get(&msg.platform) {
                        let _ = platform.send_text(&msg.chat_id, &reply).await;
                    }
                    self.last_binding_change.lock().unwrap().replace(session_id);
                    return;
                }
                slash::SlashResult::Inject { text, receipt } => {
                    let binding = match self.bindings.get(&msg.chat_id) {
                        Some(b) => b,
                        None => {
                            warn!("Inject: no binding for chat_id={}", msg.chat_id);
                            if let Some(platform) = self.platforms.get(&msg.platform) {
                                let _ = platform.send_text(&msg.chat_id, "No session bound. Use /switch <id> or /radar first.").await;
                            }
                            return;
                        }
                    };
                    self.messages.insert(&binding.session_id, &msg.platform, &text, timestamp).ok();
                    // Recorded before the agent sees it: the prompt event can
                    // arrive before inject_input returns (pi answers over HTTP).
                    self.remember_injected_prompt(&binding.session_id, &text);
                    match self.agents.get(&binding.agent_id) {
                        Some(agent) => {
                            info!("Injecting to agent={} session={}", binding.agent_id, binding.session_id);
                            match agent.inject_input(&binding.session_id, &text).await {
                                Ok(_) => {
                                    if let Some(platform) = self.platforms.get(&msg.platform) {
                                        let _ = platform.send_text(&msg.chat_id, &receipt).await;
                                    }
                                }
                                Err(e) => {
                                    self.forget_injected_prompt(&binding.session_id, &text);
                                    warn!("Inject failed: {}", e);
                                    if let Some(platform) = self.platforms.get(&msg.platform) {
                                        let _ = platform.send_text(&msg.chat_id, &format!("Inject failed: {}", e)).await;
                                    }
                                }
                            }
                        }
                        None => {
                            self.forget_injected_prompt(&binding.session_id, &text);
                            warn!("Inject: agent '{}' not found in registry", binding.agent_id);
                            if let Some(platform) = self.platforms.get(&msg.platform) {
                                let _ = platform.send_text(&msg.chat_id, &format!("Agent '{}' not found", binding.agent_id)).await;
                            }
                        }
                    }
                    return;
                }
                slash::SlashResult::Noop => return,
            }
        }

        // Non-command text: ignore and hint user to use /p
        if let Some(platform) = self.platforms.get(&msg.platform) {
            let _ = platform.send_text(&msg.chat_id, "Use /p <text> to send prompt, or /help for commands").await;
        }
    }

    pub async fn handle_agent_event(&self, event: AgentEvent) {
        info!("Received agent event (agent->app): {:?}", event);
        match event {
            AgentEvent::Output { ref session_id, ref text } => {
                let now = chrono::Utc::now().timestamp();
                self.messages.insert(session_id, "agent", text, now).ok();

                let labeled = format!("[{}]\n{}", self.session_label(session_id).await, text);
                let platform_ids = self.platforms_for_agent("claude-code");
                for pid in &platform_ids {
                    if let Some(platform) = self.platforms.get(*pid) {
                        if let Some(chat_id) = self.platform_chat_ids.get(*pid) {
                            let binding = self.bindings.get(chat_id);
                            if binding.as_ref().map(|b| b.session_id.as_str()) != Some(session_id.as_str()) {
                                continue;
                            }
                            // Store the raw text so /full shows clean output;
                            // only the forwarded copy carries the sender label.
                            self.bindings.store_last_output(chat_id, text);
                            if self.bindings.is_muted(chat_id) {
                                info!("Muted, skipping forward to {}", pid);
                                continue;
                            }
                            if let Err(e) = platform.send_text(chat_id, &labeled).await {
                                warn!("Send to {} failed: {}", pid, e);
                            }
                        }
                    }
                }
            }
            AgentEvent::StateChange { ref session_id, ref state } => {
                info!("Session {} state -> {:?}", session_id, state);
                match state {
                    crate::agent::SessionState::Idle => {
                        if should_play_sound() { play_sound(&self.idle_sound, self.resource_dir.as_deref()); }
                    }
                    crate::agent::SessionState::WaitingPermission => {
                        if should_play_sound() { play_sound(&self.permission_sound, self.resource_dir.as_deref()); }
                    }
                    _ => {}
                }
            }
            AgentEvent::PermissionRequest { ref session_id, ref tool, .. } => {
                info!("Permission request: session={} tool={}", session_id, tool);
            }
        }
    }
}

fn play_sound(name: &str, resource_dir: Option<&str>) {
    let path = resolve_engine_sound_path(name, resource_dir);
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("afplay").arg(&path).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path; // suppress unused warning
        }
    });
}

fn resolve_engine_sound_path(name: &str, resource_dir: Option<&str>) -> String {
    let sound_exts = ["aiff", "mp3", "wav"];

    // User custom sounds (highest priority)
    if let Some(base) = directories::BaseDirs::new() {
        let custom_dir = base.home_dir().join(".cc-remote").join("sounds");
        for ext in &sound_exts {
            let path = custom_dir.join(format!("{}.{}", name, ext));
            if path.exists() {
                return path.to_string_lossy().to_string();
            }
        }
    }

    // Tauri resource directory (bundled sounds)
    if let Some(res_dir) = resource_dir {
        let sounds_dir = std::path::Path::new(res_dir).join("resources").join("sounds");
        for ext in &sound_exts {
            let path = sounds_dir.join(format!("{}.{}", name, ext));
            if path.exists() {
                return path.to_string_lossy().to_string();
            }
        }
    }

    // Try relative to the project root (dev mode)
    if let Ok(cargo_dir) = std::env::var("CARGO_MANIFEST_DIR") {
        let sounds_dir = std::path::Path::new(&cargo_dir)
            .join("resources")
            .join("sounds");
        for ext in &sound_exts {
            let path = sounds_dir.join(format!("{}.{}", name, ext));
            if path.exists() {
                return path.to_string_lossy().to_string();
            }
        }
    }

    // Fallback: macOS system sounds (only .aiff)
    format!("/System/Library/Sounds/{}.aiff", name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClaudeCodeConnector;
    use crate::PiConnector;
    use crate::hook::server::HookEvent;
    use crate::platform::{IMPlatform, MessageSender};
    use std::sync::Mutex as StdMutex;

    /// Minimal `IMPlatform` test double that records `send_text` calls instead
    /// of talking to a real chat backend.
    struct RecordingPlatform {
        id: String,
        sent: Arc<StdMutex<Vec<(String, String)>>>,
    }

    #[async_trait::async_trait]
    impl IMPlatform for RecordingPlatform {
        fn id(&self) -> &str {
            &self.id
        }
        async fn connect(&self) -> Result<(), String> {
            Ok(())
        }
        async fn send_text(&self, chat_id: &str, text: &str) -> Result<(), String> {
            self.sent.lock().unwrap().push((chat_id.to_string(), text.to_string()));
            Ok(())
        }
        fn subscribe(&self, _sender: MessageSender) {}
        async fn disconnect(&self) {}
    }

    #[test]
    fn get_sessions_returns_all_sessions_sorted_by_index() {
        let rt = tokio::runtime::Runtime::new().unwrap();

        rt.block_on(async {
            let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
                .expect("Engine::new failed");

            let claude_code = Arc::new(ClaudeCodeConnector::new("/tmp"));
            let pi = Arc::new(PiConnector::new());
            engine.register_agent(claude_code.clone());
            engine.register_agent(pi.clone());

            // Allocate the numbers alternating between agents, so index order
            // interleaves the two agents. No concatenation of per-agent lists can
            // reproduce that order — which is what makes this test fail if the
            // cross-agent sort is dropped.
            let expected = ["mix-pi-1", "mix-cc-1", "mix-pi-2", "mix-cc-2", "mix-pi-3", "mix-cc-3"];
            for id in expected {
                crate::agent::index::index_for(id);
            }

            for id in ["mix-cc-1", "mix-cc-2", "mix-cc-3"] {
                claude_code.handle_hook_event(HookEvent::PromptSubmit {
                    session_id: id.into(),
                    prompt: None,
                    cwd: None,
                });
            }
            for id in ["mix-pi-1", "mix-pi-2", "mix-pi-3"] {
                pi.handle_hook_event(HookEvent::PiSessionStart {
                    session_id: id.into(),
                    cwd: None,
                    pid: None,
                    inject_port: None,
                });
            }

            let sessions = engine.get_sessions().await;

            let got: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
            assert_eq!(
                got, expected,
                "get_sessions() must return sessions sorted by index ascending; indices were {:?}",
                sessions.iter().map(|s| s.index).collect::<Vec<_>>(),
            );
        });
    }

    #[test]
    fn notify_platforms_unconditionally_delivers_even_when_binding_points_elsewhere() {
        let rt = tokio::runtime::Runtime::new().unwrap();

        rt.block_on(async {
            let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
                .expect("Engine::new failed");

            let claude_code = Arc::new(ClaudeCodeConnector::new("/tmp"));
            engine.register_agent(claude_code.clone());

            let sent = Arc::new(StdMutex::new(Vec::new()));
            let platform = Arc::new(RecordingPlatform {
                id: "feishu".to_string(),
                sent: sent.clone(),
            });
            engine.register_platform(platform.clone());
            engine.set_platform_chat_id("feishu", "chat-1");
            engine.set_agent_platforms(HashMap::from([
                ("claude-code".to_string(), vec!["feishu".to_string()]),
            ]));

            // Create two sessions; bind the chat to a DIFFERENT session than
            // the one that timed out, simulating binding drift during the wait.
            claude_code.handle_hook_event(HookEvent::PromptSubmit {
                session_id: "timed-out-session".into(),
                prompt: None,
                cwd: None,
            });
            claude_code.handle_hook_event(HookEvent::PromptSubmit {
                session_id: "other-session".into(),
                prompt: None,
                cwd: None,
            });
            engine.bindings.bind("chat-1", "claude-code", "other-session");

            engine.notify_platforms_unconditionally("claude-code", "timed-out-session", "timeout notice").await;

            let calls = sent.lock().unwrap();
            assert_eq!(
                calls.len(),
                1,
                "notice must be delivered regardless of which session the binding currently points at; got {:?}",
                calls
            );
            let (chat_id, text) = &calls[0];
            assert_eq!(chat_id, "chat-1");
            assert!(
                text.contains("timed-out-session") || text.contains("timeout notice"),
                "notice text should carry the session label and the notice body; got {:?}",
                text
            );
            assert!(text.ends_with("timeout notice"), "notice text should end with the given body; got {:?}", text);
        });
    }

    #[test]
    fn forward_final_output_pushes_the_truncated_answer_and_keeps_the_full_text() {
        let rt = tokio::runtime::Runtime::new().unwrap();

        rt.block_on(async {
            let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
                .expect("Engine::new failed");
            engine.register_agent(Arc::new(ClaudeCodeConnector::new("/tmp")));

            let sent = Arc::new(StdMutex::new(Vec::new()));
            let platform = Arc::new(RecordingPlatform {
                id: "feishu".to_string(),
                sent: sent.clone(),
            });
            engine.register_platform(platform.clone());
            engine.set_platform_chat_id("feishu", "chat-1");
            engine.set_agent_platforms(HashMap::from([
                ("claude-code".to_string(), vec!["feishu".to_string()]),
            ]));
            engine.bindings.bind("chat-1", "claude-code", "s-final");

            let full = "x".repeat(900);
            engine.forward_final_output("claude-code", "s-final", &full).await;

            let calls = sent.lock().unwrap();
            assert_eq!(calls.len(), 1, "the final answer must be pushed exactly once; got {:?}", calls);
            let (chat_id, pushed) = &calls[0];
            assert_eq!(chat_id, "chat-1");
            assert!(pushed.contains("omitted 500 chars"), "the middle may be omitted: {}", pushed);
            assert!(
                !pushed.contains(&"x".repeat(201)),
                "only the first and last 200 chars may survive: {}",
                pushed
            );
            assert_eq!(
                engine.bindings.get_last_output("chat-1").as_deref(),
                Some(full.as_str()),
                "/full must still get the untruncated text"
            );
            let stored = engine.messages.get_by_session("s-final", 10);
            assert_eq!(stored.len(), 1, "the answer must be recorded once in the desktop history");
            assert_eq!(stored[0].source, "agent");
            assert_eq!(stored[0].text, full);
        });
    }

    #[test]
    fn forward_final_output_skips_a_muted_chat_but_still_remembers_the_answer() {
        let rt = tokio::runtime::Runtime::new().unwrap();

        rt.block_on(async {
            let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
                .expect("Engine::new failed");
            engine.register_agent(Arc::new(ClaudeCodeConnector::new("/tmp")));

            let sent = Arc::new(StdMutex::new(Vec::new()));
            let platform = Arc::new(RecordingPlatform {
                id: "feishu".to_string(),
                sent: sent.clone(),
            });
            engine.register_platform(platform.clone());
            engine.set_platform_chat_id("feishu", "chat-1");
            engine.set_agent_platforms(HashMap::from([
                ("claude-code".to_string(), vec!["feishu".to_string()]),
            ]));
            engine.bindings.bind("chat-1", "claude-code", "s-final");
            engine.bindings.set_muted("chat-1", true);

            engine.forward_final_output("claude-code", "s-final", "done").await;

            assert!(
                sent.lock().unwrap().is_empty(),
                "a muted chat must not receive the answer"
            );
            assert_eq!(
                engine.bindings.get_last_output("chat-1").as_deref(),
                Some("done"),
                "/full must work while muted"
            );
        });
    }

    /// An `AgentConnector` that records what `/p` injected, so the IM → agent
    /// path can be exercised without a terminal.
    struct RecordingAgent {
        id: String,
        injected: Arc<StdMutex<Vec<String>>>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl AgentConnector for RecordingAgent {
        fn id(&self) -> &str {
            &self.id
        }
        async fn discover_sessions(&self) -> Vec<SessionInfo> {
            vec![]
        }
        async fn inject_input(&self, _session_id: &str, text: &str) -> Result<(), String> {
            self.injected.lock().unwrap().push(text.to_string());
            if self.fail { Err("no tty".to_string()) } else { Ok(()) }
        }
        fn subscribe(&self, _sender: crate::agent::EventSender) {}
    }

    /// An engine with one claude-code session bound to `chat-1` on a recording
    /// platform, plus a recording agent registered as `fake` for `/p` tests.
    fn engine_with_recording_platform() -> (Engine, Arc<StdMutex<Vec<(String, String)>>>) {
        let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
            .expect("Engine::new failed");
        engine.register_agent(Arc::new(ClaudeCodeConnector::new("/tmp")));
        let sent = Arc::new(StdMutex::new(Vec::new()));
        let platform = Arc::new(RecordingPlatform {
            id: "feishu".to_string(),
            sent: sent.clone(),
        });
        engine.register_platform(platform);
        engine.set_platform_chat_id("feishu", "chat-1");
        engine.set_agent_platforms(HashMap::from([
            ("claude-code".to_string(), vec!["feishu".to_string()]),
        ]));
        engine.bindings.bind("chat-1", "claude-code", "s-prompt");
        (engine, sent)
    }

    #[test]
    fn forward_user_prompt_pushes_a_prompt_typed_in_the_terminal() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, sent) = engine_with_recording_platform();

            engine.forward_user_prompt("claude-code", "s-prompt", "typed by the user").await;

            let calls = sent.lock().unwrap();
            assert_eq!(calls.len(), 1, "a terminal prompt must still reach IM; got {:?}", calls);
            assert!(calls[0].1.ends_with("typed by the user"), "got {:?}", calls[0].1);
        });
    }

    #[test]
    fn forward_user_prompt_skips_the_echo_of_an_im_injected_prompt() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, sent) = engine_with_recording_platform();
            engine.remember_injected_prompt("s-prompt", "hello");

            engine.forward_user_prompt("claude-code", "s-prompt", "hello").await;

            assert!(
                sent.lock().unwrap().is_empty(),
                "the chat already holds the user's own /p message"
            );
            // Single use: the same text typed in the terminal afterwards is a
            // new message and must be pushed.
            engine.forward_user_prompt("claude-code", "s-prompt", "hello").await;
            assert_eq!(sent.lock().unwrap().len(), 1);
        });
    }

    #[test]
    fn forward_user_prompt_skips_the_echo_behind_a_draft_or_paste_wrapper() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, sent) = engine_with_recording_platform();
            engine.remember_injected_prompt("s-prompt", "hello");

            // The terminal had an unsubmitted draft; Claude Code also wraps a
            // large paste in <pasted_content> tags. Both still contain the
            // injected text, and both are the echo.
            engine.forward_user_prompt("claude-code", "s-prompt", "unsent draft hello").await;
            assert!(sent.lock().unwrap().is_empty());

            engine.remember_injected_prompt("s-prompt", "hello");
            engine.forward_user_prompt(
                "claude-code",
                "s-prompt",
                "\n\n<pasted_content id=\"1126\">\nhello\n</pasted_content id=\"1126\">",
            ).await;
            assert!(sent.lock().unwrap().is_empty());
        });
    }

    #[test]
    fn forward_user_prompt_pushes_another_prompt_and_keeps_the_record() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, sent) = engine_with_recording_platform();
            engine.remember_injected_prompt("s-prompt", "hello");

            engine.forward_user_prompt("claude-code", "s-prompt", "something else").await;
            assert_eq!(sent.lock().unwrap().len(), 1, "an unrelated prompt must be pushed");

            engine.forward_user_prompt("claude-code", "s-prompt", "hello").await;
            assert_eq!(
                sent.lock().unwrap().len(),
                1,
                "the echo must still be recognised after an unrelated prompt"
            );
        });
    }

    #[test]
    fn forward_user_prompt_pushes_once_the_injected_record_expired() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, sent) = engine_with_recording_platform();
            engine.remember_injected_prompt("s-prompt", "hello");
            // Age the record past the window: a prompt arriving this late can
            // no longer be attributed to the injection.
            engine.injected_prompts.lock().unwrap().get_mut("s-prompt").unwrap().at =
                Instant::now() - INJECTED_PROMPT_TTL;

            engine.forward_user_prompt("claude-code", "s-prompt", "hello").await;

            assert_eq!(sent.lock().unwrap().len(), 1);
        });
    }

    /// An engine whose only agent is a `RecordingAgent` registered as `fake`.
    fn engine_with_recording_agent(fail: bool) -> (Engine, Arc<StdMutex<Vec<String>>>, Arc<StdMutex<Vec<(String, String)>>>) {
        let mut engine = Engine::new(":memory:", "idle".to_string(), "permission".to_string(), None)
            .expect("Engine::new failed");
        let injected = Arc::new(StdMutex::new(Vec::new()));
        engine.register_agent(Arc::new(RecordingAgent {
            id: "fake".to_string(),
            injected: injected.clone(),
            fail,
        }));
        let sent = Arc::new(StdMutex::new(Vec::new()));
        let platform = Arc::new(RecordingPlatform {
            id: "feishu".to_string(),
            sent: sent.clone(),
        });
        engine.register_platform(platform);
        engine.set_platform_chat_id("feishu", "chat-1");
        engine.bindings.bind("chat-1", "fake", "s-prompt");
        (engine, injected, sent)
    }

    fn p_message(text: &str) -> IMMessage {
        IMMessage {
            chat_id: "chat-1".to_string(),
            text: text.to_string(),
            sender: "user".to_string(),
            platform: "feishu".to_string(),
            timestamp: 1,
        }
    }

    #[test]
    fn p_from_im_records_the_prompt_so_its_echo_is_skipped() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, injected, sent) = engine_with_recording_agent(false);

            engine.handle_im_message(p_message("/p hello")).await;

            assert_eq!(*injected.lock().unwrap(), vec!["hello".to_string()]);
            sent.lock().unwrap().clear(); // drop the "已发送" receipt
            engine.forward_user_prompt("fake", "s-prompt", "hello").await;
            assert!(sent.lock().unwrap().is_empty(), "the /p echo must not be pushed");
        });
    }

    #[test]
    fn p_from_im_forgets_the_prompt_when_the_injection_fails() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (engine, injected, sent) = engine_with_recording_agent(true);

            engine.handle_im_message(p_message("/p hello")).await;

            assert_eq!(*injected.lock().unwrap(), vec!["hello".to_string()]);
            sent.lock().unwrap().clear(); // drop the receipt and the failure notice
            engine.forward_user_prompt("fake", "s-prompt", "hello").await;
            assert_eq!(
                sent.lock().unwrap().len(),
                1,
                "a failed injection must not swallow a later prompt with the same text"
            );
        });
    }
}

