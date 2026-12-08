use axum::{
    extract::State,
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, Mutex};
use tracing::info;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookPayload {
    #[serde(alias = "sessionId")]
    pub session_id: Option<String>,
    #[serde(alias = "toolName")]
    pub tool_name: Option<String>,
    #[serde(alias = "toolInput")]
    pub tool_input: Option<serde_json::Value>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone)]
pub enum HookEvent {
    SessionStart { session_id: String, cwd: Option<String> },
    SessionEnd { session_id: String },
    PromptSubmit { session_id: String, prompt: Option<String>, cwd: Option<String> },
    /// `from_subagent` is true when the payload carries an `agent_id`, i.e. the
    /// tool call originates from an async sub-agent (Task) rather than the main
    /// agent. Sub-agent tool churn must not knock the parent session out of
    /// `WaitingPermission`, or it would cancel a pending interactive prompt.
    PreToolUse { session_id: String, tool: String, input: String, cwd: Option<String>, from_subagent: bool },
    PostToolUse { session_id: String, tool: String, input: String, cwd: Option<String>, from_subagent: bool },
    PostToolUseFailure { session_id: String, tool: String, input: String, cwd: Option<String>, from_subagent: bool },
    Stop { session_id: String, cwd: Option<String>, response: Option<String>, from_subagent: bool },
    StopFailure { session_id: String, cwd: Option<String> },
    SubagentStart { session_id: String, cwd: Option<String> },
    SubagentStop { session_id: String, cwd: Option<String> },
    Notification { session_id: String, cwd: Option<String>, notification_type: Option<String> },
    Elicitation { session_id: String, tool: String, input: String, cwd: Option<String>, request_id: String },
    PreCompact { session_id: String, cwd: Option<String> },
    PostCompact { session_id: String, cwd: Option<String> },
    PermissionRequest { session_id: String, tool: String, input: String, cwd: Option<String>, request_id: String },
    /// A clarification request nobody answered in time, already resolved with
    /// its default. Emitted so the decision can be announced over IM instead of
    /// silently letting a Bash or Write through. `agent_id` is stamped by the
    /// handler that timed out, since the payload itself carries no agent field.
    /// `waited_secs` is the wait the handler actually used: the setting is
    /// runtime-mutable, so re-reading it when the notice is built would report a
    /// number this request never waited.
    PermissionTimedOut { session_id: String, agent_id: &'static str, tool: String, summary: String, waited_secs: u64 },
    PiSessionStart { session_id: String, cwd: Option<String>, pid: Option<i32>, inject_port: Option<u16> },
    PiSessionEnd { session_id: String },
    PiInput { session_id: String, text: String, cwd: Option<String> },
    PiPreToolUse { session_id: String, tool: String, input: String, cwd: Option<String> },
    PiPostToolUse { session_id: String, tool: String, input: String, is_error: bool, cwd: Option<String> },
    PiPermissionRequest { session_id: String, tool: String, input: String, cwd: Option<String>, request_id: String },
    PiStop { session_id: String, cwd: Option<String>, response: Option<String> },
    PiAgentStart { session_id: String, cwd: Option<String> },
    PiPreCompact { session_id: String, cwd: Option<String> },
    PiPostCompact { session_id: String, cwd: Option<String> },
}

/// Mirrors Claude Code's PermissionRequest `decision` zod union:
/// allow → { behavior:"allow", updatedInput?, updatedPermissions? }
/// deny  → { behavior:"deny", message?, interrupt? }
/// Serializes with `behavior` as the discriminant so it matches CC exactly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
pub enum PermissionResponse {
    Allow {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[serde(rename = "updatedInput")]
        updated_input: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[serde(rename = "updatedPermissions")]
        updated_permissions: Option<Vec<serde_json::Value>>,
    },
    Deny {
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        interrupt: Option<bool>,
    },
}

impl PermissionResponse {
    pub fn allow() -> Self {
        PermissionResponse::Allow { updated_input: None, updated_permissions: None }
    }
    pub fn allow_with(updated_input: Option<serde_json::Value>, updated_permissions: Option<Vec<serde_json::Value>>) -> Self {
        PermissionResponse::Allow { updated_input, updated_permissions }
    }
    pub fn deny(message: impl Into<String>) -> Self {
        PermissionResponse::Deny { message: Some(message.into()), interrupt: None }
    }

    fn with_plan_input(self, tool: &str, input: Option<&serde_json::Value>) -> Self {
        match self {
            // Claude Code ignores a bare allow for interactive tools. Echo the
            // complete plan input, but never synthesize AskUserQuestion answers.
            Self::Allow { updated_input: None, updated_permissions }
                if tool == "ExitPlanMode" => Self::allow_with(input.cloned(), updated_permissions),
            response => response,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PermissionDecisionWrapper {
    #[serde(rename = "hookEventName")]
    hook_event_name: String,
    decision: PermissionResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PermissionHookOutput {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: PermissionDecisionWrapper,
}

pub type HookEventSender = mpsc::UnboundedSender<HookEvent>;
pub type PermissionWaiters = Arc<Mutex<HashMap<String, PermissionWaiterEntry>>>;

pub struct PermissionWaiterEntry {
    pub sender: oneshot::Sender<PermissionResponse>,
    pub suggestions: Vec<serde_json::Value>,
    pub input: serde_json::Value,
    /// Tool name and session id, so the popup can fetch them by request_id
    /// instead of receiving them through the (length-limited) window URL.
    pub tool: String,
    pub session_id: String,
    /// Accumulated AskUserQuestion answers keyed by question text, filled
    /// incrementally by `/answer QN ...` until every question is answered.
    pub pending_answers: HashMap<String, String>,
}

struct HookState {
    tx: HookEventSender,
    permission_waiters: PermissionWaiters,
}

/// RAII cleanup for a pending permission/elicitation waiter.
///
/// While CC is genuinely waiting on our decision the hook's HTTP connection
/// stays open. Once CC resolves the request some other way — the user answers
/// in the native terminal prompt, interrupts, or the process dies — CC drops
/// the connection and axum drops this handler future. Without this guard the
/// `tx` waiter would linger in the map, so the popup coordinator would keep
/// `waiter_pending == true` and never dismiss the now-orphaned popup (until the
/// configured clarify timeout). Dropping while still `armed` removes the waiter
/// so the coordinator sees `!waiter_pending` and dismisses the popup on its next
/// tick.
struct WaiterCleanup {
    waiters: PermissionWaiters,
    request_id: String,
    armed: bool,
}

impl WaiterCleanup {
    fn new(waiters: PermissionWaiters, request_id: String) -> Self {
        Self { waiters, request_id, armed: true }
    }
    /// Call once the request has been resolved normally (decision received or
    /// timeout already removed it) so the Drop below becomes a no-op.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaiterCleanup {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let waiters = self.waiters.clone();
        let request_id = std::mem::take(&mut self.request_id);
        // Drop is sync; hop onto the runtime to touch the async mutex.
        tokio::spawn(async move {
            if waiters.lock().await.remove(&request_id).is_some() {
                info!("Permission waiter {} abandoned (client disconnected), removed", request_id);
            }
        });
    }
}

/// Resolve a timed-out waiter with its default answer and announce it.
///
/// Takes the entry out of the map first: the default depends on the request's
/// own `input` and on any answers already collected over IM, both of which live
/// in the entry the old code discarded before building its response.
async fn resolve_by_timeout(
    state: &Arc<HookState>,
    request_id: &str,
    tool: &str,
    session_id: &str,
    agent_id: &'static str,
    waited_secs: u64,
) -> PermissionResponse {
    let entry = state.permission_waiters.lock().await.remove(request_id);
    let (response, summary) = match entry {
        Some(e) => (
            crate::hook::timeout_default::default_response(&e.input, &e.pending_answers),
            crate::hook::timeout_default::describe(&e.input),
        ),
        // Already gone (resolved or abandoned); still answer CC so it unblocks.
        None => (PermissionResponse::allow(), "已按默认放行".to_string()),
    };
    tracing::warn!(
        "Request timed out after {}s: tool={} id={} — {}",
        waited_secs, tool, request_id, summary,
    );
    let _ = state.tx.send(HookEvent::PermissionTimedOut {
        session_id: session_id.to_string(),
        agent_id,
        tool: tool.to_string(),
        summary,
        waited_secs,
    });
    response
}

pub async fn start_hook_server(port: u16, tx: HookEventSender, permission_waiters: PermissionWaiters) -> Result<(), String> {
    let state = Arc::new(HookState { tx, permission_waiters });

    let app = Router::new()
        .route("/hook/session-start", post(handle_session_start))
        .route("/hook/session-end", post(handle_session_end))
        .route("/hook/prompt", post(handle_prompt))
        .route("/hook/pre-tool", post(handle_pre_tool))
        .route("/hook/post-tool", post(handle_post_tool))
        .route("/hook/post-tool-failure", post(handle_post_tool_failure))
        .route("/hook/stop", post(handle_stop))
        .route("/hook/stop_failure", post(handle_stop_failure))
        .route("/hook/subagent_start", post(handle_subagent_start))
        .route("/hook/subagent_stop", post(handle_subagent_stop))
        .route("/hook/notification", post(handle_notification))
        .route("/hook/elicitation", post(handle_elicitation))
        .route("/hook/pre_compact", post(handle_pre_compact))
        .route("/hook/post_compact", post(handle_post_compact))
        .route("/permission", post(handle_permission))
        .route("/pi/session_start", post(handle_pi_session_start))
        .route("/pi/session_end", post(handle_pi_session_end))
        .route("/pi/input", post(handle_pi_input))
        .route("/pi/pre_tool", post(handle_pi_pre_tool))
        .route("/pi/post_tool", post(handle_pi_post_tool))
        .route("/pi/permission", post(handle_pi_permission))
        .route("/pi/stop", post(handle_pi_stop))
        .route("/pi/agent_start", post(handle_pi_agent_start))
        .route("/pi/pre_compact", post(handle_pi_pre_compact))
        .route("/pi/post_compact", post(handle_pi_post_compact))
        .route("/health", axum::routing::get(|| async { "ok" }))
        .with_state(state);

    let addr = format!("127.0.0.1:{}", port);
    info!("Hook server listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("bind failed: {}", e))?;

    axum::serve(listener, app)
        .await
        .map_err(|e| format!("server error: {}", e))
}

async fn handle_session_start(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("SessionStart raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").or_else(|| raw.get("workingDirectory"))
        .and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::SessionStart { session_id, cwd });
    StatusCode::OK
}

async fn handle_stop(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Stop raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let response = raw.get("last_assistant_message").or_else(|| raw.get("response"))
        .and_then(|v| v.as_str()).map(|s| s.to_string());
    // A Stop carrying `agent_id` originates from a sub-agent, not the main
    // agent. Only the main agent finishing should ring the idle sound and be
    // forwarded as the final answer; mirror the PreToolUse/PostToolUse guard.
    let from_subagent = raw.get("agent_id").and_then(|v| v.as_str()).is_some();
    let _ = state.tx.send(HookEvent::Stop { session_id, cwd, response, from_subagent });
    StatusCode::OK
}

async fn handle_prompt(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Prompt raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let prompt = raw.get("prompt").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::PromptSubmit { session_id, prompt, cwd });
    StatusCode::OK
}

async fn handle_pre_tool(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("PreToolUse raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").or_else(|| raw.get("toolName"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .map(|v| v.to_string()).unwrap_or_default();
    let from_subagent = raw.get("agent_id").and_then(|v| v.as_str()).is_some();
    let _ = state.tx.send(HookEvent::PreToolUse { session_id, tool, input, cwd, from_subagent });
    StatusCode::OK
}

async fn handle_session_end(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("SessionEnd raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let _ = state.tx.send(HookEvent::SessionEnd { session_id });
    StatusCode::OK
}

async fn handle_post_tool(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("PostToolUse raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").or_else(|| raw.get("toolName"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .map(|v| v.to_string()).unwrap_or_default();
    let from_subagent = raw.get("agent_id").and_then(|v| v.as_str()).is_some();
    let _ = state.tx.send(HookEvent::PostToolUse { session_id, tool, input, cwd, from_subagent });
    StatusCode::OK
}

async fn handle_post_tool_failure(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("PostToolUseFailure raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").or_else(|| raw.get("toolName"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .map(|v| v.to_string()).unwrap_or_default();
    let from_subagent = raw.get("agent_id").and_then(|v| v.as_str()).is_some();
    let _ = state.tx.send(HookEvent::PostToolUseFailure { session_id, tool, input, cwd, from_subagent });
    StatusCode::OK
}

async fn handle_stop_failure(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("StopFailure raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::StopFailure { session_id, cwd });
    StatusCode::OK
}

async fn handle_subagent_start(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("SubagentStart raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::SubagentStart { session_id, cwd });
    StatusCode::OK
}

async fn handle_subagent_stop(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("SubagentStop raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::SubagentStop { session_id, cwd });
    StatusCode::OK
}

async fn handle_notification(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Notification raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let notification_type = raw.get("notification_type")
        .and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::Notification { session_id, cwd, notification_type });
    StatusCode::OK
}

async fn handle_elicitation(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> Json<PermissionHookOutput> {
    info!("Elicitation raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").or_else(|| raw.get("toolName"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .map(|v| v.to_string()).unwrap_or_default();
    let request_id = format!("eli:{}:{}", session_id, uuid::Uuid::new_v4());

    let tool_input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .cloned().unwrap_or(serde_json::Value::Null);
    let (tx, rx) = oneshot::channel();
    state.permission_waiters.lock().await.insert(request_id.clone(), PermissionWaiterEntry { sender: tx, suggestions: vec![], input: tool_input, tool: tool.clone(), session_id: session_id.clone(), pending_answers: HashMap::new() });
    let mut cleanup = WaiterCleanup::new(state.permission_waiters.clone(), request_id.clone());

    let _ = state.tx.send(HookEvent::Elicitation { session_id: session_id.clone(), tool: tool.clone(), input, cwd, request_id: request_id.clone() });

    info!("Elicitation waiting: tool={} id={}", tool, request_id);

    // Read the setting once: it is runtime-mutable, so the wait and the notice
    // must both come from this same snapshot.
    let waited_secs = crate::clarify_timeout::secs();
    let decision = match tokio::time::timeout(std::time::Duration::from_secs(waited_secs), rx).await {
        Ok(Ok(response)) => {
            cleanup.disarm();
            response
        }
        // Sender dropped: the request was abandoned (e.g. the popup coordinator
        // dropped a stale waiter), not waited out. Answering by default would
        // let a Bash/Write through that nobody ever saw.
        Ok(Err(_)) => {
            cleanup.disarm();
            PermissionResponse::deny("Request cancelled")
        }
        Err(_) => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "claude-code", waited_secs).await;
            cleanup.disarm();
            response
        }
    };
    Json(PermissionHookOutput {
        hook_specific_output: PermissionDecisionWrapper {
            hook_event_name: "Elicitation".to_string(),
            decision,
        },
    })
}

async fn handle_pre_compact(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("PreCompact raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::PreCompact { session_id, cwd });
    StatusCode::OK
}

async fn handle_post_compact(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("PostCompact raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let _ = state.tx.send(HookEvent::PostCompact { session_id, cwd });
    StatusCode::OK
}

async fn handle_permission(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> Json<PermissionHookOutput> {
    info!("Permission raw payload: {}", raw);
    let session_id = raw.get("session_id").or_else(|| raw.get("sessionId"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let tool = raw.get("tool_name").or_else(|| raw.get("toolName"))
        .and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .map(|v| v.to_string()).unwrap_or_default();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let suggestions: Vec<serde_json::Value> = raw.get("permission_suggestions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let request_id = format!("{}:{}", session_id, uuid::Uuid::new_v4());

    let tool_input = raw.get("tool_input").or_else(|| raw.get("toolInput"))
        .cloned().unwrap_or(serde_json::Value::Null);
    let (tx, rx) = oneshot::channel();
    state.permission_waiters.lock().await.insert(request_id.clone(), PermissionWaiterEntry { sender: tx, suggestions, input: tool_input, tool: tool.clone(), session_id: session_id.clone(), pending_answers: HashMap::new() });
    let mut cleanup = WaiterCleanup::new(state.permission_waiters.clone(), request_id.clone());

    let _ = state.tx.send(HookEvent::PermissionRequest {
        session_id: session_id.clone(),
        tool: tool.clone(),
        input,
        cwd,
        request_id: request_id.clone(),
    });

    info!("Permission request waiting: tool={} id={}", tool, request_id);

    // Snapshot the wait; see handle_elicitation.
    let waited_secs = crate::clarify_timeout::secs();
    let decision = match tokio::time::timeout(std::time::Duration::from_secs(waited_secs), rx).await {
        Ok(Ok(response)) => {
            // respond_permission already removed the entry. Only explicit
            // replies complete plan approval; keep timeout/cancellation as-is.
            cleanup.disarm();
            response.with_plan_input(
                &tool,
                raw.get("tool_input").or_else(|| raw.get("toolInput")),
            )
        }
        // Sender dropped: abandoned, not waited out. See handle_elicitation.
        Ok(Err(_)) => {
            cleanup.disarm();
            PermissionResponse::deny("Request cancelled")
        }
        Err(_) => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "claude-code", waited_secs).await;
            cleanup.disarm();
            response
        }
    };
    Json(PermissionHookOutput {
        hook_specific_output: PermissionDecisionWrapper {
            hook_event_name: "PermissionRequest".to_string(),
            decision,
        },
    })
}

async fn handle_pi_session_start(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Pi SessionStart payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let pid = raw.get("pid").and_then(|v| v.as_i64()).map(|p| p as i32);
    let inject_port = raw.get("inject_port").and_then(|v| v.as_u64()).map(|p| p as u16);
    let _ = state.tx.send(HookEvent::PiSessionStart { session_id, cwd, pid, inject_port });
    StatusCode::OK
}

async fn handle_pi_session_end(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Pi SessionEnd payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let _ = state.tx.send(HookEvent::PiSessionEnd { session_id });
    StatusCode::OK
}

async fn handle_pi_input(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Pi Input payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let text = raw.get("text").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let _ = state.tx.send(HookEvent::PiInput { session_id, text, cwd });
    StatusCode::OK
}

async fn handle_pi_pre_tool(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Pi PreTool payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").map(|v| v.to_string()).unwrap_or_default();
    let _ = state.tx.send(HookEvent::PiPreToolUse { session_id, tool, input, cwd });
    StatusCode::OK
}

async fn handle_pi_post_tool(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    info!("Pi PostTool payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let tool = raw.get("tool_name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("output").map(|v| v.to_string()).unwrap_or_default();
    let is_error = raw.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
    let _ = state.tx.send(HookEvent::PiPostToolUse { session_id, tool, input, is_error, cwd });
    StatusCode::OK
}

async fn handle_pi_permission(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> Json<PermissionResponse> {
    info!("Pi Permission payload: {}", raw);
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let tool = raw.get("tool_name").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let input = raw.get("tool_input").map(|v| v.to_string()).unwrap_or_default();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    let request_id = format!("pi:{}:{}", session_id, uuid::Uuid::new_v4());

    let tool_input = raw.get("tool_input").cloned().unwrap_or(serde_json::Value::Null);
    let (tx, rx) = oneshot::channel();
    state.permission_waiters.lock().await.insert(request_id.clone(), PermissionWaiterEntry { sender: tx, suggestions: vec![], input: tool_input, tool: tool.clone(), session_id: session_id.clone(), pending_answers: HashMap::new() });
    let mut cleanup = WaiterCleanup::new(state.permission_waiters.clone(), request_id.clone());

    let _ = state.tx.send(HookEvent::PiPermissionRequest {
        session_id: session_id.clone(),
        tool: tool.clone(),
        input,
        cwd,
        request_id: request_id.clone(),
    });

    // Snapshot the wait; see handle_elicitation.
    let waited_secs = crate::clarify_timeout::secs();
    let decision = match tokio::time::timeout(std::time::Duration::from_secs(waited_secs), rx).await {
        Ok(Ok(response)) => {
            cleanup.disarm();
            response
        }
        // Sender dropped: abandoned, not waited out. See handle_elicitation.
        Ok(Err(_)) => {
            cleanup.disarm();
            PermissionResponse::deny("Request cancelled")
        }
        Err(_) => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "pi", waited_secs).await;
            cleanup.disarm();
            response
        }
    };
    Json(decision)
}

async fn handle_pi_stop(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    // The main agent's final answer, mirroring Claude Code's Stop hook. Absent
    // from older installed extensions, and empty when a run ends on a tool
    // call — neither is an answer worth pushing.
    let response = raw.get("last_assistant_message").or_else(|| raw.get("response"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    info!("Pi Stop: session={}", session_id);
    let _ = state.tx.send(HookEvent::PiStop { session_id, cwd, response });
    StatusCode::OK
}

async fn handle_pi_agent_start(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    info!("Pi AgentStart: session={}", session_id);
    let _ = state.tx.send(HookEvent::PiAgentStart { session_id, cwd });
    StatusCode::OK
}

async fn handle_pi_pre_compact(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    info!("Pi PreCompact: session={}", session_id);
    let _ = state.tx.send(HookEvent::PiPreCompact { session_id, cwd });
    StatusCode::OK
}

async fn handle_pi_post_compact(
    State(state): State<Arc<HookState>>,
    Json(raw): Json<serde_json::Value>,
) -> StatusCode {
    let session_id = raw.get("session_id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let cwd = raw.get("cwd").and_then(|v| v.as_str()).map(|s| s.to_string());
    info!("Pi PostCompact: session={}", session_id);
    let _ = state.tx.send(HookEvent::PiPostCompact { session_id, cwd });
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_state() -> (Arc<HookState>, mpsc::UnboundedReceiver<HookEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let waiters = Arc::new(Mutex::new(HashMap::new()));
        (Arc::new(HookState { tx, permission_waiters: waiters }), rx)
    }

    #[tokio::test]
    async fn hook_event_sent_on_stop() {
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "test_sess",
            "cwd": "/tmp/project"
        });

        handle_stop(State(state), Json(payload)).await;

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::Stop { session_id, cwd, from_subagent, .. } => {
                assert_eq!(session_id, "test_sess");
                assert_eq!(cwd, Some("/tmp/project".to_string()));
                assert!(!from_subagent, "no agent_id → main agent stop");
            }
            _ => panic!("wrong event type"),
        }
    }

    #[tokio::test]
    async fn stop_from_subagent_is_flagged() {
        // A Stop carrying agent_id is a sub-agent finishing, not the main agent.
        // It must be flagged so it neither rings the idle sound nor gets
        // forwarded to IM as the final answer.
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "s1",
            "agent_id": "a30278af497081387",
            "last_assistant_message": "intermediate subagent note"
        });

        handle_stop(State(state), Json(payload)).await;

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::Stop { from_subagent, .. } => {
                assert!(from_subagent, "agent_id present → sub-agent stop");
            }
            _ => panic!("wrong event type"),
        }
    }

    #[tokio::test]
    async fn pi_stop_carries_the_last_assistant_message() {
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "pi-1",
            "cwd": "/tmp/project",
            "last_assistant_message": "final answer"
        });

        handle_pi_stop(State(state), Json(payload)).await;

        match rx.recv().await.unwrap() {
            HookEvent::PiStop { session_id, cwd, response } => {
                assert_eq!(session_id, "pi-1");
                assert_eq!(cwd, Some("/tmp/project".to_string()));
                assert_eq!(response, Some("final answer".to_string()));
            }
            other => panic!("expected PiStop, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn pi_stop_without_a_message_has_no_response() {
        // An older installed extension posts only session_id/cwd.
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "pi-1",
            "cwd": "/tmp/project"
        });

        handle_pi_stop(State(state), Json(payload)).await;

        match rx.recv().await.unwrap() {
            HookEvent::PiStop { response, .. } => assert_eq!(response, None),
            other => panic!("expected PiStop, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn pi_stop_treats_an_empty_message_as_no_response() {
        // A run that ends on a tool call has no final text; an empty string
        // must not be pushed to IM as if it were an answer.
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "pi-1",
            "cwd": "/tmp/project",
            "last_assistant_message": ""
        });

        handle_pi_stop(State(state), Json(payload)).await;

        match rx.recv().await.unwrap() {
            HookEvent::PiStop { response, .. } => assert_eq!(response, None),
            other => panic!("expected PiStop, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn hook_event_sent_on_pre_tool() {
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "s1",
            "tool_name": "Write",
            "tool_input": {"file_path": "file.rs"}
        });

        handle_pre_tool(State(state), Json(payload)).await;

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::PreToolUse { session_id, tool, input, from_subagent, .. } => {
                assert_eq!(session_id, "s1");
                assert_eq!(tool, "Write");
                assert!(input.contains("file.rs"));
                assert!(!from_subagent, "no agent_id → main agent");
            }
            _ => panic!("wrong event type"),
        }
    }

    #[tokio::test]
    async fn pre_tool_from_subagent_is_flagged() {
        let (state, mut rx) = make_state();
        let payload = serde_json::json!({
            "session_id": "s1",
            "agent_id": "a98df974b6f2a1c4c",
            "agent_type": "general-purpose",
            "tool_name": "Bash",
            "tool_input": {"command": "ls"}
        });

        handle_pre_tool(State(state), Json(payload)).await;

        match rx.recv().await.unwrap() {
            HookEvent::PreToolUse { from_subagent, .. } => {
                assert!(from_subagent, "agent_id present → sub-agent origin");
            }
            _ => panic!("wrong event type"),
        }
    }

    // The decision wire format must match Claude Code's PermissionRequest zod union:
    //   allow → { "behavior":"allow", updatedInput?, updatedPermissions? }
    //   deny  → { "behavior":"deny", message?, interrupt? }

    #[test]
    fn allow_serializes_with_behavior_discriminant_only() {
        let json = serde_json::to_value(PermissionResponse::allow()).unwrap();
        assert_eq!(json, serde_json::json!({ "behavior": "allow" }));
    }

    #[test]
    fn allow_with_updated_input_emits_answers() {
        let resp = PermissionResponse::allow_with(
            Some(serde_json::json!({ "answers": { "Q?": "A" } })),
            None,
        );
        let json = serde_json::to_value(resp).unwrap();
        assert_eq!(json, serde_json::json!({
            "behavior": "allow",
            "updatedInput": { "answers": { "Q?": "A" } }
        }));
    }

    #[test]
    fn allow_always_emits_updated_permissions() {
        let rules = vec![serde_json::json!({
            "behavior": "allow",
            "destination": "localSettings",
            "rules": [{ "toolName": "Bash" }]
        })];
        let resp = PermissionResponse::allow_with(None, Some(rules.clone()));
        let json = serde_json::to_value(resp).unwrap();
        assert_eq!(json, serde_json::json!({
            "behavior": "allow",
            "updatedPermissions": rules
        }));
    }

    #[test]
    fn deny_serializes_with_message() {
        let json = serde_json::to_value(PermissionResponse::deny("Denied by user")).unwrap();
        assert_eq!(json, serde_json::json!({
            "behavior": "deny",
            "message": "Denied by user"
        }));
    }

    #[test]
    fn permission_hook_output_wraps_decision() {
        let out = PermissionHookOutput {
            hook_specific_output: PermissionDecisionWrapper {
                hook_event_name: "PermissionRequest".to_string(),
                decision: PermissionResponse::allow(),
            },
        };
        let json = serde_json::to_value(out).unwrap();
        assert_eq!(json, serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": { "behavior": "allow" }
            }
        }));
    }

    #[tokio::test]
    async fn resolve_by_timeout_ask_user_question_returns_first_option() {
        let (state, mut rx) = make_state();
        let question_input = serde_json::json!({
            "questions": [{
                "question": "Choose?",
                "options": [
                    {"label": "First"},
                    {"label": "Second"}
                ]
            }]
        });

        let entry = PermissionWaiterEntry {
            sender: oneshot::channel().0,
            suggestions: vec![],
            input: question_input.clone(),
            tool: "Tool".to_string(),
            session_id: "sess".to_string(),
            pending_answers: HashMap::new(),
        };
        state.permission_waiters.lock().await.insert("req1".to_string(), entry);

        let resp = resolve_by_timeout(&state, "req1", "Tool", "sess", "pi", 590).await;

        match resp {
            PermissionResponse::Allow { updated_input: Some(ui), .. } => {
                assert_eq!(ui.get("answers").unwrap(), &serde_json::json!({"Choose?": "First"}));
                assert_eq!(ui.get("questions").unwrap(), question_input.get("questions").unwrap());
            }
            _ => panic!("expected Allow with updatedInput"),
        }

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::PermissionTimedOut { session_id, agent_id, tool, .. } => {
                assert_eq!(session_id, "sess");
                assert_eq!(agent_id, "pi");
                assert_eq!(tool, "Tool");
            }
            _ => panic!("expected PermissionTimedOut event"),
        }
    }

    #[tokio::test]
    async fn resolve_by_timeout_plain_tool_returns_bare_allow() {
        // Delayed auto-approve: Bash/Write with no questions times out and is allowed.
        let (state, mut rx) = make_state();
        let plain_input = serde_json::json!({ "command": "ls -la" });

        let entry = PermissionWaiterEntry {
            sender: oneshot::channel().0,
            suggestions: vec![],
            input: plain_input,
            tool: "Bash".to_string(),
            session_id: "sess".to_string(),
            pending_answers: HashMap::new(),
        };
        state.permission_waiters.lock().await.insert("req2".to_string(), entry);

        let resp = resolve_by_timeout(&state, "req2", "Bash", "sess", "claude-code", 590).await;

        match resp {
            PermissionResponse::Allow { updated_input: None, updated_permissions: None } => {}
            _ => panic!("expected bare Allow"),
        }

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::PermissionTimedOut { .. } => {}
            _ => panic!("expected PermissionTimedOut event"),
        }
    }

    #[tokio::test]
    async fn resolve_by_timeout_preserves_pending_answers() {
        let (state, _rx) = make_state();
        let question_input = serde_json::json!({
            "questions": [
                {"question": "Q1?", "options": [{"label": "A1"}, {"label": "A2"}]},
                {"question": "Q2?", "options": [{"label": "B1"}]}
            ]
        });

        let mut pending = HashMap::new();
        pending.insert("Q1?".to_string(), "A2".to_string());

        let entry = PermissionWaiterEntry {
            sender: oneshot::channel().0,
            suggestions: vec![],
            input: question_input.clone(),
            tool: "Tool".to_string(),
            session_id: "sess".to_string(),
            pending_answers: pending,
        };
        state.permission_waiters.lock().await.insert("req3".to_string(), entry);

        let resp = resolve_by_timeout(&state, "req3", "Tool", "sess", "claude-code", 590).await;

        match resp {
            PermissionResponse::Allow { updated_input: Some(ui), .. } => {
                let answers = ui.get("answers").unwrap();
                assert_eq!(answers.get("Q1?").unwrap(), &serde_json::json!("A2"));
                assert_eq!(answers.get("Q2?").unwrap(), &serde_json::json!("B1"));
            }
            _ => panic!("expected Allow with answers"),
        }
    }

    #[tokio::test]
    async fn resolve_by_timeout_removes_waiter_entry() {
        let (state, _rx) = make_state();
        let entry = PermissionWaiterEntry {
            sender: oneshot::channel().0,
            suggestions: vec![],
            input: serde_json::json!({"command": "test"}),
            tool: "Bash".to_string(),
            session_id: "sess".to_string(),
            pending_answers: HashMap::new(),
        };
        state.permission_waiters.lock().await.insert("req4".to_string(), entry);

        assert!(state.permission_waiters.lock().await.contains_key("req4"));

        resolve_by_timeout(&state, "req4", "Bash", "sess", "claude-code", 590).await;

        assert!(!state.permission_waiters.lock().await.contains_key("req4"));
    }

    #[tokio::test]
    async fn resolve_by_timeout_emits_event_with_correct_agent_id() {
        let (state, mut rx) = make_state();
        let entry = PermissionWaiterEntry {
            sender: oneshot::channel().0,
            suggestions: vec![],
            input: serde_json::json!({"command": "test"}),
            tool: "Write".to_string(),
            session_id: "sess123".to_string(),
            pending_answers: HashMap::new(),
        };
        state.permission_waiters.lock().await.insert("req5".to_string(), entry);

        resolve_by_timeout(&state, "req5", "Write", "sess123", "pi", 590).await;

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::PermissionTimedOut { session_id, agent_id, tool, .. } => {
                assert_eq!(session_id, "sess123");
                assert_eq!(tool, "Write");
                assert_eq!(agent_id, "pi");
            }
            _ => panic!("expected PermissionTimedOut with agent_id=pi"),
        }
    }

    #[tokio::test]
    async fn resolve_by_timeout_missing_entry_still_returns_allow_and_emits_event() {
        let (state, mut rx) = make_state();

        // Request id not registered; entry already gone.
        let resp = resolve_by_timeout(&state, "nonexistent", "Bash", "sess", "claude-code", 590).await;

        match resp {
            PermissionResponse::Allow { .. } => {}
            _ => panic!("expected Allow response"),
        }

        let event = rx.recv().await.unwrap();
        match event {
            HookEvent::PermissionTimedOut { session_id, agent_id, tool, summary, .. } => {
                assert_eq!(session_id, "sess");
                assert_eq!(agent_id, "claude-code");
                assert_eq!(tool, "Bash");
                assert_eq!(summary, "已按默认放行");
            }
            _ => panic!("expected PermissionTimedOut event"),
        }
    }

    #[tokio::test]
    async fn timed_out_event_reports_the_wait_that_actually_elapsed() {
        // 超时时长是运行时可改的 static；请求在飞行中被改设置时，通知必须报
        // 这次真正等过的秒数，而不是发通知那一刻读到的新值。
        let (state, mut rx) = make_state();

        resolve_by_timeout(&state, "req-waited", "Bash", "sess", "claude-code", 42).await;

        match rx.recv().await.unwrap() {
            HookEvent::PermissionTimedOut { waited_secs, .. } => {
                assert_eq!(waited_secs, 42);
                assert_ne!(
                    waited_secs, crate::clarify_timeout::secs(),
                    "event must carry the captured wait, not the current setting",
                );
            }
            other => panic!("expected PermissionTimedOut, got {:?}", other),
        }
    }

    /// Drop the handler's waiter the way the popup coordinator does when it
    /// judges an on-screen request stale: remove the entry, which drops its
    /// `oneshot::Sender` and wakes the handler with `Ok(Err(_))`.
    async fn drop_pending_waiter(waiters: &PermissionWaiters) {
        let request_id = loop {
            if let Some(id) = waiters.lock().await.keys().next().cloned() {
                break id;
            }
            tokio::task::yield_now().await;
        };
        waiters.lock().await.remove(&request_id);
    }

    #[tokio::test]
    async fn permission_with_dropped_waiter_denies_without_a_timeout_notice() {
        // Abandoned is not the same as waited out: answering by default here
        // would ALLOW a Bash nobody ever saw, and announce a wait that never
        // happened.
        let (state, mut rx) = make_state();
        let waiters = state.permission_waiters.clone();
        let handler = tokio::spawn({
            let state = state.clone();
            async move {
                handle_permission(State(state), Json(serde_json::json!({
                    "session_id": "sess",
                    "tool_name": "Bash",
                    "tool_input": { "command": "rm -rf /tmp/x" }
                }))).await
            }
        });

        drop_pending_waiter(&waiters).await;
        let out = handler.await.unwrap();

        match out.0.hook_specific_output.decision {
            PermissionResponse::Deny { .. } => {}
            other => panic!("abandoned request must not be allowed, got {:?}", other),
        }
        match rx.recv().await.unwrap() {
            HookEvent::PermissionRequest { .. } => {}
            other => panic!("expected PermissionRequest first, got {:?}", other),
        }
        assert!(
            rx.try_recv().is_err(),
            "an abandoned request must not emit a timeout notice",
        );
    }

    #[tokio::test]
    async fn pi_permission_with_dropped_waiter_denies_without_a_timeout_notice() {
        let (state, mut rx) = make_state();
        let waiters = state.permission_waiters.clone();
        let handler = tokio::spawn({
            let state = state.clone();
            async move {
                handle_pi_permission(State(state), Json(serde_json::json!({
                    "session_id": "sess",
                    "tool_name": "Bash",
                    "tool_input": { "command": "rm -rf /tmp/x" }
                }))).await
            }
        });

        drop_pending_waiter(&waiters).await;
        let out = handler.await.unwrap();

        match out.0 {
            PermissionResponse::Deny { .. } => {}
            other => panic!("abandoned request must not be allowed, got {:?}", other),
        }
        match rx.recv().await.unwrap() {
            HookEvent::PiPermissionRequest { .. } => {}
            other => panic!("expected PiPermissionRequest first, got {:?}", other),
        }
        assert!(
            rx.try_recv().is_err(),
            "an abandoned request must not emit a timeout notice",
        );
    }

    #[tokio::test]
    async fn elicitation_with_dropped_waiter_denies_without_a_timeout_notice() {
        // Elicitation shares the same popup coordinator that drops stale waiters
        // via Ok(Err(_)); merging that arm into `_ =>` would auto-allow a Bash
        // nobody ever saw and emit a spurious PermissionTimedOut.
        let (state, mut rx) = make_state();
        let waiters = state.permission_waiters.clone();
        let handler = tokio::spawn({
            let state = state.clone();
            async move {
                handle_elicitation(State(state), Json(serde_json::json!({
                    "session_id": "sess",
                    "tool_name": "Bash",
                    "tool_input": { "command": "rm -rf /tmp/x" }
                }))).await
            }
        });

        drop_pending_waiter(&waiters).await;
        let out = handler.await.unwrap();

        match out.0.hook_specific_output.decision {
            PermissionResponse::Deny { .. } => {}
            other => panic!("abandoned elicitation must not be allowed, got {:?}", other),
        }
        match rx.recv().await.unwrap() {
            HookEvent::Elicitation { .. } => {}
            other => panic!("expected Elicitation first, got {:?}", other),
        }
        assert!(
            rx.try_recv().is_err(),
            "an abandoned elicitation must not emit a timeout notice",
        );
    }

    /// `start_paused` makes the configured 30–590s wait elapse instantly: the
    /// runtime advances its clock once nothing else can make progress, so the
    /// real elapsed-timeout branch is testable without sleeping.
    ///
    /// NOTE: `clarify_timeout` is a process-wide static; `cargo test` runs tests
    /// in parallel. We avoid asserting a literal by snapshotting the value we set
    /// immediately before spawning the handler — exactly mirroring what the
    /// handler itself does — then comparing the event's `waited_secs` against
    /// that snapshot. If another test mutates the static between our set and the
    /// handler's read, both the snapshot and the event will reflect the same
    /// clobbered value and the assert still holds. The only scenario that could
    /// produce a mismatch is if a concurrent test mutates the static *after* the
    /// handler reads it but *before* the event is emitted — impossible, since
    /// the handler sets `waited_secs` once before the await and never re-reads.
    #[tokio::test(start_paused = true)]
    async fn permission_that_really_times_out_allows_and_notifies() {
        let (state, mut rx) = make_state();

        // Use a non-default value so the assertion is sensitive: replacing
        // `waited_secs` with a literal `7` in resolve_by_timeout would fail.
        crate::clarify_timeout::set_secs(60);
        let expected_secs = crate::clarify_timeout::secs();

        let out = handle_permission(State(state.clone()), Json(serde_json::json!({
            "session_id": "sess",
            "tool_name": "Bash",
            "tool_input": { "command": "ls" }
        }))).await;

        match out.0.hook_specific_output.decision {
            PermissionResponse::Allow { .. } => {}
            other => panic!("a real timeout answers with the request's default, got {:?}", other),
        }
        match rx.recv().await.unwrap() {
            HookEvent::PermissionRequest { .. } => {}
            other => panic!("expected PermissionRequest first, got {:?}", other),
        }
        match rx.recv().await.unwrap() {
            HookEvent::PermissionTimedOut { session_id, tool, waited_secs, .. } => {
                assert_eq!(session_id, "sess");
                assert_eq!(tool, "Bash");
                assert_eq!(waited_secs, expected_secs,
                    "waited_secs must carry the snapshot from handler entry, not a hardcoded value");
            }
            other => panic!("expected PermissionTimedOut, got {:?}", other),
        }

        // Restore default so we don't bleed into other tests.
        crate::clarify_timeout::set_secs(crate::clarify_timeout::DEFAULT_SECS);
    }
}
