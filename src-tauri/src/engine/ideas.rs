//! Capturing product ideas typed on a phone.
//!
//! An idea sent with `/p` would be handed to the agent as a task; an idea kept
//! anywhere else is outside cc-remote and has to be hunted down back at the
//! desk. `/r` writes it to a single Markdown file with the time and — when the
//! chat is bound to a session — the project it was thought up against.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Local};

use crate::agent::AgentConnector;
use super::router::BindingStore;
use super::slash::SlashResult;

/// Heading timestamp format. Local time, not UTC: this file is read by a human
/// who would otherwise convert every entry in their head.
const TIMESTAMP: &str = "%Y-%m-%d %H:%M:%S";

/// Render one entry, ending in exactly one newline.
///
/// Any line in the body that could be parsed as an ATX `##` heading is
/// escaped with a leading backslash: `\## title`. A plain space-indent does
/// not work because CommonMark allows up to 3 leading spaces before the
/// `##` marker and still treats the line as a heading.
///
/// Patterns escaped (exactly two hashes, `##`):
///   - `## text`       (space after hashes)
///   - `##\ttext`      (tab after hashes)
///   - ` ## text`      (1–3 leading spaces, space or tab after hashes)
///
/// Lines starting with `#` or `###` (or more) are left alone — only `##`
/// is the entry-heading marker this file uses, so escaping others would
/// mangle ordinary Markdown the user wrote on purpose.
///
/// The output always ends in exactly one `\n`. `append` relies on this when
/// deciding how many newlines to insert between entries.
pub(crate) fn format_entry(
    now: DateTime<Local>,
    project: Option<&str>,
    text: &str,
) -> String {
    let stamp = now.format(TIMESTAMP);
    let heading = match project {
        Some(p) => format!("## {} · {}", stamp, p),
        None => format!("## {}", stamp),
    };
    let body = text.trim();
    // Escape every line that CommonMark would parse as a ## heading:
    // - optional leading spaces (0–3), then "##", then space or tab.
    // A backslash before the first "#" truly stops heading parsing;
    // a space-indent does not (≤3 spaces is still a valid ATX heading).
    let body = body
        .lines()
        .map(|line| {
            let trimmed = line.trim_start_matches(' ');
            let leading = line.len() - trimmed.len();
            // CommonMark: up to 3 leading spaces, then ## followed by space or tab.
            if leading <= 3
                && (trimmed.starts_with("## ") || trimmed.starts_with("##\t"))
            {
                format!("\\{}", line)
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}\n\n{}\n", heading, body)
}

/// Append an entry, creating the file and its parent directory if needed.
///
/// Entries are separated by a blank line. Errors are returned rather than
/// logged: an idea the user believes was saved but was not is invisible.
///
/// This file is edited by hand (it is a notes file), so we read the actual
/// last byte rather than inferring a trailing newline from the file length:
/// a hand edit that drops the final `\n` must still produce a blank line
/// between entries, not a merged heading.
pub(crate) fn append(path: &Path, entry: &str) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败: {}", parent.display(), e))?;
    }

    // Determine what prefix is needed before `entry`:
    //   - empty file (or new file): none
    //   - file ends in `\n`: one extra `\n` to produce a blank line
    //   - file does not end in `\n`: `\n\n` to close the previous line and blank
    let prefix: &str = {
        // Open for read to inspect the last byte, then fall through to the
        // append open below.
        match std::fs::OpenOptions::new().read(true).open(path) {
            Err(_) => "",  // file does not yet exist
            Ok(mut f) => {
                let len = f.seek(SeekFrom::End(0))
                    .map_err(|e| format!("定位 {} 失败: {}", path.display(), e))?;
                if len == 0 {
                    ""
                } else {
                    f.seek(SeekFrom::End(-1))
                        .map_err(|e| format!("定位 {} 失败: {}", path.display(), e))?;
                    let mut buf = [0u8; 1];
                    f.read_exact(&mut buf)
                        .map_err(|e| format!("读取 {} 失败: {}", path.display(), e))?;
                    if buf[0] == b'\n' { "\n" } else { "\n\n" }
                }
            }
        }
    };

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("打开 {} 失败: {}", path.display(), e))?;
    let payload = format!("{}{}", prefix, entry);
    file.write_all(payload.as_bytes())
        .map_err(|e| format!("写入 {} 失败: {}", path.display(), e))
}

/// Where ideas are kept: alongside the app's own config, so there is one
/// cc-remote directory rather than two.
pub(crate) fn ideas_path() -> Option<PathBuf> {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join(".cc-remote").join("ideas.md"))
}

const USAGE: &str = "用法: /r <需求灵感>，将带时间戳追加到 ideas.md";

/// `/r <text>` — record an idea. Does not touch any agent session.
pub(crate) async fn record(
    args: &str,
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
) -> SlashResult {
    let Some(path) = ideas_path() else {
        return SlashResult::Reply("❌ 记录失败：无法定位主目录，请重发".to_string());
    };
    record_to(args, chat_id, bindings, agents, &path).await
}

/// The testable half: same logic against an explicit path, so tests never write
/// the user's real `~/.cc-remote/ideas.md`.
pub(crate) async fn record_to(
    args: &str,
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
    path: &Path,
) -> SlashResult {
    if args.trim().is_empty() {
        return SlashResult::Reply(USAGE.to_string());
    }
    let project = bound_project(chat_id, bindings, agents).await;
    let entry = format_entry(Local::now(), project.as_deref(), args);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());
    match append(path, &entry) {
        Ok(()) => SlashResult::Reply(format!("✅ 已记录 {}", name)),
        Err(e) => SlashResult::Reply(format!("❌ 记录失败：{}，请重发", e)),
    }
}

/// Project name of the session this chat is bound to, if it is still running.
/// `None` covers all three "no context" cases — no binding, the agent is gone,
/// the session ended — which are ordinary for `/r`, not errors.
async fn bound_project(
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
) -> Option<String> {
    let binding = bindings.get(chat_id)?;
    let agent = agents.get(&binding.agent_id)?;
    let dir = agent
        .discover_sessions()
        .await
        .into_iter()
        .find(|s| s.id == binding.session_id)?
        .working_dir?;
    let trimmed = dir.trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// 固定时钟，让格式化断言不依赖运行时刻。
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
    }

    #[test]
    fn entry_with_a_project_names_it_in_the_heading() {
        let entry = format_entry(
            at(2026, 7, 30, 21, 40, 32),
            Some("cc_remote_seamless"),
            "把 session 列表改成可拖拽排序",
        );
        assert_eq!(
            entry,
            "## 2026-07-30 21:40:32 · cc_remote_seamless\n\n把 session 列表改成可拖拽排序\n"
        );
    }

    #[test]
    fn entry_without_a_project_falls_back_to_the_timestamp_alone() {
        // /r 不要求先绑定会话，所以"没有项目"是正常路径，不是异常。
        let entry = format_entry(at(2026, 7, 30, 22, 3, 11), None, "考虑支持 Windows 的注入");
        assert_eq!(entry, "## 2026-07-30 22:03:11\n\n考虑支持 Windows 的注入\n");
    }

    #[test]
    fn entry_preserves_interior_newlines() {
        // 多段灵感的换行是内容的一部分。
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "第一段\n\n第二段");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n第一段\n\n第二段\n");
    }

    #[test]
    fn entry_trims_surrounding_whitespace_from_the_body() {
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "  灵感  \n");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n灵感\n");
    }

    #[test]
    fn a_body_that_starts_with_a_heading_marker_cannot_forge_an_entry() {
        // 正文以 "## " 开头会被读成新条目标题，把一条灵感伪装成两条。
        // 反斜杠转义真正阻止 CommonMark 标题解析（空格缩进不行，≤3 空格仍是合法标题）。
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "## 伪标题\n正文");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n\\## 伪标题\n正文\n");
    }

    #[test]
    fn three_space_indented_heading_marker_is_escaped() {
        // Catches: only `## ` at column 0 was escaped; CommonMark allows up to 3
        // leading spaces before `##` and still parses it as a heading — so
        // `   ## x` would slip through without this branch.
        // Note: format_entry trims the outer body; an interior line keeps its spaces.
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "背景\n   ## x\n正文");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n背景\n\\   ## x\n正文\n");
    }

    #[test]
    fn tab_after_hashes_is_also_escaped() {
        // Catches: only `## ` (space) was matched; `##\t` is also a valid ATX
        // heading in CommonMark and would be missed by a starts_with("## ") check.
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "##\ttab heading");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n\\##\ttab heading\n");
    }

    #[test]
    fn append_creates_the_file_and_its_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ideas.md");

        append(&path, "## t\n\n第一条\n").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "## t\n\n第一条\n");
    }

    #[test]
    fn append_adds_to_existing_content_instead_of_replacing_it() {
        // 覆盖会静默销毁此前记下的每一条灵感。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");

        append(&path, "## t1\n\n第一条\n").unwrap();
        append(&path, "## t2\n\n第二条\n").unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("第一条"), "第一条被覆盖了:\n{}", after);
        assert!(after.contains("第二条"));
        assert!(after.find("第一条").unwrap() < after.find("第二条").unwrap(), "顺序颠倒");
    }

    #[test]
    fn append_separates_entries_with_a_blank_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");

        append(&path, "## t1\n\n第一条\n").unwrap();
        append(&path, "## t2\n\n第二条\n").unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## t1\n\n第一条\n\n## t2\n\n第二条\n"
        );
    }

    #[test]
    fn append_reports_an_unwritable_path_instead_of_swallowing_it() {
        // 静默失败最糟：用户以为存下了，其实什么都没有。
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "not a directory").unwrap();
        // 把一个普通文件当目录用，创建父目录必然失败。
        let path = blocker.join("ideas.md");

        let result = append(&path, "## t\n\n内容\n");

        assert!(result.is_err(), "写入失败必须回报");
    }

    // --- FINDING 1: interior ## lines must also be escaped ---

    #[test]
    fn interior_heading_marker_is_also_escaped() {
        // Catches: only the first line was escaped; an interior `## ` would be
        // parsed as a new entry heading, splitting one idea into two.
        let entry = format_entry(
            at(2026, 7, 30, 9, 5, 0),
            None,
            "背景\n## 一、现状\n正文",
        );
        assert_eq!(
            entry,
            "## 2026-07-30 09:05:00\n\n背景\n\\## 一、现状\n正文\n"
        );
    }

    #[test]
    fn multiple_interior_heading_markers_are_all_escaped() {
        // Catches: only one `## ` line was escaped; several would leave later
        // lines unescaped, still corrupting the file.
        let entry = format_entry(
            at(2026, 7, 30, 9, 5, 0),
            None,
            "背景\n## 一、现状\n中间\n## 二、问题\n结论",
        );
        assert_eq!(
            entry,
            "## 2026-07-30 09:05:00\n\n背景\n\\## 一、现状\n中间\n\\## 二、问题\n结论\n"
        );
    }

    #[test]
    fn single_and_triple_hash_lines_are_left_alone() {
        // Catches: over-eager escaping of `#` or `###` would mangle ordinary
        // Markdown the user wrote on purpose; only `## ` is the heading marker.
        let entry = format_entry(
            at(2026, 7, 30, 9, 5, 0),
            None,
            "# 一级\n### 三级\n## 二级",
        );
        assert_eq!(
            entry,
            "## 2026-07-30 09:05:00\n\n# 一级\n### 三级\n\\## 二级\n"
        );
    }

    // --- FINDING 2: blank-line separation must hold even without trailing newline ---

    #[test]
    fn append_still_separates_with_blank_line_when_file_does_not_end_in_newline() {
        // Catches: using file length > 0 to infer a trailing newline; a hand-
        // edited file that drops the final `\n` would produce one newline instead
        // of a blank line, running two headings together.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        // Write content that does NOT end in a newline, simulating a hand edit.
        std::fs::write(&path, "## t1\n\n第一条").unwrap();

        append(&path, "## t2\n\n第二条\n").unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "## t1\n\n第一条\n\n## t2\n\n第二条\n");
    }

    #[test]
    fn append_to_empty_file_does_not_start_with_stray_blank_line() {
        // Catches: inserting a leading newline for a 0-byte file, which would
        // put a blank line before the first heading.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        std::fs::write(&path, "").unwrap(); // exists but empty

        append(&path, "## t\n\n第一条\n").unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## t\n\n第一条\n"
        );
    }

    use crate::agent::AgentConnector;
    use crate::agent::claude_code::ClaudeCodeConnector;
    use crate::engine::router::BindingStore;
    use crate::engine::slash::SlashResult;
    use crate::hook::server::HookEvent;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn reply_of(result: SlashResult) -> String {
        match result {
            SlashResult::Reply(text) => text,
            _ => panic!("/r 只应回复，不应注入或改绑定"),
        }
    }

    #[tokio::test]
    async fn empty_args_replies_with_usage() {
        let bindings = Arc::new(BindingStore::new());
        let agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();

        let reply = reply_of(record("", "chat_1", &bindings, &agents).await);

        assert!(reply.contains("/r"), "用法提示要说明怎么用: {}", reply);
    }

    #[tokio::test]
    async fn a_bound_session_puts_its_project_in_the_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        let connector = Arc::new(ClaudeCodeConnector::new("/tmp"));
        connector.handle_hook_event(HookEvent::PromptSubmit {
            session_id: "idea-sess".into(),
            prompt: None,
            cwd: Some("/Volumes/green/project/cc_remote_seamless".into()),
        });
        let mut agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();
        agents.insert("claude-code".to_string(), connector);
        let bindings = Arc::new(BindingStore::new());
        bindings.bind("chat_1", "claude-code", "idea-sess");

        let reply = reply_of(
            record_to("多窗口时给会话上色", "chat_1", &bindings, &agents, &path).await,
        );

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("· cc_remote_seamless"), "缺项目名:\n{}", saved);
        assert!(saved.contains("多窗口时给会话上色"));
        assert!(reply.contains("ideas.md"), "回执要带文件名: {}", reply);
    }

    #[tokio::test]
    async fn no_binding_still_records_without_a_project() {
        // /r 不要求先绑定会话，未绑定时只是少了项目名，不该失败。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        let bindings = Arc::new(BindingStore::new());
        let agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();

        let reply = reply_of(record_to("随手一想", "chat_1", &bindings, &agents, &path).await);

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("随手一想"));
        assert!(!saved.contains(" · "), "未绑定不该有项目名:\n{}", saved);
        assert!(reply.starts_with("✅"), "应报告成功: {}", reply);
    }

    #[tokio::test]
    async fn a_binding_whose_session_vanished_records_without_a_project() {
        // 绑定还在但会话已退出：拿不到 working_dir，退化成只记时间。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        let connector = Arc::new(ClaudeCodeConnector::new("/tmp"));
        let mut agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();
        agents.insert("claude-code".to_string(), connector);
        let bindings = Arc::new(BindingStore::new());
        bindings.bind("chat_1", "claude-code", "gone-sess");

        let reply = reply_of(record_to("灵感", "chat_1", &bindings, &agents, &path).await);

        assert!(std::fs::read_to_string(&path).unwrap().contains("灵感"));
        assert!(reply.starts_with("✅"));
    }

    #[tokio::test]
    async fn a_write_failure_is_reported_not_swallowed() {
        // 用户以为存下了、其实没存，是这条命令最坏的失败方式。
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "not a directory").unwrap();
        let path = blocker.join("ideas.md");
        let bindings = Arc::new(BindingStore::new());
        let agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();

        let reply = reply_of(record_to("会写失败的灵感", "chat_1", &bindings, &agents, &path).await);

        assert!(reply.starts_with("❌"), "写盘失败必须回报: {}", reply);
        assert!(reply.contains("重发"), "要告诉用户下一步: {}", reply);
    }

    #[tokio::test]
    async fn empty_args_returns_usage_and_does_not_create_the_file() {
        // Catches: spec requires empty args to reply with usage AND not write the
        // file. The "not write" half was untested; a future refactor that moved the
        // is_empty check after the path-open call would pass all prior tests but
        // create an empty file (or truncate whatever was there).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ideas.md");
        let bindings = Arc::new(BindingStore::new());
        let agents: HashMap<String, Arc<dyn AgentConnector>> = HashMap::new();

        let reply = reply_of(record_to("", "chat_1", &bindings, &agents, &path).await);

        assert!(reply.contains("/r"), "空参数应返回用法提示: {}", reply);
        assert!(!path.exists(), "空参数不应创建文件");
    }
}
