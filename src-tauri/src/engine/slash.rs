use crate::agent::AgentConnector;
use crate::hook::server::{PermissionResponse, PermissionWaiters};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::info;

use super::router::BindingStore;
use super::store::MessageStore;

pub enum SlashResult {
    Reply(String),
    /// Inject `text` into the bound session. `receipt` is sent to the user
    /// after a successful injection (window label).
    Inject { text: String, receipt: String },
    BindingChanged { reply: String, session_id: String },
    Noop,
}

/// Split a slash message into command and argument.
///
/// Splits on the first *whitespace*, not the first space: a message typed on a
/// phone routinely puts the argument on its own line (`/r\n<idea>`), and
/// splitting on a space alone parsed that as the command `/r\n<first word>`,
/// which fell through to "Unknown command". Interior newlines survive — for
/// `/r` they are part of the content.
fn split_command(text: &str) -> (&str, &str) {
    let text = text.trim();
    match text.find(char::is_whitespace) {
        Some(i) => (&text[..i], text[i..].trim()),
        None => (text, ""),
    }
}

pub async fn execute(
    text: &str,
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
    permission_waiters: &PermissionWaiters,
    _messages: &Arc<MessageStore>,
) -> SlashResult {
    let (cmd, args) = split_command(text);
    let cmd_lower = cmd.to_lowercase();

    match cmd_lower.as_str() {
        "/help" => SlashResult::Reply(HELP_TEXT.to_string()),
        "/status" => status(chat_id, bindings, agents).await,
        "/list" => list(agents).await,
        "/switch" => switch(args, chat_id, bindings, agents).await,
        "/pin" => pin(args, chat_id, bindings, agents).await,
        "/unpin" => unpin(chat_id, bindings, agents).await,
        "/mute" => { bindings.set_muted(chat_id, true); SlashResult::Reply("Muted".to_string()) }
        "/unmute" => { bindings.set_muted(chat_id, false); SlashResult::Reply("Unmuted".to_string()) }
        "/full" => full(chat_id, bindings),
        "/p" => {
            if args.is_empty() { return SlashResult::Reply("Usage: /p <prompt>".to_string()); }
            let binding = match bindings.get(chat_id) {
                Some(b) => b,
                None => return SlashResult::Reply("No session bound. Use /switch <id> or /radar first.".to_string()),
            };
            // Resolve the target session's working dir for a readable label,
            // and note whether it is still working.
            let mut working_dir = None;
            let mut index = 0u32;
            let mut is_busy = false;
            if let Some(agent) = agents.get(&binding.agent_id) {
                for s in agent.discover_sessions().await {
                    if s.id == binding.session_id {
                        is_busy = s.state == crate::agent::SessionState::Busy;
                        working_dir = s.working_dir.clone();
                        index = s.index;
                    }
                }
            }
            let target_label = super::label::indexed_label(index, &binding.session_id, working_dir.as_deref());
            // Drift: hook events moved active away from the window this chat
            // last routed to. The prompt was aimed at the other window, so it
            // is not sent at all — only hinted — until the user re-aims with
            // /switch. Checked before busy: a drifted-to window is usually the
            // busy one, and "busy" would hide that nothing was sent.
            if let Some(prev) = bindings.get_last_routed(chat_id).filter(|prev| *prev != binding.session_id) {
                return SlashResult::Reply(drift_reply(&prev, &target_label));
            }
            if is_busy {
                return SlashResult::Reply(busy_reply(index, &binding.session_id, working_dir.as_deref()));
            }
            bindings.set_last_routed(chat_id, &binding.session_id);
            SlashResult::Inject { text: args.to_string(), receipt: format!("→ {} 已发送", target_label) }
        }
        "/t" => { info!("Test message from Feishu: {}", args); SlashResult::Reply("ok".to_string()) }
        "/allow" => resolve_permission(chat_id, bindings, permission_waiters, "allow").await,
        "/deny" => resolve_permission(chat_id, bindings, permission_waiters, "deny").await,
        "/always" => resolve_permission(chat_id, bindings, permission_waiters, "allowAlways").await,
        "/answer" => answer_question(args, chat_id, bindings, permission_waiters).await,
        "/change" => change_agent(args, chat_id, bindings, agents).await,
        "/clear" => clear_input(chat_id, bindings, agents).await,
        "/enter" => enter(chat_id, bindings, agents).await,
        "/stop" => stop_session(chat_id, bindings, agents).await,
        "/skill" => search_skills(args),
        "/r" => super::ideas::record(args, chat_id, bindings, agents).await,
        "/radar" => radar(agents).await,
        _ => SlashResult::Reply(format!("Unknown command: {}", cmd)),
    }
}

async fn status(chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    for agent in agents.values() {
        for s in agent.discover_sessions().await {
            if s.id == binding.session_id {
                let muted = if bindings.is_muted(chat_id) { " [muted]" } else { "" };
                let pinned = if bindings.is_pinned(chat_id) { " [pinned]" } else { "" };
                return SlashResult::Reply(format!(
                    "Session: {}\nAgent: {}\nState: {:?}\nDir: {}{}{}",
                    super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref()),
                    s.agent, s.state, s.working_dir.clone().unwrap_or_default(), muted, pinned
                ));
            }
        }
    }
    SlashResult::Reply(format!("Session {} (not active)", binding.session_id))
}

async fn list(agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let mut rows = vec![];
    for agent in agents.values() {
        for s in agent.discover_sessions().await {
            let state = format!("{:?}", s.state).to_lowercase();
            rows.push((s.index, list_line(s.index, &state, &s.id, s.working_dir.as_deref())));
        }
    }
    if rows.is_empty() {
        return SlashResult::Reply("No active sessions".to_string());
    }
    // 多 agent 时逐个 agent 已各自有序，跨 agent 合并后需再排一次
    rows.sort_unstable_by_key(|(index, _)| *index);
    SlashResult::Reply(rows.into_iter().map(|(_, line)| line).collect::<Vec<_>>().join("\n"))
}

async fn switch(args: &str, chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    if args.is_empty() {
        return SlashResult::Reply("Usage: /switch <序号> 或 /switch <session_id>".to_string());
    }
    match resolve_session(args, agents).await {
        Some(s) => bind_and_confirm(chat_id, &s, bindings),
        None => SlashResult::Reply(format!("Session not found: {}", args)),
    }
}

/// Resolve a user-typed session argument: the session number shown by `/list`
/// first, then an id prefix. Session ids are hex, so `3f2a…` is both a plausible
/// number and a plausible id prefix — hence the fallback rather than an either/or.
/// `/switch` and `/pin` must agree here: now that digits mean session numbers,
/// resolving them differently silently targets a different window.
async fn resolve_session(
    args: &str,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
) -> Option<crate::agent::SessionInfo> {
    if let Some(target) = parse_switch_target(args) {
        for agent in agents.values() {
            for s in agent.discover_sessions().await {
                if s.index == target {
                    return Some(s);
                }
            }
        }
    }
    for agent in agents.values() {
        for s in agent.discover_sessions().await {
            if s.id.starts_with(args) || s.id == args {
                return Some(s);
            }
        }
    }
    None
}

/// Bind the chat to `session` and report it. Resets the drift baseline: an
/// explicit switch is the new "expected" window, so the next /p shouldn't warn.
fn bind_and_confirm(
    chat_id: &str,
    session: &crate::agent::SessionInfo,
    bindings: &Arc<BindingStore>,
) -> SlashResult {
    bindings.bind(chat_id, &session.agent, &session.id);
    bindings.set_last_routed(chat_id, &session.id);
    let label = super::label::indexed_label(session.index, &session.id, session.working_dir.as_deref());
    SlashResult::Reply(format!(
        "Switched to {}\nDir: {}",
        label,
        session.working_dir.clone().unwrap_or_default()
    ))
}

/// `/pin` pins the chat's current binding so hook events stop drifting active
/// away from it. `/pin <序号>` / `/pin <id>` first switches to the matching
/// session, then pins.
async fn pin(args: &str, chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    // With an argument, resolve + bind to the target first (same rules as /switch).
    if !args.is_empty() {
        let Some(s) = resolve_session(args, agents).await else {
            return SlashResult::Reply(format!("Session not found: {}", args));
        };
        bindings.bind(chat_id, &s.agent, &s.id);
        bindings.set_last_routed(chat_id, &s.id);
        bindings.set_pinned(chat_id, true);
        let label = super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref());
        return SlashResult::Reply(format!("📌 已固定 {}\nhook 事件不再漂移 active，用 /unpin 解除", label));
    }

    // No argument: pin whatever the chat is currently bound to.
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound. Use /switch <id> first.".to_string()),
    };
    let found = find_session(&binding.agent_id, &binding.session_id, agents).await;
    let label = match &found {
        Some(s) => super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref()),
        None => super::label::window_label(&binding.session_id, None),
    };
    bindings.set_pinned(chat_id, true);
    // Pinning the current window is the user re-aiming at it: make it the
    // drift baseline, or the next /p would read the pin as a drift.
    bindings.set_last_routed(chat_id, &binding.session_id);
    SlashResult::Reply(format!("📌 已固定 {}\nhook 事件不再漂移 active，用 /unpin 解除", label))
}

/// `/unpin` releases the pin, letting hook-driven active drift resume.
async fn unpin(chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    if !bindings.is_pinned(chat_id) {
        return SlashResult::Reply("当前未固定".to_string());
    }
    bindings.set_pinned(chat_id, false);
    let found = find_session(&binding.agent_id, &binding.session_id, agents).await;
    let label = match &found {
        Some(s) => super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref()),
        None => super::label::window_label(&binding.session_id, None),
    };
    SlashResult::Reply(format!("已解除固定 {}\nactive 将随 hook 事件自动漂移", label))
}

/// Look up a session for labeling. Returns None when the session is no longer
/// discoverable.
async fn find_session(
    agent_id: &str,
    session_id: &str,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
) -> Option<crate::agent::SessionInfo> {
    let agent = agents.get(agent_id)?;
    agent.discover_sessions().await.into_iter().find(|s| s.id == session_id)
}

/// The `/p` reply when the active session has drifted away from the window
/// this chat last routed a prompt to. Nothing is sent: landing the prompt on
/// a window the user did not aim at is exactly what this guards against, so
/// the hint is all they get until they `/switch` to re-aim.
fn drift_reply(prev_session: &str, target_label: &str) -> String {
    format!(
        "⚠️ active 已从 [{}] 漂移到 [{}]\n本次未发送。如需回到原窗口请 /switch {}",
        super::label::window_label(prev_session, None),
        target_label,
        &prev_session.chars().take(6).collect::<String>(),
    )
}

fn full(chat_id: &str, bindings: &Arc<BindingStore>) -> SlashResult {
    match bindings.get_last_output(chat_id) {
        Some(text) => SlashResult::Reply(text),
        None => SlashResult::Reply("No output yet".to_string()),
    }
}

async fn resolve_permission(
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    waiters: &PermissionWaiters,
    action: &str,
) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    let session_prefix = format!("{}:", binding.session_id);
    let mut map = waiters.lock().await;
    // request_id may carry an `eli:`/`pi:` prefix, so match on "contains
    // `<session>:`" rather than a leading match, otherwise Elicitation/Pi
    // permissions can never be resolved from IM.
    let key = map.keys().find(|k| k.contains(&session_prefix)).cloned();
    if let Some(request_id) = key {
        if let Some(entry) = map.remove(&request_id) {
            // "allowAlways" only carries weight when Claude Code supplied
            // permission_suggestions; without them an empty updatedPermissions
            // would silently degrade to a one-shot allow, so report that.
            let (response, reply) = match action {
                "deny" => (PermissionResponse::deny("Denied by user"), "Permission: deny".to_string()),
                "allowAlways" if !entry.suggestions.is_empty() => (
                    PermissionResponse::allow_with(None, Some(entry.suggestions)),
                    "Permission: allow always".to_string(),
                ),
                "allowAlways" => (
                    PermissionResponse::allow(),
                    "Permission: allow (no always-rule available, allowed once)".to_string(),
                ),
                _ => (PermissionResponse::allow(), "Permission: allow".to_string()),
            };
            // A failed send means the HTTP handler already gave up (timeout) and
            // dropped the receiver. Report that honestly instead of claiming the
            // permission was applied.
            return match entry.sender.send(response) {
                Ok(()) => SlashResult::Reply(reply),
                Err(_) => SlashResult::Reply(
                    "授权请求已失效（可能已超时或已被处理），请在收到新卡片后重试。".to_string(),
                ),
            };
        }
    }
    drop(map);

    // No waiter for this session: the PermissionRequest hook hasn't reached us
    // yet (or already timed out), so there is nothing to reply to and we must
    // NOT stash the decision. Tell the user plainly so they can retry once the
    // permission card actually arrives, instead of silently losing the /allow.
    SlashResult::Reply(
        "未找到待处理的授权请求：授权卡片可能尚未送达或已超时，请在收到授权卡片后再回复 /allow、/always 或 /deny。".to_string(),
    )
}

const HELP_TEXT: &str = "\
/status - Show current session state
/list - List all active sessions
/switch <序号|id> - Switch to session (序号见 /list)
/pin [序号|id] - Pin current (or given) session against active drift
/unpin - Release pin, resume active drift
/change [agent] - Switch agent (list if no arg)
/skill <keyword> - Search skills by name/description
/r <text> - 记录需求灵感到 ideas.md（不发给 agent）
/mute - Mute output forwarding
/unmute - Unmute output forwarding
/full - Show last full output
/p <text> - Send prompt
/t <text> - Test (log only)
/allow - Allow permission
/deny - Deny permission
/always - Allow always
/clear - Clear session input box
/enter - Submit current input box (send Return)
/stop - Stop current session task
/radar - Rediscover running agents
/answer 1 - Single select option 1
/answer 1 3 - Multi select options 1 and 3
/answer Q2 1 - Answer question 2 in a multi-question prompt
/answer N <text> - Other / custom answer";

async fn radar(agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    for agent in agents.values() {
        agent.rediscover();
    }
    let mut rows = vec![];
    for agent in agents.values() {
        for s in agent.discover_sessions().await {
            rows.push((s.index, format!(
                "#{} [{}] {} {:?} ({})",
                s.index, s.agent, s.id, s.state, s.working_dir.clone().unwrap_or_default()
            )));
        }
    }
    if rows.is_empty() {
        SlashResult::Reply("Radar complete. No sessions found.".to_string())
    } else {
        rows.sort_unstable_by_key(|(index, _)| *index);
        let lines: Vec<String> = rows.into_iter().map(|(_, line)| line).collect();
        SlashResult::Reply(format!("Radar complete. {} session(s):\n{}", lines.len(), lines.join("\n")))
    }
}

fn search_skills(keyword: &str) -> SlashResult {
    if keyword.is_empty() {
        return SlashResult::Reply("Usage: /skill <keyword>\nSearches skill name and description".to_string());
    }
    let home = match std::env::var("HOME") {
        Ok(h) => h,
        Err(_) => return SlashResult::Reply("Cannot determine HOME".to_string()),
    };
    let claude_home = std::path::Path::new(&home).join(".claude");
    let results = search_skills_in(&claude_home, keyword);

    if results.is_empty() {
        SlashResult::Reply(format!("No skills matching \"{}\"", keyword))
    } else {
        SlashResult::Reply(format!("Found {} skill(s):\n\n{}", results.len(), results.join("\n\n")))
    }
}

fn parse_skill_frontmatter(content: &str) -> (String, String) {
    let mut name = String::new();
    let mut desc = String::new();
    if content.starts_with("---") {
        if let Some(end) = content[3..].find("---") {
            let front = &content[3..3 + end];
            for line in front.lines() {
                if let Some(v) = line.strip_prefix("name:") {
                    name = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("description:") {
                    desc = v.trim().to_string();
                }
            }
        }
    }
    (name, desc)
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let end: usize = s.char_indices().nth(max).map(|(i, _)| i).unwrap_or(s.len());
        format!("{}...", &s[..end])
    }
}

struct SkillEntry {
    display_name: String,
    description: String,
}

/// Collect all skills from the given claude home directory.
/// Searches both `<home>/skills/` (local) and `<home>/plugins/cache/` (plugin).
fn collect_skills(claude_home: &std::path::Path) -> Vec<SkillEntry> {
    let mut results = Vec::new();

    // 1. Local skills: <claude_home>/skills/<name>/SKILL.md
    let skills_dir = claude_home.join("skills");
    if let Ok(entries) = std::fs::read_dir(&skills_dir) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() { continue; }
            let skill_file = entry.path().join("SKILL.md");
            if !skill_file.exists() { continue; }
            if let Ok(content) = std::fs::read_to_string(&skill_file) {
                let (name, desc) = parse_skill_frontmatter(&content);
                let display_name = if name.is_empty() {
                    entry.file_name().to_string_lossy().to_string()
                } else {
                    name
                };
                results.push(SkillEntry { display_name, description: desc });
            }
        }
    }

    // 2. Plugin skills: <claude_home>/plugins/cache/<registry>/<pkg>/<version>/skills/<name>/SKILL.md
    let plugins_cache = claude_home.join("plugins").join("cache");
    if let Ok(registries) = std::fs::read_dir(&plugins_cache) {
        for registry in registries.flatten() {
            if !registry.path().is_dir() { continue; }
            if let Ok(pkgs) = std::fs::read_dir(registry.path()) {
                for pkg in pkgs.flatten() {
                    if !pkg.path().is_dir() { continue; }
                    let namespace = pkg.file_name().to_string_lossy().to_string();
                    if let Ok(versions) = std::fs::read_dir(pkg.path()) {
                        for version in versions.flatten() {
                            if !version.path().is_dir() { continue; }
                            let pkg_skills_dir = version.path().join("skills");
                            if let Ok(skill_entries) = std::fs::read_dir(&pkg_skills_dir) {
                                for skill_entry in skill_entries.flatten() {
                                    if !skill_entry.path().is_dir() { continue; }
                                    let skill_file = skill_entry.path().join("SKILL.md");
                                    if !skill_file.exists() { continue; }
                                    if let Ok(content) = std::fs::read_to_string(&skill_file) {
                                        let (name, desc) = parse_skill_frontmatter(&content);
                                        let skill_name = if name.is_empty() {
                                            skill_entry.file_name().to_string_lossy().to_string()
                                        } else {
                                            name
                                        };
                                        let display_name = format!("{}:{}", namespace, skill_name);
                                        results.push(SkillEntry { display_name, description: desc });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    results
}

/// Search skills by keyword using contains matching on name and description.
fn search_skills_in(claude_home: &std::path::Path, keyword: &str) -> Vec<String> {
    let keyword_lower = keyword.to_lowercase();
    let all_skills = collect_skills(claude_home);
    let mut results = Vec::new();
    for skill in all_skills {
        if skill.display_name.to_lowercase().contains(&keyword_lower)
            || skill.description.to_lowercase().contains(&keyword_lower)
        {
            results.push(format!("**{}**\n  {}", skill.display_name, truncate_str(&skill.description, 100)));
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_skill_file(dir: &std::path::Path, frontmatter: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("SKILL.md"), frontmatter).unwrap();
    }

    #[test]
    fn test_search_finds_local_skill_by_partial_name() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("skills").join("git-commit"),
            "---\nname: git-commit\ndescription: Execute git add and commit\n---\n",
        );

        let results = search_skills_in(claude_home, "git");
        assert_eq!(results.len(), 1);
        assert!(results[0].contains("git-commit"));
    }

    #[test]
    fn test_search_finds_plugin_skill_by_partial_name() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("plugins/cache/ecc-registry/ecc/1.0.0/skills/tdd-workflow"),
            "---\nname: tdd-workflow\ndescription: Test-driven development workflow\n---\n",
        );

        let results = search_skills_in(claude_home, "tdd");
        assert_eq!(results.len(), 1);
        assert!(results[0].contains("ecc:tdd-workflow"));
    }

    #[test]
    fn test_search_finds_skill_by_partial_description() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("skills").join("my-tool"),
            "---\nname: my-tool\ndescription: A tool for database migrations\n---\n",
        );

        let results = search_skills_in(claude_home, "migration");
        assert_eq!(results.len(), 1);
        assert!(results[0].contains("my-tool"));
    }

    #[test]
    fn test_search_returns_results_from_both_local_and_plugins() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("skills").join("my-review"),
            "---\nname: my-review\ndescription: Personal code review helper\n---\n",
        );
        create_skill_file(
            &claude_home.join("plugins/cache/ecc-registry/ecc/1.0.0/skills/code-review"),
            "---\nname: code-review\ndescription: Expert code review specialist\n---\n",
        );

        let results = search_skills_in(claude_home, "review");
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn test_search_case_insensitive() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("skills").join("TDD-Helper"),
            "---\nname: TDD-Helper\ndescription: Helps with TDD\n---\n",
        );

        let results = search_skills_in(claude_home, "tdd");
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn test_search_no_match_returns_empty() {
        let tmp = TempDir::new().unwrap();
        let claude_home = tmp.path();

        create_skill_file(
            &claude_home.join("skills").join("git-commit"),
            "---\nname: git-commit\ndescription: Execute git commit\n---\n",
        );

        let results = search_skills_in(claude_home, "kubernetes");
        assert!(results.is_empty());
    }

    fn question_input() -> serde_json::Value {
        serde_json::json!({
            "questions": [{
                "header": "方向",
                "question": "选哪个方向?",
                "multiSelect": false,
                "options": [
                    {"label": "补序列图", "description": "d1"},
                    {"label": "补测试章节", "description": "d2"},
                    {"label": "校对与纠错", "description": "d3"}
                ]
            }]
        })
    }

    fn q0() -> serde_json::Value {
        question_input()["questions"][0].clone()
    }

    #[test]
    fn answer_single_index_maps_to_label() {
        let (q, v) = answer_for_question(&q0(), "3", false).unwrap();
        assert_eq!(q, "选哪个方向?");
        assert_eq!(v, "校对与纠错");
    }

    #[test]
    fn answer_multi_index_joins_labels() {
        let (_, v) = answer_for_question(&q0(), "1 2", false).unwrap();
        assert_eq!(v, "补序列图, 补测试章节");
    }

    #[test]
    fn answer_custom_text_strips_index_marker() {
        // "/answer 4 自定义内容" → is_custom, value is just the free text
        let (_, v) = answer_for_question(&q0(), "4 自定义内容", true).unwrap();
        assert_eq!(v, "自定义内容");
    }

    #[test]
    fn answer_out_of_range_index_falls_back_to_text() {
        let (_, v) = answer_for_question(&q0(), "9", false).unwrap();
        assert_eq!(v, "9");
    }

    #[test]
    fn answer_non_question_returns_none() {
        let input = serde_json::json!({ "command": "ls" });
        assert!(answer_for_question(&input, "1", false).is_none());
    }

    #[test]
    fn parse_target_detects_qn_prefix() {
        assert_eq!(parse_question_target("Q2 1 3"), (Some(1), "1 3"));
        assert_eq!(parse_question_target("q4 2"), (Some(3), "2"));
    }

    #[test]
    fn parse_target_absent_returns_none() {
        assert_eq!(parse_question_target("1 3"), (None, "1 3"));
        assert_eq!(parse_question_target("3 自定义"), (None, "3 自定义"));
    }

    #[test]
    fn parse_target_q0_is_not_a_valid_target() {
        // Q0 has no question 0 (1-based), so it's treated as plain text.
        assert_eq!(parse_question_target("Q0 1"), (None, "Q0 1"));
    }

    #[test]
    fn switch_target_reads_a_bare_number() {
        assert_eq!(parse_switch_target("3"), Some(3));
        assert_eq!(parse_switch_target("12"), Some(12));
    }

    #[test]
    fn switch_target_reads_a_hash_prefixed_number() {
        assert_eq!(parse_switch_target("#3"), Some(3));
    }

    #[test]
    fn switch_target_ignores_a_hex_session_id() {
        // session id 是十六进制，"3f2a..." 以数字开头但不是序号
        assert_eq!(parse_switch_target("3f2a1b"), None);
        assert_eq!(parse_switch_target("a3f2c1"), None);
    }

    #[test]
    fn switch_target_rejects_zero_and_empty() {
        // 序号 1-based；"#0" 没有对应会话
        assert_eq!(parse_switch_target("0"), None);
        assert_eq!(parse_switch_target("#0"), None);
        assert_eq!(parse_switch_target(""), None);
        assert_eq!(parse_switch_target("#"), None);
    }

    #[test]
    fn busy_reply_names_the_session() {
        // 多窗口下不带标识的 "session is busy" 等于什么都没说
        let reply = busy_reply(3, "b7e91234", Some("/Users/x/other_proj"));
        assert!(reply.contains("#3"), "missing index: {}", reply);
        assert!(reply.contains("other_proj"), "missing project: {}", reply);
        assert!(reply.contains("#b7e912"), "missing short id: {}", reply);
    }

    #[test]
    fn busy_reply_survives_a_missing_working_dir() {
        let reply = busy_reply(1, "a3f2c1d9", None);
        assert!(reply.contains("#1"));
        assert!(reply.contains("#a3f2c1"));
    }

    #[test]
    fn list_line_starts_with_the_index() {
        let line = list_line(2, "idle", "b7e91234", Some("/Users/x/other_proj"));
        assert!(line.starts_with("#2 "), "index must lead the line: {}", line);
        assert!(line.contains("<<idle>>"));
        assert!(line.contains("other_proj · #b7e912"));
        assert!(line.contains("/Users/x/other_proj"));
    }

    #[test]
    fn pin_by_number_targets_the_session_with_that_index() {
        // 本分支教会用户"数字就是会话序号"，/pin 3 必须和 /switch 3 指同一个窗口，
        // 否则会静默绑定并固定到一个 id 以 3 开头的别的会话。
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let connector = Arc::new(crate::ClaudeCodeConnector::new("/tmp"));
            connector.handle_hook_event(crate::hook::server::HookEvent::PromptSubmit {
                session_id: "pin-by-number-target".into(),
                prompt: None,
                cwd: Some("/tmp/pin_proj".into()),
            });
            let agents: HashMap<String, Arc<dyn AgentConnector>> =
                HashMap::from([("claude-code".to_string(), connector.clone() as Arc<dyn AgentConnector>)]);
            let target = connector.discover_sessions().await
                .into_iter()
                .find(|s| s.id == "pin-by-number-target")
                .expect("session should be discoverable");

            let bindings = Arc::new(BindingStore::new());
            let result = pin(&target.index.to_string(), "chat-pin", &bindings, &agents).await;

            match result {
                SlashResult::Reply(text) => assert!(
                    text.contains(&format!("#{}", target.index)),
                    "reply should name the targeted session: {}",
                    text
                ),
                _ => panic!("expected Reply"),
            }
            let binding = bindings.get("chat-pin").expect("chat should be bound");
            assert_eq!(binding.session_id, "pin-by-number-target");
            assert!(bindings.is_pinned("chat-pin"));
        });
    }

    #[test]
    fn command_split_handles_a_newline_after_the_command() {
        // 手机端写长文必然换行。按空格切分时首个空格落在正文里，
        // 命令会被解析成 "/r\n把"，直接回 Unknown command。
        let (cmd, args) = split_command("/r\n把 session 列表改成可拖拽排序");
        assert_eq!(cmd, "/r");
        assert_eq!(args, "把 session 列表改成可拖拽排序");
    }

    #[test]
    fn command_split_preserves_interior_newlines() {
        // 多段灵感的换行是内容的一部分，不能被吃掉。
        let (cmd, args) = split_command("/r 第一行\n第二行\n第三行");
        assert_eq!(cmd, "/r");
        assert_eq!(args, "第一行\n第二行\n第三行");
    }

    #[test]
    fn command_split_still_handles_a_plain_space() {
        let (cmd, args) = split_command("/switch 3");
        assert_eq!(cmd, "/switch");
        assert_eq!(args, "3");
    }

    #[test]
    fn command_split_handles_a_bare_command() {
        let (cmd, args) = split_command("/list");
        assert_eq!(cmd, "/list");
        assert_eq!(args, "");
    }

    #[test]
    fn command_split_handles_a_tab_separator() {
        // 输入法可能插入制表符；空白就是空白。
        let (cmd, args) = split_command("/r\t灵感内容");
        assert_eq!(cmd, "/r");
        assert_eq!(args, "灵感内容");
    }

    #[test]
    fn switch_by_id_prefix_binds_matching_session() {
        // Exercises the fallback loop in resolve_session: deleting lines 151-157
        // would make /switch and /pin both return "Session not found" for any
        // non-numeric argument, breaking /switch abc123 and /pin abc123 together.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let connector = Arc::new(crate::ClaudeCodeConnector::new("/tmp"));
            // Session id starts with "faedc0" — no numeric parse, so the
            // index path returns None and the fallback must match by prefix.
            connector.handle_hook_event(crate::hook::server::HookEvent::PromptSubmit {
                session_id: "faedc0-prefix-target".into(),
                prompt: None,
                cwd: Some("/tmp/prefix_proj".into()),
            });
            let agents: HashMap<String, Arc<dyn AgentConnector>> =
                HashMap::from([("claude-code".to_string(), connector.clone() as Arc<dyn AgentConnector>)]);

            let bindings = Arc::new(BindingStore::new());
            // "faedc0" is not parseable as a number, so this must go through the fallback.
            let result = switch("faedc0", "chat-sw", &bindings, &agents).await;

            match result {
                SlashResult::Reply(text) => assert!(
                    text.contains("faedc0"),
                    "reply should name the targeted session: {}",
                    text,
                ),
                _ => panic!("expected Reply"),
            }
            let binding = bindings.get("chat-sw").expect("chat should be bound");
            assert_eq!(binding.session_id, "faedc0-prefix-target");
        });
    }

    #[test]
    fn r_command_dispatches_to_ideas_and_returns_usage_on_empty_args() {
        // Pins slash.rs line 92: deleting `"/r" => super::ideas::record(...)` from the
        // dispatch match would let this test discover the missing branch — the whole
        // "/r" feature can be silently removed and all other tests stay green.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();
            let bindings = Arc::new(BindingStore::new());
            let waiters: crate::hook::server::PermissionWaiters =
                Arc::new(tokio::sync::Mutex::new(HashMap::new()));
            let messages = Arc::new(
                super::MessageStore::open_in_memory().expect("in-memory store"),
            );

            let result = execute("/r", "chat-1", &bindings, &agents, &waiters, &messages).await;

            match result {
                SlashResult::Reply(text) => {
                    assert!(
                        text.contains("/r"),
                        "empty /r must return usage mentioning /r, got: {}",
                        text
                    );
                    // "Unknown command: /r" also contains "/r"; distinguishing ensures
                    // the test actually reaches ideas::record, not the fallback arm.
                    assert!(
                        !text.contains("Unknown command"),
                        "empty /r must return the usage hint, not 'Unknown command', got: {}",
                        text
                    );
                }
                _ => panic!("expected Reply"),
            }
        });
    }

    /// A claude-code agent holding the given sessions; `true` makes the
    /// session Busy (PromptSubmit), `false` Idle (SessionStart).
    fn cc_agent_with(
        sessions: &[(&str, bool)],
    ) -> (Arc<crate::ClaudeCodeConnector>, HashMap<String, Arc<dyn AgentConnector>>) {
        let connector = Arc::new(crate::ClaudeCodeConnector::new("/tmp"));
        for (id, busy) in sessions {
            let event = if *busy {
                crate::hook::server::HookEvent::PromptSubmit {
                    session_id: (*id).into(),
                    prompt: None,
                    cwd: Some("/tmp/proj".into()),
                }
            } else {
                crate::hook::server::HookEvent::SessionStart {
                    session_id: (*id).into(),
                    cwd: Some("/tmp/proj".into()),
                }
            };
            connector.handle_hook_event(event);
        }
        let agents: HashMap<String, Arc<dyn AgentConnector>> =
            HashMap::from([("claude-code".to_string(), connector.clone() as Arc<dyn AgentConnector>)]);
        (connector, agents)
    }

    async fn run_slash(
        chat_id: &str,
        text: &str,
        bindings: &Arc<BindingStore>,
        agents: &HashMap<String, Arc<dyn AgentConnector>>,
    ) -> SlashResult {
        let waiters: crate::hook::server::PermissionWaiters =
            Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        let messages = Arc::new(
            super::MessageStore::open_in_memory().expect("in-memory store"),
        );
        execute(text, chat_id, bindings, agents, &waiters, &messages).await
    }

    #[test]
    fn p_on_drift_only_warns_and_sends_nothing() {
        // Hook events moved active to target-bbbbbb while the chat last routed
        // to origin-aaaaaa. The prompt must not land on the drifted-to window.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("origin-aaaaaa", false), ("target-bbbbbb", false)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "origin-aaaaaa");

            let result = run_slash("chat-1", "/p hello", &bindings, &agents).await;

            match result {
                SlashResult::Reply(text) => {
                    assert!(text.contains("漂移"), "the hint must name the drift: {}", text);
                    assert!(text.contains("未发送"), "the hint must say nothing was sent: {}", text);
                    assert!(text.contains("#origin"), "the hint must name the window it was aimed at: {}", text);
                    assert!(text.contains("#target"), "the hint must name the window active drifted to: {}", text);
                    assert!(!text.contains("已发送"), "the hint must not claim the prompt was sent: {}", text);
                }
                _ => panic!("a drifted /p must reply with the hint, not inject"),
            }
            assert_eq!(
                bindings.get_last_routed("chat-1").as_deref(),
                Some("origin-aaaaaa"),
                "a refused prompt must not re-baseline the drift"
            );
        });
    }

    #[test]
    fn p_without_drift_injects() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("origin-aaaaaa", false), ("target-bbbbbb", false)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "target-bbbbbb");

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Inject { text, receipt } => {
                    assert_eq!(text, "hello");
                    assert!(receipt.contains("已发送"), "receipt: {}", receipt);
                    assert!(receipt.contains("#target"), "receipt must name the window: {}", receipt);
                }
                _ => panic!("expected Inject"),
            }
        });
    }

    #[test]
    fn p_without_a_routing_baseline_injects() {
        // The very first /p has nothing to compare against: not a drift.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("target-bbbbbb", false)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Inject { text, .. } => assert_eq!(text, "hello"),
                _ => panic!("expected Inject"),
            }
            assert_eq!(
                bindings.get_last_routed("chat-1").as_deref(),
                Some("target-bbbbbb"),
                "a sent prompt becomes the new baseline"
            );
        });
    }

    #[test]
    fn p_drift_hint_wins_over_a_busy_target() {
        // A drifted-to window is usually the busy one (that is what moved
        // active), and "busy" would hide the fact that nothing was sent.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("origin-aaaaaa", false), ("target-bbbbbb", true)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "origin-aaaaaa");

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Reply(text) => {
                    assert!(text.contains("漂移"), "expected the drift hint, got: {}", text);
                    assert!(!text.contains("正忙"), "the drift hint must win over busy: {}", text);
                }
                _ => panic!("a drifted /p must reply with the hint, not inject"),
            }
        });
    }

    #[test]
    fn p_on_a_busy_target_without_drift_still_reports_busy() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("target-bbbbbb", true)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "target-bbbbbb");

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Reply(text) => assert!(text.contains("正忙"), "expected busy reply, got: {}", text),
                _ => panic!("expected Reply"),
            }
        });
    }

    #[test]
    fn switching_to_the_drifted_session_lets_the_next_p_through() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("origin-aaaaaa", false), ("target-bbbbbb", false)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "origin-aaaaaa");

            switch("target-bbbbbb", "chat-1", &bindings, &agents).await;

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Inject { text, .. } => assert_eq!(text, "hello"),
                _ => panic!("expected Inject after an explicit /switch"),
            }
        });
    }

    #[test]
    fn pinning_the_current_session_lets_the_next_p_through() {
        // `/pin` with no argument is the user saying "stay on this window":
        // that is a re-aim, not a drift, so the next /p must go through.
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, agents) = cc_agent_with(&[("origin-aaaaaa", false), ("target-bbbbbb", false)]);
            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "target-bbbbbb");
            bindings.set_last_routed("chat-1", "origin-aaaaaa");

            match run_slash("chat-1", "/pin", &bindings, &agents).await {
                SlashResult::Reply(_) => {}
                _ => panic!("expected Reply"),
            }

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Inject { text, .. } => assert_eq!(text, "hello"),
                _ => panic!("expected Inject after /pin"),
            }
        });
    }

    #[test]
    fn changing_agent_lets_the_next_p_through() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, mut agents) = cc_agent_with(&[("origin-aaaaaa", false)]);
            let pi = Arc::new(crate::PiConnector::new());
            pi.handle_hook_event(crate::hook::server::HookEvent::PiSessionStart {
                session_id: "pi-1".into(),
                cwd: Some("/tmp/pi_proj".into()),
                pid: None,
                inject_port: None,
            });
            agents.insert("pi".to_string(), pi as Arc<dyn AgentConnector>);

            let bindings = Arc::new(BindingStore::new());
            bindings.bind("chat-1", "claude-code", "origin-aaaaaa");
            bindings.set_last_routed("chat-1", "origin-aaaaaa");

            match run_slash("chat-1", "/change pi", &bindings, &agents).await {
                SlashResult::BindingChanged { .. } => {}
                _ => panic!("expected BindingChanged"),
            }

            match run_slash("chat-1", "/p hello", &bindings, &agents).await {
                SlashResult::Inject { text, .. } => assert_eq!(text, "hello"),
                _ => panic!("expected Inject after /change"),
            }
        });
    }
}

async fn clear_input(chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    if let Some(agent) = agents.get(&binding.agent_id) {
        // Ctrl+C discards current input in Claude Code
        match agent.inject_input(&binding.session_id, "\x03").await {
            Ok(_) => SlashResult::Reply("Input cleared".to_string()),
            Err(e) => SlashResult::Reply(format!("Clear failed: {}", e)),
        }
    } else {
        SlashResult::Reply("Agent not found".to_string())
    }
}

/// `/enter` sends a bare Return keystroke to the bound session, submitting
/// whatever is already in its input box. Useful when the input was populated
/// out-of-band and only needs a final submit.
async fn enter(chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    if let Some(agent) = agents.get(&binding.agent_id) {
        match agent.inject_input(&binding.session_id, "\r").await {
            Ok(_) => SlashResult::Reply("Enter sent".to_string()),
            Err(e) => SlashResult::Reply(format!("Enter failed: {}", e)),
        }
    } else {
        SlashResult::Reply("Agent not found".to_string())
    }
}

async fn stop_session(chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    if let Some(agent) = agents.get(&binding.agent_id) {
        // Escape key to interrupt Claude Code
        match agent.inject_input(&binding.session_id, "\x1b").await {
            Ok(_) => SlashResult::Reply("Stop signal sent".to_string()),
            Err(e) => SlashResult::Reply(format!("Stop failed: {}", e)),
        }
    } else {
        SlashResult::Reply("Agent not found".to_string())
    }
}

async fn change_agent(args: &str, chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    if args.is_empty() {
        let current = bindings.get(chat_id).map(|b| b.agent_id.clone()).unwrap_or_default();
        let mut lines = vec![format!("Current agent: {}", if current.is_empty() { "none" } else { &current })];
        lines.push("Available agents:".to_string());
        for id in agents.keys() {
            let marker = if *id == current { " *" } else { "" };
            lines.push(format!("  - {}{}", id, marker));
        }
        return SlashResult::Reply(lines.join("\n"));
    }
    let target = args.trim();
    if !agents.contains_key(target) {
        return SlashResult::Reply(format!("Agent not found: {}\nAvailable: {}", target, agents.keys().cloned().collect::<Vec<_>>().join(", ")));
    }
    // Rebind to first session of the new agent. An explicit /change is a
    // re-aim, so it also resets the drift baseline /p compares against.
    let agent = &agents[target];
    let sessions = agent.discover_sessions().await;
    if let Some(first) = sessions.first() {
        bindings.bind(chat_id, target, &first.id);
        bindings.set_last_routed(chat_id, &first.id);
        let reply = format!("Switched to agent: {}\nSession: {} ({})", target, first.id, first.working_dir.clone().unwrap_or_default());
        SlashResult::BindingChanged { reply, session_id: first.id.clone() }
    } else {
        bindings.bind(chat_id, target, "");
        bindings.set_last_routed(chat_id, "");
        SlashResult::Reply(format!("Switched to agent: {} (no active sessions)", target))
    }
}

/// `/answer 1` / `/answer 1 3` / `/answer 3 文本` answers the first question.
/// `/answer Q2 1` / `/answer Q4 1 2` answers a specific question in a
/// multi-question prompt; answers accumulate until every question is filled,
/// then the response is sent to Claude Code.
async fn answer_question(
    args: &str,
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    waiters: &PermissionWaiters,
) -> SlashResult {
    if args.is_empty() {
        return SlashResult::Reply(ANSWER_USAGE.to_string());
    }

    // Detect a leading QN target (case-insensitive): "/answer Q2 1 3".
    let trimmed = args.trim();
    let (target_idx, rest) = parse_question_target(trimmed);
    let rest = rest.trim();
    if rest.is_empty() {
        return SlashResult::Reply(ANSWER_USAGE.to_string());
    }

    let first_tok = rest.split_whitespace().next().unwrap_or("");
    if first_tok.parse::<u32>().is_err() {
        return SlashResult::Reply(ANSWER_USAGE.to_string());
    }

    // Split the remainder into "all numeric indices" (single/multi select) vs
    // "first token + free text" (Other).
    let toks: Vec<&str> = rest.split(|c: char| c == ',' || c == ' ')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let (answer_text, is_custom) = if toks.iter().all(|t| t.parse::<u32>().is_ok()) {
        (toks.join(" "), false)
    } else {
        // Other: first token is index marker, the rest is verbatim text.
        let parts: Vec<&str> = rest.splitn(2, ' ').collect();
        (rest.to_string(), parts.len() == 2)
    };

    let binding = match bindings.get(chat_id) {
        Some(b) => b,
        None => return SlashResult::Reply("No session bound".to_string()),
    };
    let session_prefix = format!("{}:", binding.session_id);
    let mut map = waiters.lock().await;
    let key = match map.keys().find(|k| k.contains(&session_prefix)).cloned() {
        Some(k) => k,
        None => {
            drop(map);
            return SlashResult::Inject { text: answer_text, receipt: "Answered".to_string() };
        }
    };

    let entry = map.get_mut(&key).unwrap();
    let questions = entry.input.get("questions").and_then(|v| v.as_array()).cloned();
    let questions = match questions {
        Some(q) if !q.is_empty() => q,
        _ => {
            // Not an AskUserQuestion — legacy passthrough to CC as a single allow.
            let e = map.remove(&key).unwrap();
            let _ = e.sender.send(PermissionResponse::allow_with(None, None));
            drop(map);
            return SlashResult::Reply(format!("Answered: {}", answer_text));
        }
    };

    let q_idx = target_idx.unwrap_or(0);
    if q_idx >= questions.len() {
        return SlashResult::Reply(format!("无效问题号 Q{}，本提示共 {} 个问题", q_idx + 1, questions.len()));
    }

    let (question_text, value) = match answer_for_question(&questions[q_idx], &answer_text, is_custom) {
        Some(pair) => pair,
        None => return SlashResult::Reply("无法解析该问题，请改用桌面弹窗".to_string()),
    };
    entry.pending_answers.insert(question_text, value);

    // Which questions are still unanswered?
    let answered: std::collections::HashSet<&String> = entry.pending_answers.keys().collect();
    let missing: Vec<usize> = questions.iter().enumerate()
        .filter(|(_, q)| {
            q.get("question").and_then(|v| v.as_str())
                .map(|qt| !answered.contains(&qt.to_string()))
                .unwrap_or(false)
        })
        .map(|(i, _)| i + 1)
        .collect();

    if missing.is_empty() {
        // All answered — send to CC and clear the waiter.
        let entry = map.remove(&key).unwrap();
        let answers = serde_json::Value::Object(
            entry.pending_answers.iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
                .collect(),
        );
        // updatedInput must satisfy AskUserQuestion's input schema, which
        // requires the original `questions` array. Echo it back alongside the
        // answers, otherwise CC rejects the override with a schema error.
        let updated_input = serde_json::json!({
            "questions": questions,
            "answers": answers,
        });
        let _ = entry.sender.send(PermissionResponse::allow_with(Some(updated_input.clone()), None));
        drop(map);
        SlashResult::Reply(format!("Answered: {}", updated_input.get("answers").unwrap()))
    } else {
        let progress = format!(
            "已记录 Q{}。还需回答：{}（用 /answer Q<号> <选项> 继续）",
            q_idx + 1,
            missing.iter().map(|n| format!("Q{}", n)).collect::<Vec<_>>().join(" "),
        );
        drop(map);
        SlashResult::Reply(progress)
    }
}

/// Parse a `/switch` argument as a session number: `3` or `#3`.
///
/// Returns `None` for anything that is not a plain 1-based number, including
/// hex session ids that merely start with a digit (`3f2a1b`) — those must still
/// fall through to prefix matching.
fn parse_switch_target(args: &str) -> Option<u32> {
    let digits = args.trim().strip_prefix('#').unwrap_or(args.trim());
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|n| *n >= 1)
}

/// The reply for a `/p` aimed at a session that is still working. Names the
/// session: with several windows open, an unqualified "busy" says nothing.
fn busy_reply(index: u32, session_id: &str, working_dir: Option<&str>) -> String {
    format!(
        "⏳ [{}] 正忙，请等待空闲后再发送",
        super::label::indexed_label(index, session_id, working_dir)
    )
}

/// One `/list` row, led by the session number the user types into `/switch`.
/// Replaces the old `==》` marker: the number carries the same "this is a row"
/// signal and is actionable, so keeping both would just be noise.
fn list_line(index: u32, state: &str, session_id: &str, working_dir: Option<&str>) -> String {
    format!(
        "#{}  <<{}>>  {}  ({})",
        index,
        state,
        super::label::window_label(session_id, working_dir),
        working_dir.unwrap_or_default(),
    )
}

const ANSWER_USAGE: &str = "用法: /answer N（单选）, /answer N M（多选）, /answer N 文本（Other）; 多问题用 /answer Q2 1";

/// Parse an optional leading "QN" / "qN" target. Returns (Some(0-based idx), remainder)
/// or (None, original) when no target prefix is present.
fn parse_question_target(s: &str) -> (Option<usize>, &str) {
    let mut it = s.splitn(2, char::is_whitespace);
    let head = it.next().unwrap_or("");
    if (head.starts_with('Q') || head.starts_with('q')) && head.len() > 1 {
        if let Ok(n) = head[1..].parse::<usize>() {
            if n >= 1 {
                return (Some(n - 1), it.next().unwrap_or(""));
            }
        }
    }
    (None, s)
}

/// Resolve one question's answer: map numeric indices to option labels (multi
/// joined with ", "), or use custom text verbatim. Returns (question_text, value).
fn answer_for_question(q: &serde_json::Value, answer_text: &str, is_custom: bool) -> Option<(String, String)> {
    let question = q.get("question").and_then(|v| v.as_str())?;
    let options = q.get("options").and_then(|v| v.as_array());

    let value = if is_custom {
        // Drop the leading index marker, keep the free text.
        answer_text.splitn(2, ' ').nth(1).unwrap_or(answer_text).trim().to_string()
    } else {
        let labels: Vec<String> = answer_text
            .split_whitespace()
            .filter_map(|t| t.parse::<usize>().ok())
            .filter_map(|idx| {
                options
                    .and_then(|opts| opts.get(idx.checked_sub(1)?))
                    .and_then(|o| o.get("label"))
                    .and_then(|l| l.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        if labels.is_empty() { answer_text.to_string() } else { labels.join(", ") }
    };

    Some((question.to_string(), value))
}
