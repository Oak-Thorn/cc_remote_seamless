# `/r` 需求灵感速记命令 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 新增 `/r <文本>` 命令，把手机端发来的需求灵感带时间戳与项目名追加到 `~/.cc-remote/ideas.md`，不触碰任何 agent 会话。

**Architecture:** 新增 `src-tauri/src/engine/ideas.rs`，把"格式化一条条目"（纯函数）与"追加到文件"（副作用）分开，命令入口只做参数校验、项目名解析和错误回执。`slash.rs` 只加一行分发与一行帮助文本。另外先修一处前置缺陷：命令解析按首个空格切分，导致手机端换行发送的多行消息被解析成错误命令 —— 这是 `/r` 的主要使用路径。

**Tech Stack:** Rust（Tauri 2、chrono 0.4 的 `Local` 时钟、tempfile 做测试隔离）

## Global Constraints

- 命令名 `/r`；不要求先绑定会话。
- 目标文件 `~/.cc-remote/ideas.md`（复用现有配置目录，不新建 `~/cc_remote`）。
- 时间戳用**本机时间**，格式 `YYYY-MM-DD HH:MM:SS`。不用 UTC。
- 条目标题格式：`## <时间戳> · <项目名>`，未绑定或会话已消失时退化为 `## <时间戳>`。分隔符是 U+00B7 中点，两侧各一个空格 —— 与 `engine/label.rs` 一致，从本计划复制，不要重新输入。
- 正文原样保留，包括换行。
- 写盘失败必须回报给用户，绝不静默。成功回执 `✅ 已记录 ideas.md`，失败回执 `❌ 记录失败：<原因>，请重发`。
- 空参数回用法提示且不写文件。
- 不做标签、分类、搜索、编辑、删除，不按日期或项目分文件。
- Commit 信息格式 `<type>: <description>`，type ∈ feat / fix / refactor / docs / test / chore。
- Rust 测试用 `cargo test`（在 `src-tauri/` 目录下执行）。前端不涉及。

---

## File Structure

**新建：**
- `src-tauri/src/engine/ideas.rs` — 灵感速记的全部逻辑（格式化、追加、命令入口）

**修改：**
- `src-tauri/src/engine/slash.rs:27-31` — 命令切分改为按首个空白字符
- `src-tauri/src/engine/slash.rs:34-82` — 分发加 `"/r"`
- `src-tauri/src/engine/slash.rs`（`HELP_TEXT`）— 加一行
- `src-tauri/src/engine/mod.rs:1-4` — `pub mod ideas;`
- `docs/slash-commands.md` — 命令表加一行

任务顺序：Task 1 先修多行解析缺陷（`/r` 依赖它才能在手机上用）；Task 2 建纯函数与文件写入；Task 3 接线命令入口与文档。

---

### Task 1: 命令解析支持多行消息

**Files:**
- Modify: `src-tauri/src/engine/slash.rs:27-31`（`execute` 的切分逻辑）

**Interfaces:**
- Consumes: 无
- Produces: `execute` 对 `"/cmd\n多行正文"` 的解析行为 —— `cmd` 为 `/cmd`，`args` 为完整正文（首尾 trim，内部换行保留）

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/engine/slash.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
    /// 提取 `execute` 的切分逻辑用于断言。`execute` 本身需要 agents/bindings/
    /// waiters 才能调用，而这里要验证的只是"命令与参数怎么分开"。
    fn split_command(text: &str) -> (&str, &str) {
        let text = text.trim();
        match text.find(char::is_whitespace) {
            Some(i) => (&text[..i], text[i..].trim()),
            None => (text, ""),
        }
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
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib engine::slash::tests::command_split`
Expected: 编译失败，`cannot find function 'split_command' in this scope`

（注：测试里的 `split_command` 是待建的被测函数，Step 3 会把它从测试模块搬到生产代码。）

- [ ] **Step 3: 写实现**

在 `src-tauri/src/engine/slash.rs` 中，`pub async fn execute` **之前**插入生产版本：

```rust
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
```

把 `execute` 里的切分（现 27-31 行）替换为：

```rust
    let (cmd, args) = split_command(text);
```

注意 `execute` 原本第一行是 `let text = text.trim();` —— `split_command` 内部已 trim，那一行删掉，否则是重复劳动。删掉后 `text` 参数直接传给 `split_command`。

然后从测试模块里删掉刚才那个本地 `fn split_command` 副本 —— 测试改为调用生产函数（同一文件的 `mod tests` 用 `use super::*` 就能访问）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib engine::slash && cargo build`
Expected: 新增 5 个测试全绿，`slash.rs` 原有测试全部仍通过，`cargo build` 成功

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/engine/slash.rs
git commit -m "fix: 命令按首个空白切分，支持手机端换行发送的多行消息"
```

---

### Task 2: 条目格式化与文件追加

**Files:**
- Create: `src-tauri/src/engine/ideas.rs`
- Modify: `src-tauri/src/engine/mod.rs:1-4`（模块声明）

**Interfaces:**
- Consumes: `chrono::{DateTime, Local}`（`Cargo.toml` 已有 `chrono = "0.4"`）
- Produces:
  - `pub(crate) fn format_entry(now: DateTime<Local>, project: Option<&str>, text: &str) -> String`
  - `pub(crate) fn append(path: &Path, entry: &str) -> Result<(), String>`

- [ ] **Step 1: 写失败测试**

创建 `src-tauri/src/engine/ideas.rs`，只写测试模块：

```rust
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
        // 缩进一格即可，Markdown 渲染几乎不变，而结构不再被破坏。
        let entry = format_entry(at(2026, 7, 30, 9, 5, 0), None, "## 伪标题\n正文");
        assert_eq!(entry, "## 2026-07-30 09:05:00\n\n ## 伪标题\n正文\n");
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
}
```

在 `src-tauri/src/engine/mod.rs` 顶部模块声明区，`pub mod label;` **之前**加：

```rust
pub mod ideas;
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib engine::ideas`
Expected: 编译失败，`cannot find function 'format_entry'` / `'append'`

- [ ] **Step 3: 写实现**

在 `src-tauri/src/engine/ideas.rs` 的测试模块**之前**插入：

```rust
//! Capturing product ideas typed on a phone.
//!
//! An idea sent with `/p` would be handed to the agent as a task; an idea kept
//! anywhere else is outside cc-remote and has to be hunted down back at the
//! desk. `/r` writes it to a single Markdown file with the time and — when the
//! chat is bound to a session — the project it was thought up against.

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

/// Heading timestamp format. Local time, not UTC: this file is read by a human
/// who would otherwise convert every entry in their head.
const TIMESTAMP: &str = "%Y-%m-%d %H:%M:%S";

/// Render one entry, ending in a single newline.
///
/// A body beginning with `## ` is indented one space: left alone it would be
/// read back as a new entry heading, splitting one idea into two.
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
    let body = if body.starts_with("## ") {
        format!(" {}", body)
    } else {
        body.to_string()
    };
    format!("{}\n\n{}\n", heading, body)
}

/// Append an entry, creating the file and its parent directory if needed.
///
/// Entries are separated by a blank line. Errors are returned rather than
/// logged: an idea the user believes was saved but was not is invisible.
pub(crate) fn append(path: &Path, entry: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败: {}", parent.display(), e))?;
    }
    let existing = std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("打开 {} 失败: {}", path.display(), e))?;
    let payload = if existing {
        format!("\n{}", entry)
    } else {
        entry.to_string()
    };
    file.write_all(payload.as_bytes())
        .map_err(|e| format!("写入 {} 失败: {}", path.display(), e))
}

/// Where ideas are kept: alongside the app's own config, so there is one
/// cc-remote directory rather than two.
pub(crate) fn ideas_path() -> Option<PathBuf> {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join(".cc-remote").join("ideas.md"))
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib engine::ideas && cargo build`
Expected: 9 个测试全绿，`cargo build` 成功。`ideas_path` 此刻还没有调用者，但它是 `pub(crate)`，不会触发 dead-code 警告。

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/engine/ideas.rs src-tauri/src/engine/mod.rs
git commit -m "feat: 灵感条目的格式化与文件追加"
```

---

### Task 3: `/r` 命令接线

**Files:**
- Modify: `src-tauri/src/engine/ideas.rs`（新增 `record`）
- Modify: `src-tauri/src/engine/slash.rs`（分发、`HELP_TEXT`）
- Modify: `docs/slash-commands.md`

**Interfaces:**
- Consumes: `format_entry`、`append`、`ideas_path`（Task 2）；`split_command`（Task 1）；`slash::SlashResult`；`engine::router::BindingStore`；`crate::agent::AgentConnector`
- Produces: `pub(crate) async fn record(args: &str, chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult`

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/engine/ideas.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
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
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib engine::ideas`
Expected: 编译失败，`cannot find function 'record'` / `'record_to'`

- [ ] **Step 3: 写实现**

在 `src-tauri/src/engine/ideas.rs` 中 `ideas_path` 之后插入。注意分成 `record`（解析真实路径）与 `record_to`（接收路径），后者才可测 —— 否则测试会写用户真实的 `~/.cc-remote/ideas.md`：

```rust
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
```

同时把文件顶部的 use 补齐（替换 Task 2 写下的那三行 use）：

```rust
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Local};

use crate::agent::AgentConnector;
use super::router::BindingStore;
use super::slash::SlashResult;
```

在 `src-tauri/src/engine/slash.rs` 的分发 match 中，`"/skill" => search_skills(args),` 之后加：

```rust
        "/r" => super::ideas::record(args, chat_id, bindings, agents).await,
```

`HELP_TEXT` 中 `/skill` 那行之后加：

```
/r <text> - 记录需求灵感到 ideas.md（不发给 agent）
```

`docs/slash-commands.md` 的命令表里，`/skill` 那一行之后加：

```
| `/r <text>` | 记录需求灵感到 `~/.cc-remote/ideas.md`（带时间戳与项目名，不发给 agent） | `/r 给会话列表加拖拽排序` |
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test && cargo build`
Expected: 全部测试 PASS（`engine::ideas` 共 14 个），`cargo build` 成功无新增警告

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/engine/ideas.rs src-tauri/src/engine/slash.rs docs/slash-commands.md
git commit -m "feat: 新增 /r 命令记录需求灵感"
```

- [ ] **Step 6: 人工验证（需在真实 app 中，由人执行）**

以下无法自动验证，交由人确认：

1. 手机飞书发 `/r` 换行再写一段中文长文 → 收到 `✅ 已记录 ideas.md`。
2. `cat ~/.cc-remote/ideas.md` → 条目标题为 `## <本机时间> · <项目名>`，正文换行完整保留。
3. 连发两条 `/r` → 两条都在，顺序为先后，中间有空行。
4. 发 `/r`（无正文）→ 收到用法提示，文件未新增内容。
5. 发 `/help` → 命令列表含 `/r` 那一行。
