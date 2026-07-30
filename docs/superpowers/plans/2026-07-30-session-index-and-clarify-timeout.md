# Session 序号 / Busy 标识 / 澄清超时可配 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给每个 agent session 分配终身不变的序号并在 IM 与悬浮窗展示、`/switch` 支持按序号切换；busy 提示带上 session 标识；澄清/权限请求超时时长改为可配置（默认 590s）且超时后按默认值自动回复并向 IM 留痕。

**Architecture:** 新增一个进程级序号注册表（`agent::index`），`SessionInfo` 携带 `index` 字段，所有会话列表统一按 `index` 排序；`engine::label` 增加带序号的标签函数，IM 各处与悬浮窗共用它。超时时长收敛到 `clarify_timeout` 模块的原子变量（启动时从 `config.toml` 读入，设置页可改、即时生效），`hook/server.rs` 三处等待读它；超时不再 `deny`，改为调用纯函数 `hook::timeout_default::default_response` 生成默认放行，并发出新的 `HookEvent::PermissionTimedOut` 由 `lib.rs` 推一条 IM 通知。

**Tech Stack:** Rust（Tauri 2、axum 0.7、tokio、toml_edit 0.20、serde_json）+ Vue 3 / Pinia / TypeScript（Vitest）

## Global Constraints

- 序号从 1 开始、只增不删；session 结束后号位永久留空，不被新 session 复用。
- Claude Code 与 Pi 的 session 共用同一个编号空间。
- 所有会话列表按 `index` 升序排序。
- 序号标签统一格式：`#<index> <project> · #<shortid>`；`working_dir` 缺失时 `#<index> #<shortid>`。
- 配置键名：`general.clarify_timeout_secs`。默认 **590**，合法范围 **30–590**（含两端）；越界或非整数一律钳制/回落。
- 590 上限来自 Claude Code hook 的 `timeout: 600`，不得放宽。
- 超时默认回复：input 含 `questions` 数组时逐题取 `options[0].label`（多选题同样只取第一个）；其他工具返回 `allow()`。
- `updatedInput` 必须回显原始 `questions` 数组，否则 CC 以 schema 错误拒绝。
- 已通过 `/answer QN ...` 记录的答案优先保留，超时只补未答的题。
- Rust 测试用 `cargo test`（在 `src-tauri/` 下执行）；前端 `npm test`、`npm run build`（仓库根目录）。
- 提交信息格式：`<type>: <description>`，type 取 feat / fix / refactor / docs / test / chore。

---

## File Structure

**新建：**
- `src-tauri/src/agent/index.rs` — 进程级 session 序号注册表（唯一职责：分配和查询稳定序号）
- `src-tauri/src/clarify_timeout.rs` — 澄清超时时长的进程级原子变量
- `src-tauri/src/hook/timeout_default.rs` — 超时默认回复的纯函数

**修改：**
- `src-tauri/src/agent/mod.rs` — `SessionInfo` 加 `index` 字段；`pub mod index`
- `src-tauri/src/agent/claude_code.rs:353-363` — `discover_sessions` 填 index + 排序
- `src-tauri/src/agent/pi.rs:173-180` — 同上
- `src-tauri/src/engine/label.rs` — 加 `indexed_label`
- `src-tauri/src/engine/slash.rs` — `/status` `/list` `/switch` `/radar` `/p` busy 提示
- `src-tauri/src/engine/mod.rs:98-107` — `session_label` 带序号
- `src-tauri/src/config/settings.rs` — 加 `read_int` / `write_int`
- `src-tauri/src/config/mod.rs` — 加 `clarify_timeout_secs` / `set_clarify_timeout_secs` + 常量
- `src-tauri/src/hook/server.rs` — 三处超时时长与默认回复；`HookEvent::PermissionTimedOut`
- `src-tauri/src/hook/installer.rs:144` — Elicitation 补 `timeout: 600`
- `src-tauri/src/hook/mod.rs` — `pub mod timeout_default`
- `src-tauri/src/commands.rs` — `get_clarify_timeout` / `set_clarify_timeout`
- `src-tauri/src/lib.rs` — 模块声明、启动初始化、命令注册、超时通知推送
- `src/types.ts` — `SessionInfo.index`
- `src/stores/settings.ts` — clarify timeout 状态
- `src/views/SettingsWindow.vue` — Function 页数字输入项
- `src/views/FloatingWidget.vue:161-164` — 会话名带序号

任务顺序：先建独立叶子模块（Task 1–4，互不依赖），再改调用点（Task 5–9），最后前端（Task 10–12）。

---

### Task 1: Session 序号注册表

**Files:**
- Create: `src-tauri/src/agent/index.rs`
- Modify: `src-tauri/src/agent/mod.rs`（末尾模块声明处）

**Interfaces:**
- Consumes: 无
- Produces: `crate::agent::index::index_for(session_id: &str) -> u32`

- [ ] **Step 1: 写失败测试**

创建 `src-tauri/src/agent/index.rs`，只写测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_increasing_indices_in_first_seen_order() {
        // Arrange / Act
        let a = index_for("sess-a");
        let b = index_for("sess-b");

        // Assert — 全局计数器被其他测试共享，只断言相对关系
        assert!(b > a, "second session must get a higher index: a={} b={}", a, b);
    }

    #[test]
    fn same_session_always_gets_the_same_index() {
        // 序号"终身不变"是 /switch <N> 能被信任的前提
        let first = index_for("sess-stable");
        let second = index_for("sess-stable");
        assert_eq!(first, second);
    }

    #[test]
    fn a_new_session_never_reuses_a_departed_slot() {
        // 会话退出后号位留空：复用会让用户手上刚看过的 /list 指向错误窗口
        let gone = index_for("sess-gone");
        let fresh = index_for("sess-fresh-after-gone");
        assert_ne!(fresh, gone);
        assert!(fresh > gone);
    }

    #[test]
    fn indices_start_at_one() {
        // 1-based：#0 对用户没有意义
        assert!(index_for("sess-any") >= 1);
    }
}
```

在 `src-tauri/src/agent/mod.rs` 末尾（现有 `pub mod claude_code;` 上方）加：

```rust
pub mod index;
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib agent::index`
Expected: 编译失败，`cannot find function 'index_for' in this scope`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/agent/index.rs` 的测试模块**之前**插入：

```rust
//! Stable, human-friendly session numbers.
//!
//! IM users pick a session by typing `/switch 3`, so the number must mean the
//! same window for as long as that session lives. Numbers are therefore handed
//! out once, on first sight, and never recycled: when a session ends its slot
//! stays empty (`#1 #3 #4`) rather than shifting the sessions behind it, which
//! would silently retarget a `/list` the user is still looking at.
//!
//! Claude Code and Pi sessions share one number space so `/switch 3` is
//! unambiguous across agents.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

/// Next number to hand out. Starts at 1: `#0` means nothing to a user.
static NEXT: AtomicU32 = AtomicU32::new(1);

static ASSIGNED: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

/// The stable number for `session_id`, allocating one on first sight.
pub fn index_for(session_id: &str) -> u32 {
    let mut guard = ASSIGNED.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if let Some(existing) = map.get(session_id) {
        return *existing;
    }
    let assigned = NEXT.fetch_add(1, Ordering::Relaxed);
    map.insert(session_id.to_string(), assigned);
    assigned
}
```

注意 `unwrap_or_else(|e| e.into_inner())`：某个测试 panic 后毒化锁，不应让后续会话全部取不到序号。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib agent::index`
Expected: PASS，4 个测试全绿

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/agent/index.rs src-tauri/src/agent/mod.rs
git commit -m "feat: 新增 session 稳定序号注册表"
```

---

### Task 2: 带序号的标签渲染

**Files:**
- Modify: `src-tauri/src/engine/label.rs`

**Interfaces:**
- Consumes: 无（纯字符串函数）
- Produces: `crate::engine::label::indexed_label(index: u32, session_id: &str, working_dir: Option<&str>) -> String`

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/engine/label.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
    #[test]
    fn indexed_label_prefixes_the_number() {
        let label = indexed_label(2, "a3f2c1d9e0", Some("/Volumes/green/project/cc_remote_seamless"));
        assert_eq!(label, "#2 cc_remote_seamless · #a3f2c1");
    }

    #[test]
    fn indexed_label_without_working_dir_keeps_the_number() {
        let label = indexed_label(7, "a3f2c1d9e0", None);
        assert_eq!(label, "#7 #a3f2c1");
    }

    #[test]
    fn indexed_label_empty_working_dir_falls_back_to_short_id() {
        let label = indexed_label(1, "a3f2c1d9e0", Some(""));
        assert_eq!(label, "#1 #a3f2c1");
    }

    #[test]
    fn indexed_label_is_char_safe_for_multibyte_ids() {
        // 防御性：真实 session id 是 ascii hex，但绝不能 panic
        let label = indexed_label(12, "日本語セッション", None);
        assert_eq!(label, "#12 #日本語セッシ");
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib engine::label`
Expected: 编译失败，`cannot find function 'indexed_label'`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/engine/label.rs` 中 `pub fn window_label` 之后插入：

```rust
/// Same as [`window_label`], prefixed with the session's stable number so an IM
/// user can read the number and type `/switch <n>` without copying a hex id.
///
/// Format: `#<index> <project> · #<shortid>`, or `#<index> #<shortid>` when the
/// working dir is unknown.
pub fn indexed_label(index: u32, session_id: &str, working_dir: Option<&str>) -> String {
    format!("#{} {}", index, window_label(session_id, working_dir))
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib engine::label`
Expected: PASS，全部 label 测试（含原有 6 个）通过

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/engine/label.rs
git commit -m "feat: 标签支持 session 序号前缀"
```

---

### Task 3: 配置项的整数读写

**Files:**
- Modify: `src-tauri/src/config/settings.rs`

**Interfaces:**
- Consumes: 无
- Produces:
  - `read_int(path: &Path, key: &str, default: u64, min: u64, max: u64) -> u64`（crate 内 `pub`）
  - `write_int(path: &Path, key: &str, value: u64) -> Result<(), String>`

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/config/settings.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
    #[test]
    fn int_round_trips() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);

        // Act
        write_int(&path, "clarify_timeout_secs", 120).unwrap();

        // Assert
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 120);
    }

    #[test]
    fn int_defaults_when_the_key_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_defaults_when_the_file_does_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_above_the_maximum_is_clamped() {
        // 590 的上限来自 CC hook 的 timeout=600；读出更大的值只会让我们白等
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = 99999\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn int_below_the_minimum_is_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = 1\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 30);
    }

    #[test]
    fn a_non_integer_value_falls_back_to_the_default() {
        // 手改过的配置里这里可能是字符串
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "[general]\nclarify_timeout_secs = \"ten minutes\"\n");
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 590);
    }

    #[test]
    fn writing_an_int_preserves_secrets_comments_and_flags() {
        // 与 bool 版同一理由：整个 toml_edit 的存在就是为了不丢注释和密钥
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, EXISTING);
        write_flag(&path, "log_to_file", true).unwrap();

        write_int(&path, "clarify_timeout_secs", 300).unwrap();

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("hook_port = 23399"), "lost hook_port:\n{}", after);
        assert!(after.contains("# Keep this comment."), "lost comment:\n{}", after);
        assert!(after.contains(r#"app_secret = "s3cret""#), "lost secret:\n{}", after);
        assert!(read_flag(&path, "log_to_file", false), "log_to_file was clobbered");
    }

    #[test]
    fn int_creates_the_file_and_the_general_table_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_int(&path, "clarify_timeout_secs", 60).unwrap();
        assert_eq!(read_int(&path, "clarify_timeout_secs", 590, 30, 590), 60);
    }

    #[test]
    fn int_refuses_to_write_over_a_malformed_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(&dir, "this is not = = toml");
        assert!(write_int(&path, "clarify_timeout_secs", 60).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is not = = toml");
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib config::settings`
Expected: 编译失败，`cannot find function 'write_int'` / `'read_int'`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/config/settings.rs` 中 `pub fn write_flag` 之后、`fn atomic_write` 之前插入：

```rust
/// Read an integer under `[general]`, clamped into `min..=max`. Falls back to
/// `default` when the file, the section, or the key is absent, malformed, or not
/// an integer — a hand-edited config must never be able to disable a timeout.
pub fn read_int(path: &Path, key: &str, default: u64, min: u64, max: u64) -> u64 {
    let Ok(content) = std::fs::read_to_string(path) else {
        return default.clamp(min, max);
    };
    let Ok(doc) = content.parse::<toml_edit::Document>() else {
        warn!("Config at {:?} is not valid TOML; using defaults", path);
        return default.clamp(min, max);
    };
    let raw = doc
        .get("general")
        .and_then(|g| g.get(key))
        .and_then(|v| v.as_integer());
    match raw {
        Some(n) if n >= 0 => (n as u64).clamp(min, max),
        Some(n) => {
            warn!("Config {} is negative ({}), using default", key, n);
            default.clamp(min, max)
        }
        None => default.clamp(min, max),
    }
}

/// Set an integer under `[general]`, leaving every other key in the file — the
/// neighbouring flags and platform secrets included — untouched.
pub fn write_int(path: &Path, key: &str, value: u64) -> Result<(), String> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        // A missing config is fine — start an empty document rather than failing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read config: {}", e)),
    };

    let mut doc = content
        .parse::<toml_edit::Document>()
        .map_err(|e| format!("parse config: {}", e))?;

    if !doc.contains_key("general") {
        doc["general"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    doc["general"][key] = toml_edit::value(value as i64);

    atomic_write(path, doc.to_string().as_bytes())
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib config::settings`
Expected: PASS，新增 9 个 + 原有 8 个测试全绿

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/config/settings.rs
git commit -m "feat: 配置支持带范围钳制的整数读写"
```

---

### Task 4: 超时默认回复的纯函数

**Files:**
- Create: `src-tauri/src/hook/timeout_default.rs`
- Modify: `src-tauri/src/hook/mod.rs`

**Interfaces:**
- Consumes: `crate::hook::server::PermissionResponse`（已存在：`allow()` / `allow_with(Option<Value>, Option<Vec<Value>>)`）
- Produces: `crate::hook::timeout_default::default_response(input: &serde_json::Value, pending_answers: &HashMap<String, String>) -> PermissionResponse`

- [ ] **Step 1: 写失败测试**

创建 `src-tauri/src/hook/timeout_default.rs`，只写测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn single_question() -> serde_json::Value {
        json!({
            "questions": [{
                "header": "方向",
                "question": "选哪个方向?",
                "multiSelect": false,
                "options": [
                    {"label": "补序列图", "description": "d1"},
                    {"label": "补测试章节", "description": "d2"}
                ]
            }]
        })
    }

    fn two_questions() -> serde_json::Value {
        json!({
            "questions": [
                {
                    "question": "Q1?",
                    "multiSelect": false,
                    "options": [{"label": "A1"}, {"label": "A2"}]
                },
                {
                    "question": "Q2?",
                    "multiSelect": true,
                    "options": [{"label": "B1"}, {"label": "B2"}]
                }
            ]
        })
    }

    /// 从 Allow 响应里取出 updatedInput.answers，断言用。
    fn answers_of(resp: &PermissionResponse) -> serde_json::Value {
        match resp {
            PermissionResponse::Allow { updated_input: Some(i), .. } => {
                i.get("answers").cloned().expect("updatedInput must carry answers")
            }
            other => panic!("expected Allow with updatedInput, got {:?}", other),
        }
    }

    #[test]
    fn single_question_picks_the_first_option() {
        let resp = default_response(&single_question(), &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"选哪个方向?": "补序列图"}));
    }

    #[test]
    fn every_question_gets_its_own_first_option() {
        let resp = default_response(&two_questions(), &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"Q1?": "A1", "Q2?": "B1"}));
    }

    #[test]
    fn a_multi_select_question_still_takes_only_the_first_option() {
        // 多选题默认不能勾满，那等于替用户做了一堆决定
        let resp = default_response(&two_questions(), &HashMap::new());
        assert_eq!(answers_of(&resp).get("Q2?").unwrap(), &json!("B1"));
    }

    #[test]
    fn answers_already_given_over_im_are_preserved() {
        // 用户已经 /answer Q1 2 回答过的题，超时不能把它改回第一项
        let mut pending = HashMap::new();
        pending.insert("Q1?".to_string(), "A2".to_string());

        let resp = default_response(&two_questions(), &pending);

        assert_eq!(answers_of(&resp), json!({"Q1?": "A2", "Q2?": "B1"}));
    }

    #[test]
    fn the_original_questions_array_is_echoed_back() {
        // AskUserQuestion 的 input schema 要求 questions；缺了 CC 会以 schema
        // 错误拒绝整个 override（既有 answer_question 已踩过此坑）
        let input = single_question();
        let resp = default_response(&input, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input: Some(i), .. } => {
                assert_eq!(i.get("questions").unwrap(), input.get("questions").unwrap());
            }
            other => panic!("expected Allow, got {:?}", other),
        }
    }

    #[test]
    fn a_question_without_options_is_skipped() {
        let input = json!({
            "questions": [
                {"question": "有选项?", "options": [{"label": "OK"}]},
                {"question": "没选项?", "options": []},
                {"question": "缺字段?"}
            ]
        });
        let resp = default_response(&input, &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"有选项?": "OK"}));
    }

    #[test]
    fn a_non_question_tool_is_allowed_without_updated_input() {
        // Bash / Write / Edit 没有选项，"第一个选项"就是放行
        let input = json!({"command": "ls -la"});
        let resp = default_response(&input, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, updated_permissions } => {
                assert!(updated_input.is_none());
                assert!(updated_permissions.is_none());
            }
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn an_empty_questions_array_is_treated_as_a_plain_allow() {
        let resp = default_response(&json!({"questions": []}), &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, .. } => assert!(updated_input.is_none()),
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn a_null_input_is_treated_as_a_plain_allow() {
        // Elicitation 在缺 tool_input 时会传 Value::Null
        let resp = default_response(&serde_json::Value::Null, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, .. } => assert!(updated_input.is_none()),
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn describe_names_the_questions_it_answered() {
        let input = single_question();
        assert_eq!(describe(&input), "已按默认选项回答 1 个问题");
    }

    #[test]
    fn describe_reports_a_plain_allow() {
        assert_eq!(describe(&json!({"command": "ls"})), "已按默认放行");
    }
}
```

在 `src-tauri/src/hook/mod.rs` 中加一行（放在 `pub mod server;` 之后）：

```rust
pub mod timeout_default;
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib hook::timeout_default`
Expected: 编译失败，`cannot find function 'default_response'`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/hook/timeout_default.rs` 的测试模块**之前**插入：

```rust
//! What to answer when nobody answers.
//!
//! A clarification request that nobody attends to used to come back as
//! `deny("Timeout")`, so a user who walked away for ten minutes returned to a
//! task that had been refused rather than finished. Instead we answer with the
//! request's own default — the first option of every question, or a plain allow
//! for tools that only offer allow/deny.
//!
//! This is a delayed auto-approve, so every use is announced over IM by the
//! caller: see `HookEvent::PermissionTimedOut`.

use std::collections::HashMap;

use serde_json::Value;

use super::server::PermissionResponse;

/// The response to send when a request times out.
///
/// For AskUserQuestion-shaped input (an `questions` array) every unanswered
/// question is filled with its first option; answers already collected over IM
/// via `/answer QN ...` win over the default. Anything else is allowed as-is.
pub fn default_response(
    input: &Value,
    pending_answers: &HashMap<String, String>,
) -> PermissionResponse {
    let Some(questions) = questions_of(input) else {
        return PermissionResponse::allow();
    };

    let mut answers = serde_json::Map::new();
    for q in questions {
        let Some(text) = q.get("question").and_then(|v| v.as_str()) else {
            continue;
        };
        // An answer the user already gave outranks the default.
        if let Some(given) = pending_answers.get(text) {
            answers.insert(text.to_string(), Value::String(given.clone()));
            continue;
        }
        // Multi-select questions take only the first option too: ticking every
        // box would be making a pile of decisions on the user's behalf.
        if let Some(label) = first_option_label(q) {
            answers.insert(text.to_string(), Value::String(label));
        }
    }

    // `questions` must be echoed back: AskUserQuestion's input schema requires
    // it, and CC rejects the whole override with a schema error without it.
    let updated_input = serde_json::json!({
        "questions": questions,
        "answers": Value::Object(answers),
    });
    PermissionResponse::allow_with(Some(updated_input), None)
}

/// One line describing what the default did, for the IM timeout notice.
pub fn describe(input: &Value) -> String {
    match questions_of(input) {
        Some(questions) => format!("已按默认选项回答 {} 个问题", questions.len()),
        None => "已按默认放行".to_string(),
    }
}

/// The non-empty `questions` array, if this input is AskUserQuestion-shaped.
fn questions_of(input: &Value) -> Option<&Vec<Value>> {
    input
        .get("questions")
        .and_then(|v| v.as_array())
        .filter(|q| !q.is_empty())
}

/// Label of a question's first option, when it has one.
fn first_option_label(question: &Value) -> Option<String> {
    question
        .get("options")
        .and_then(|v| v.as_array())
        .and_then(|opts| opts.first())
        .and_then(|o| o.get("label"))
        .and_then(|l| l.as_str())
        .map(|s| s.to_string())
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib hook::timeout_default`
Expected: PASS，11 个测试全绿

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/hook/timeout_default.rs src-tauri/src/hook/mod.rs
git commit -m "feat: 新增超时默认回复的纯函数"
```

---

### Task 5: 澄清超时时长模块 + config 接线

**Files:**
- Create: `src-tauri/src/clarify_timeout.rs`
- Modify: `src-tauri/src/config/mod.rs`, `src-tauri/src/lib.rs`（模块声明 + 启动初始化）

**Interfaces:**
- Consumes: `config::settings::{read_int, write_int}`（Task 3）
- Produces:
  - `crate::clarify_timeout::{set_secs(u64), secs() -> u64, duration() -> std::time::Duration, MIN_SECS, MAX_SECS, DEFAULT_SECS}`
  - `crate::config::{clarify_timeout_secs() -> u64, set_clarify_timeout_secs(u64) -> Result<(), String>}`

- [ ] **Step 1: 写失败测试**

创建 `src-tauri/src/clarify_timeout.rs`，只写测试模块：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_ten_minutes_within_the_hook_ceiling() {
        // 590 < CC hook 的 timeout=600：超过就等于白等
        assert_eq!(DEFAULT_SECS, 590);
        assert_eq!(MAX_SECS, 590);
        assert_eq!(MIN_SECS, 30);
        assert!(DEFAULT_SECS <= MAX_SECS && DEFAULT_SECS >= MIN_SECS);
    }

    #[test]
    fn clamp_keeps_an_in_range_value() {
        assert_eq!(clamp_secs(120), 120);
        assert_eq!(clamp_secs(MIN_SECS), MIN_SECS);
        assert_eq!(clamp_secs(MAX_SECS), MAX_SECS);
    }

    #[test]
    fn clamp_caps_a_value_above_the_ceiling() {
        assert_eq!(clamp_secs(9_999), MAX_SECS);
    }

    #[test]
    fn clamp_raises_a_value_below_the_floor() {
        // 0 也必须变成 MIN_SECS：把超时设成 0 等于立刻自动放行
        assert_eq!(clamp_secs(0), MIN_SECS);
        assert_eq!(clamp_secs(1), MIN_SECS);
    }

    #[test]
    fn set_then_read_round_trips() {
        // 唯一触碰全局状态的测试。其余用 clamp_secs 断言，避免同进程内的
        // 并行测试互相覆盖这个 static。
        set_secs(120);
        assert_eq!(secs(), 120);
        assert_eq!(duration(), std::time::Duration::from_secs(120));
        set_secs(DEFAULT_SECS);
    }
}
```

在 `src-tauri/src/lib.rs` 顶部模块声明区，`pub mod auto_approve;` 之后加：

```rust
pub mod clarify_timeout;
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib clarify_timeout`
Expected: 编译失败，`cannot find value 'DEFAULT_SECS'` / `cannot find function 'clamp_secs'`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/clarify_timeout.rs` 的测试模块**之前**插入：

```rust
//! How long a clarification request waits for a human.
//!
//! Mirrors the process-wide flag pattern used by `auto_approve` and `logging`:
//! initialised from `config.toml` at startup, driven by the settings window at
//! runtime, and read per request so a change takes effect without a restart.

use std::sync::atomic::{AtomicU64, Ordering};

/// Shortest allowed wait. Anything less and a user cannot realistically reach
/// their phone before the default fires.
pub const MIN_SECS: u64 = 30;

/// Longest allowed wait, bounded by the `timeout: 600` we install on Claude
/// Code's PermissionRequest/Elicitation hooks: past that CC drops the
/// connection and our waiting is wasted.
pub const MAX_SECS: u64 = 590;

/// Default wait: ~10 minutes, i.e. as long as the hook ceiling permits.
pub const DEFAULT_SECS: u64 = 590;

static SECS: AtomicU64 = AtomicU64::new(DEFAULT_SECS);

/// Bring `secs` into the allowed range. A 0 or 1 second timeout would make
/// every request auto-answer before anyone could reach their phone.
pub fn clamp_secs(secs: u64) -> u64 {
    secs.clamp(MIN_SECS, MAX_SECS)
}

/// Set the wait, clamped into `MIN_SECS..=MAX_SECS`.
pub fn set_secs(secs: u64) {
    SECS.store(clamp_secs(secs), Ordering::Relaxed);
}

/// The current wait in seconds.
pub fn secs() -> u64 {
    SECS.load(Ordering::Relaxed)
}

/// The current wait as a `Duration`, for `tokio::time::timeout`.
pub fn duration() -> std::time::Duration {
    std::time::Duration::from_secs(secs())
}
```

在 `src-tauri/src/config/mod.rs` 中，`DEFAULT_LOG_TO_FILE` 常量之后加一行 use 与两个函数。先把顶部 use 改为：

```rust
use settings::{read_flag, read_int, write_flag, write_int};
```

再在 `pub fn set_log_to_file` 之后插入：

```rust
/// The persisted clarification/permission timeout, clamped to the range the
/// hook ceiling allows.
pub fn clarify_timeout_secs() -> u64 {
    match config_path() {
        Some(p) => read_int(
            &p,
            "clarify_timeout_secs",
            crate::clarify_timeout::DEFAULT_SECS,
            crate::clarify_timeout::MIN_SECS,
            crate::clarify_timeout::MAX_SECS,
        ),
        None => crate::clarify_timeout::DEFAULT_SECS,
    }
}

/// Persist the clarification/permission timeout.
pub fn set_clarify_timeout_secs(secs: u64) -> Result<(), String> {
    let path = config_path().ok_or("cannot determine home directory")?;
    write_int(&path, "clarify_timeout_secs", secs)
}
```

在 `src-tauri/src/lib.rs` 的 `run()` 中，紧跟现有 `power::set_enabled(config::prevent_sleep());` 之后插入：

```rust
    // Read before the hook server exists: a request arriving in the first
    // seconds must already wait for the configured time, not the default.
    clarify_timeout::set_secs(config::clarify_timeout_secs());
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib clarify_timeout && cargo build`
Expected: 5 个测试 PASS，`cargo build` 成功

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/clarify_timeout.rs src-tauri/src/config/mod.rs src-tauri/src/lib.rs
git commit -m "feat: 澄清超时时长可从配置读取并运行时生效"
```

---

### Task 6: SessionInfo 携带序号并按序号排序

**Files:**
- Modify: `src-tauri/src/agent/mod.rs:11-18`, `src-tauri/src/agent/claude_code.rs:353-363`, `src-tauri/src/agent/pi.rs:173-180`

**Interfaces:**
- Consumes: `crate::agent::index::index_for`（Task 1）
- Produces: `SessionInfo { id: String, agent: String, state: SessionState, working_dir: Option<String>, index: u32 }`，且 `discover_sessions()` 返回值按 `index` 升序

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/agent/claude_code.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
    #[test]
    fn discovered_sessions_carry_a_stable_index() {
        let connector = ClaudeCodeConnector::new("/tmp");
        connector.handle_hook_event(HookEvent::PromptSubmit {
            session_id: "idx-s1".into(),
            prompt: None,
            cwd: None,
        });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let first = rt.block_on(connector.discover_sessions());
        let second = rt.block_on(connector.discover_sessions());

        assert_eq!(first[0].index, second[0].index, "index must not change between calls");
        assert!(first[0].index >= 1, "indices are 1-based");
    }

    #[test]
    fn discovered_sessions_are_sorted_by_index() {
        // HashMap 遍历顺序每次都可能不同；用户手上的 /list 必须稳定
        let connector = ClaudeCodeConnector::new("/tmp");
        for id in ["sort-a", "sort-b", "sort-c", "sort-d"] {
            connector.handle_hook_event(HookEvent::PromptSubmit {
                session_id: id.into(),
                prompt: None,
                cwd: None,
            });
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        let sessions = rt.block_on(connector.discover_sessions());

        let indices: Vec<u32> = sessions.iter().map(|s| s.index).collect();
        let mut expected = indices.clone();
        expected.sort_unstable();
        assert_eq!(indices, expected, "discover_sessions must return index-ascending");
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib agent::claude_code`
Expected: 编译失败，`no field 'index' on type 'SessionInfo'`

- [ ] **Step 3: 写最小实现**

改 `src-tauri/src/agent/mod.rs` 的 `SessionInfo`：

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub agent: String,
    pub state: SessionState,
    #[serde(rename = "workingDir")]
    pub working_dir: Option<String>,
    /// Stable, user-facing session number. See [`index`].
    pub index: u32,
}
```

改 `src-tauri/src/agent/claude_code.rs` 的 `discover_sessions`（整个函数体替换）：

```rust
    async fn discover_sessions(&self) -> Vec<SessionInfo> {
        let sessions = self.sessions.read().unwrap();
        let mut result: Vec<SessionInfo> = sessions.values().map(|conn| SessionInfo {
            id: conn.session_id.clone(),
            agent: "claude-code".to_string(),
            state: conn.state.clone(),
            working_dir: conn.working_dir.clone(),
            index: crate::agent::index::index_for(&conn.session_id),
        }).collect();
        // HashMap iteration order varies per call; callers (and the user's last
        // `/list`) need a stable order, so sort by the user-facing number.
        result.sort_unstable_by_key(|s| s.index);
        tracing::debug!("discover_sessions() returning {} sessions: {:?}", result.len(), result.iter().map(|s| &s.id).collect::<Vec<_>>());
        result
    }
```

改 `src-tauri/src/agent/pi.rs` 的 `discover_sessions`（整个函数体替换）：

```rust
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
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib`
Expected: PASS。若有其它构造 `SessionInfo` 字面量的位置报缺字段，补 `index: crate::agent::index::index_for(&id)`。

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/agent/mod.rs src-tauri/src/agent/claude_code.rs src-tauri/src/agent/pi.rs
git commit -m "feat: SessionInfo 携带稳定序号并按序号排序"
```

---

### Task 7: IM 侧展示序号、/switch 按序号切换、busy 提示带标识

**Files:**
- Modify: `src-tauri/src/engine/slash.rs`（`/status` `/list` `/switch` `/pin` `/unpin` `/radar` `/p` busy 分支、`build_send_receipt`、`HELP_TEXT`）
- Modify: `src-tauri/src/engine/mod.rs:98-107`（`session_label`）
- Modify: `docs/slash-commands.md:13`（`/switch` 用法）

**Interfaces:**
- Consumes: `SessionInfo.index`（Task 6）、`engine::label::indexed_label`（Task 2）
- Produces: `slash::parse_switch_target(args: &str) -> Option<u32>`（crate 内可测的辅助函数）

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/engine/slash.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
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
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib engine::slash`
Expected: 编译失败，`cannot find function 'parse_switch_target'` / `'busy_reply'` / `'list_line'`

- [ ] **Step 3: 写最小实现**

在 `src-tauri/src/engine/slash.rs` 中，`const ANSWER_USAGE` 之前插入三个辅助函数：

```rust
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
```

替换 `status` 函数体中的 `return SlashResult::Reply(format!(...))` 分支：

```rust
            if s.id == binding.session_id {
                let muted = if bindings.is_muted(chat_id) { " [muted]" } else { "" };
                let pinned = if bindings.is_pinned(chat_id) { " [pinned]" } else { "" };
                return SlashResult::Reply(format!(
                    "Session: {}\nAgent: {}\nState: {:?}\nDir: {}{}{}",
                    super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref()),
                    s.agent, s.state, s.working_dir.clone().unwrap_or_default(), muted, pinned
                ));
            }
```

替换 `list` 函数体：

```rust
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
```

替换 `switch` 函数体：

```rust
async fn switch(args: &str, chat_id: &str, bindings: &Arc<BindingStore>, agents: &HashMap<String, Arc<dyn AgentConnector>>) -> SlashResult {
    if args.is_empty() {
        return SlashResult::Reply("Usage: /switch <序号> 或 /switch <session_id>".to_string());
    }
    // A numeric argument means the session number shown by /list. Fall through
    // to prefix matching when it hits nothing: session ids are hex, so `3f2a…`
    // is both a plausible number and a plausible id prefix.
    if let Some(target) = parse_switch_target(args) {
        for agent in agents.values() {
            for s in agent.discover_sessions().await {
                if s.index == target {
                    return bind_and_confirm(chat_id, &s, bindings);
                }
            }
        }
    }
    for agent in agents.values() {
        for s in agent.discover_sessions().await {
            if s.id.starts_with(args) || s.id == args {
                return bind_and_confirm(chat_id, &s, bindings);
            }
        }
    }
    SlashResult::Reply(format!("Session not found: {}", args))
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
```

替换 `/p` 的 busy 分支与回执取值（`execute` 中 `"/p" =>` 分支内）：

```rust
            let mut working_dir = None;
            let mut index = 0u32;
            if let Some(agent) = agents.get(&binding.agent_id) {
                for s in agent.discover_sessions().await {
                    if s.id == binding.session_id {
                        if s.state == crate::agent::SessionState::Busy {
                            return SlashResult::Reply(busy_reply(
                                s.index, &s.id, s.working_dir.as_deref(),
                            ));
                        }
                        working_dir = s.working_dir.clone();
                        index = s.index;
                    }
                }
            }
            let receipt = build_send_receipt(chat_id, &binding.session_id, working_dir.as_deref(), index, bindings);
```

替换 `build_send_receipt` 整个函数：

```rust
fn build_send_receipt(
    chat_id: &str,
    target_session: &str,
    target_dir: Option<&str>,
    target_index: u32,
    bindings: &Arc<BindingStore>,
) -> String {
    let target_label = super::label::indexed_label(target_index, target_session, target_dir);
    match bindings.get_last_routed(chat_id) {
        Some(prev) if prev != target_session => {
            let prev_label = super::label::window_label(&prev, None);
            format!(
                "⚠️ active 已从 [{}] 漂移到 [{}]\n本次将发往 {}。如需回到原窗口请 /switch {}",
                prev_label,
                target_label,
                target_label,
                &prev.chars().take(6).collect::<String>(),
            )
        }
        _ => format!("→ {} 已发送", target_label),
    }
}
```

替换 `radar` 中的 push 行与排序：

```rust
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
```

`HELP_TEXT` 中把 `/switch` 那行改为：

```
/switch <序号|id> - Switch to session (序号见 /list)
```

`docs/slash-commands.md` 第 13 行同步改为：

```
| `/switch <序号\|id>` | Switch to a different session (序号见 `/list`，或 id 前缀匹配) | `/switch 2` / `/switch abc123` |
```

改 `src-tauri/src/engine/mod.rs` 的 `session_label`：

```rust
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
```

`/pin` 与 `/unpin` 的回复也用 `window_label`。它们不在需求的展示清单里，但把同一个会话在 `/pin` 里显示成 `项目 · #短id`、在 `/list` 里显示成 `#3 项目 · #短id` 是无谓的不一致。三处一并改为 `indexed_label`：

- `pin` 带参数分支（现 148 行附近）：`super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref())`
- `pin` 无参数分支与 `unpin`：两者都只有 `session_id`，没有 `index`。把 `session_working_dir` 辅助函数替换为返回整个 `SessionInfo` 的版本：

```rust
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
```

`pin`（无参数）与 `unpin` 里改为：

```rust
    let found = find_session(&binding.agent_id, &binding.session_id, agents).await;
    let label = match &found {
        Some(s) => super::label::indexed_label(s.index, &s.id, s.working_dir.as_deref()),
        None => super::label::window_label(&binding.session_id, None),
    };
```

删掉不再被调用的 `session_working_dir`（这是本次改动造成的孤儿，按规矩清理）。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib && cargo build`
Expected: PASS，新增 7 个测试全绿，`cargo build` 成功

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/engine/slash.rs src-tauri/src/engine/mod.rs docs/slash-commands.md
git commit -m "feat: IM 展示 session 序号，/switch 支持按序号切换，busy 提示带标识"
```

---

### Task 8: 超时改用配置时长与默认回复，并修 Elicitation hook timeout

**Files:**
- Modify: `src-tauri/src/hook/server.rs`（`HookEvent` 枚举、`/permission`、`/hook/elicitation`、`/pi/permission` 三处超时分支）
- Modify: `src-tauri/src/hook/installer.rs:144`

**Interfaces:**
- Consumes: `clarify_timeout::duration()`（Task 5）、`timeout_default::{default_response, describe}`（Task 4）
- Produces: `HookEvent::PermissionTimedOut { session_id: String, agent_id: &'static str, tool: String, summary: String }`

- [ ] **Step 1: 写失败测试**

在 `src-tauri/src/hook/installer.rs` 的 `mod tests` 内、最后一个 `}` 之前追加：

```rust
    #[test]
    fn clarifying_hooks_get_a_ten_minute_timeout() {
        // Elicitation 少了 timeout 时，CC 用默认 60s 就掐断连接，我们等 590s
        // 完全无效。用户手改过 settings.json，但我们每次启动都按 _owner 重建
        // 该条目，所以必须在这里生成 timeout。
        let out = apply(json!({}), 23399).unwrap();
        for event in ["PermissionRequest", "Elicitation"] {
            let entry = out
                .pointer(&format!("/hooks/{}/0", event))
                .unwrap_or_else(|| panic!("{} entry missing", event));
            assert_eq!(
                entry.pointer("/hooks/0/timeout").and_then(|v| v.as_u64()),
                Some(600),
                "{} must carry timeout=600",
                event
            );
        }
    }

    #[test]
    fn fire_and_forget_hooks_carry_no_timeout() {
        // 只有会等人的两个 hook 需要长超时；其余保持 CC 默认
        let out = apply(json!({}), 23399).unwrap();
        for event in ["SessionStart", "Stop", "PreToolUse", "Notification"] {
            let entry = out.pointer(&format!("/hooks/{}/0", event)).unwrap();
            assert!(
                entry.pointer("/hooks/0/timeout").is_none(),
                "{} should not set a timeout",
                event
            );
        }
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --lib hook::installer`
Expected: FAIL — `Elicitation must carry timeout=600`，左值 `None`

- [ ] **Step 3: 写最小实现**

改 `src-tauri/src/hook/installer.rs` 的 `desired_hooks`，把 Elicitation 那行改为：

```rust
        ("Elicitation", entry("/hook/elicitation", Some(600))),
```

在 `src-tauri/src/hook/server.rs` 的 `HookEvent` 枚举中，`PermissionRequest` 那一行之后加：

```rust
    /// A clarification request nobody answered in time, already resolved with
    /// its default. Emitted so the decision can be announced over IM instead of
    /// silently letting a Bash or Write through. `agent_id` is stamped by the
    /// handler that timed out, since the payload itself carries no agent field.
    PermissionTimedOut { session_id: String, agent_id: &'static str, tool: String, summary: String },
```

在 `src-tauri/src/hook/server.rs` 中，`start_hook_server` 之前加一个共用辅助函数：

```rust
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
        crate::clarify_timeout::secs(), tool, request_id, summary,
    );
    let _ = state.tx.send(HookEvent::PermissionTimedOut {
        session_id: session_id.to_string(),
        agent_id,
        tool: tool.to_string(),
        summary,
    });
    response
}
```

`handle_elicitation` 的 decision 块替换为：

```rust
    let decision = match tokio::time::timeout(crate::clarify_timeout::duration(), rx).await {
        Ok(Ok(response)) => {
            cleanup.disarm();
            response
        }
        _ => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "claude-code").await;
            cleanup.disarm();
            response
        }
    };
```

`handle_permission` 的 decision 块替换为同样结构。注意该函数当前把 `session_id` move 进了 `HookEvent::PermissionRequest`，需先克隆：把

```rust
    let _ = state.tx.send(HookEvent::PermissionRequest {
        session_id,
```

改为

```rust
    let _ = state.tx.send(HookEvent::PermissionRequest {
        session_id: session_id.clone(),
```

然后：

```rust
    let decision = match tokio::time::timeout(crate::clarify_timeout::duration(), rx).await {
        Ok(Ok(response)) => {
            // respond_permission already removed the entry.
            cleanup.disarm();
            response
        }
        _ => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "claude-code").await;
            cleanup.disarm();
            response
        }
    };
```

`handle_pi_permission` 同样处理：把 `HookEvent::PiPermissionRequest { session_id,` 改为 `session_id: session_id.clone(),`，decision 块改为：

```rust
    let decision = match tokio::time::timeout(crate::clarify_timeout::duration(), rx).await {
        Ok(Ok(response)) => {
            cleanup.disarm();
            response
        }
        _ => {
            let response = resolve_by_timeout(&state, &request_id, &tool, &session_id, "pi").await;
            cleanup.disarm();
            response
        }
    };
```

`src-tauri/src/hook/server.rs` 顶部注释里提到 590s 的两处（`WaiterCleanup` 文档注释中的 "590s timeout" 与 `PermissionWaiterEntry` 上方）改为 "configured clarify timeout"，避免注释与代码不符。

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test --lib && cargo build`
Expected: PASS。`cargo build` 可能报 `PermissionTimedOut` 未被 match 覆盖 —— 那由 Task 9 处理；若阻塞编译，先在 `claude_code.rs` / `pi.rs` 的 `handle_hook_event` 依赖已有的 `_ => {}` 兜底分支（两者都有，应可直接编过）。

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/hook/server.rs src-tauri/src/hook/installer.rs
git commit -m "fix: 澄清超时读配置时长并按默认回复，补 Elicitation hook timeout"
```

---

### Task 9: 超时向 IM 推通知 + 设置项后端命令

**Files:**
- Modify: `src-tauri/src/lib.rs`（hook 事件循环、命令注册、`pub mod commands`）
- Modify: `src-tauri/src/commands.rs`（新增两个命令）
- Modify: `USAGE.md:36-38`（配置示例补新键）
- Test: `src-tauri/tests/clarify_timeout_command.rs`

**Interfaces:**
- Consumes: `HookEvent::PermissionTimedOut`（Task 8）、`clarify_timeout::{secs, set_secs}`、`config::{clarify_timeout_secs, set_clarify_timeout_secs}`（Task 5）、`Engine::forward_to_platforms`
- Produces: Tauri 命令 `get_clarify_timeout() -> Result<u64, String>`、`set_clarify_timeout(secs: u64) -> Result<u64, String>`（返回钳制后实际生效的秒数）

- [ ] **Step 1: 写失败测试**

创建 `src-tauri/tests/clarify_timeout_command.rs`：

```rust
//! The settings window reads back the timeout the hook server will actually
//! wait, not the raw number that was typed — otherwise the UI could show 30s
//! while requests wait 590s, and the user would think the Agent had hung.

use cc_remote_seamless_lib::{clarify_timeout, commands};

#[tokio::test]
async fn get_clarify_timeout_reports_the_effective_wait() {
    clarify_timeout::set_secs(240);
    assert_eq!(commands::get_clarify_timeout().await.unwrap(), 240);
    clarify_timeout::set_secs(clarify_timeout::DEFAULT_SECS);
}

#[tokio::test]
async fn get_clarify_timeout_reports_the_clamped_value() {
    // 越界值由后端钳制；命令必须回报钳制后的秒数
    clarify_timeout::set_secs(10_000);
    assert_eq!(
        commands::get_clarify_timeout().await.unwrap(),
        clarify_timeout::MAX_SECS
    );
    clarify_timeout::set_secs(clarify_timeout::DEFAULT_SECS);
}
```

注意：`set_clarify_timeout` 会写真实的 `~/.cc-remote/config.toml`，不在测试里调用它。
钳制逻辑已由 Task 5 的单测覆盖，这里只固定命令层对外的读取契约。

本测试要求 `commands` 模块对外可见。把 `src-tauri/src/lib.rs` 的 `mod commands;` 改为：

```rust
pub mod commands;
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd src-tauri && cargo test --test clarify_timeout_command`
Expected: 编译失败，`cannot find function 'get_clarify_timeout' in module 'commands'`

- [ ] **Step 3: 写实现**

在 `src-tauri/src/commands.rs` 中 `set_prevent_sleep` 之后插入：

```rust
/// Read the effective clarification timeout, so the UI shows the clamped value
/// the hook server will actually wait rather than whatever was typed.
#[tauri::command]
pub async fn get_clarify_timeout() -> Result<u64, String> {
    Ok(crate::clarify_timeout::secs())
}

#[tauri::command]
pub async fn set_clarify_timeout(secs: u64) -> Result<u64, String> {
    crate::clarify_timeout::set_secs(secs);
    let effective = crate::clarify_timeout::secs();
    crate::config::set_clarify_timeout_secs(effective)?;
    tracing::info!("Clarify timeout set to {}s (requested {}s)", effective, secs);
    Ok(effective)
}
```

在 `src-tauri/src/lib.rs` 的 `invoke_handler!` 列表中，`commands::set_prevent_sleep,` 之后加：

```rust
            commands::get_clarify_timeout,
            commands::set_clarify_timeout,
```

在 `src-tauri/src/lib.rs` 的 hook 事件循环中（与其它 `if let HookEvent::…` 分支并列，放在 `PiInput` 分支之后），加：

```rust
                    if let HookEvent::PermissionTimedOut { ref session_id, agent_id, ref tool, ref summary } = event {
                        // 静默自动放行是 2026-07-28 那类"消息消失"问题的同型：
                        // 用户必须能在 IM 历史里看到超时后发生了什么。
                        let notice = format!(
                            "⚠️ {} 请求等待 {}s 无人处理，{}",
                            tool, clarify_timeout::secs(), summary,
                        );
                        let eng = engine_for_hooks.lock().await;
                        eng.forward_to_platforms(agent_id, session_id, &notice).await;
                        drop(eng);
                    }
```

`forward_to_platforms` 已在消息前加 `[<indexed_label>]` 前缀（Task 7 改过 `session_label`），所以通知天然带序号与项目名，无需在此重复拼。`agent_id` 由超时的 handler 直接标注（`/permission` 与 `/hook/elicitation` 标 `"claude-code"`，`/pi/permission` 标 `"pi"`），无需在这里反查 connector。

`PermissionTimedOut` 不是任何 connector 的状态事件，`claude_code.rs` 与 `pi.rs` 的 `handle_hook_event` 都有 `_ => {}` 兜底分支，会被忽略 —— 这是期望行为：超时时 waiter 已被移除，session 状态由后续的 Stop/PostToolUse hook 推进。

`USAGE.md` 的配置示例（第 36–38 行）中，`hook_port` 那行之后加：

```toml
clarify_timeout_secs = 590   # 澄清/权限请求无人处理时的等待秒数（30–590，默认 590）
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd src-tauri && cargo test && cargo build`
Expected: 全部测试 PASS，`cargo build` 成功无新增警告

- [ ] **Step 5: 提交**

```bash
git add src-tauri/src/lib.rs src-tauri/src/commands.rs src-tauri/tests/clarify_timeout_command.rs USAGE.md
git commit -m "feat: 超时向 IM 推送留痕通知并暴露超时设置命令"
```

---

### Task 10: 前端类型与 store

**Files:**
- Modify: `src/types.ts`, `src/stores/settings.ts`
- Test: `src/stores/__tests__/settings.test.ts`

**Interfaces:**
- Consumes: Tauri 命令 `get_clarify_timeout` / `set_clarify_timeout`（Task 9）
- Produces: `useSettingsStore()` 上的 `clarifyTimeout: Ref<number>`、`loadClarifyTimeout()`、`setClarifyTimeout(secs: number)`；常量 `CLARIFY_TIMEOUT_MIN = 30`、`CLARIFY_TIMEOUT_MAX = 590`

- [ ] **Step 1: 写失败测试**

在 `src/stores/__tests__/settings.test.ts` 的 `describe("preventSleep", …)` 块之后插入：

```typescript
  describe("clarifyTimeout", () => {
    it("defaults to 590 seconds before the backend answers", () => {
      // 590s 是 CC hook timeout=600 允许的上限，也是后端默认值
      const store = useSettingsStore();
      expect(store.clarifyTimeout).toBe(590);
    });

    it("loads the value from the backend", async () => {
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(120);
      const store = useSettingsStore();

      await store.loadClarifyTimeout();

      expect(invoke).toHaveBeenCalledWith("get_clarify_timeout");
      expect(store.clarifyTimeout).toBe(120);
    });

    it("adopts the clamped value the backend returns", async () => {
      // 后端把越界值钳制后回传；UI 必须显示实际生效的秒数
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(590);
      const store = useSettingsStore();

      await store.setClarifyTimeout(99999);

      expect(invoke).toHaveBeenCalledWith("set_clarify_timeout", { secs: 99999 });
      expect(store.clarifyTimeout).toBe(590);
    });

    it("reverts when the backend rejects the change", async () => {
      // 显示 30s 而实际等 590s 会让用户误判 Agent 卡住了
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockRejectedValueOnce(new Error("config read-only"));

      await store.setClarifyTimeout(60);

      expect(store.clarifyTimeout).toBe(590);
    });

    it("does not write to localStorage", async () => {
      // 后端持久化到 config.toml；第二份副本只会和实际行为不一致
      const store = useSettingsStore();
      vi.mocked(invoke).mockClear();
      vi.mocked(invoke).mockResolvedValueOnce(60);
      await store.setClarifyTimeout(60);
      expect(localStorage.getItem("clarifyTimeout")).toBeNull();
    });
  });
```

- [ ] **Step 2: 运行测试确认失败**

Run: `npm test -- src/stores/__tests__/settings.test.ts`
Expected: FAIL，`store.clarifyTimeout` 为 `undefined`

- [ ] **Step 3: 写实现**

在 `src/types.ts` 的 `SessionInfo` 中加字段：

```typescript
export interface SessionInfo {
  id: string;
  agent: string;
  state: "Idle" | "Busy" | "WaitingPermission";
  workingDir: string | null;
  /** Stable, user-facing session number shown in /list and the widget. */
  index: number;
}
```

在 `src/stores/settings.ts` 中，`export type FloatingIcon` 之后加常量：

```typescript
/** Shortest clarification timeout the backend accepts, in seconds. */
export const CLARIFY_TIMEOUT_MIN = 30;
/** Longest clarification timeout, bounded by Claude Code's 600s hook timeout. */
export const CLARIFY_TIMEOUT_MAX = 590;
/** Backend default: as long as the hook ceiling allows (~10 minutes). */
export const CLARIFY_TIMEOUT_DEFAULT = 590;
```

在 store 内 `const preventSleep = ref<boolean>(true);` 之后加：

```typescript
  const clarifyTimeout = ref<number>(CLARIFY_TIMEOUT_DEFAULT);
```

在 `setPreventSleep` 之后加：

```typescript
  /** Read the persisted clarification timeout from the backend. */
  async function loadClarifyTimeout() {
    try {
      clarifyTimeout.value = await invoke<number>("get_clarify_timeout");
    } catch {
      // Leave the default in place; the backend is the source of truth.
    }
  }

  /**
   * Persist the clarification timeout, adopting the clamped value the backend
   * reports back. Showing 30s while the hooks actually wait 590s would make the
   * user think the Agent had hung.
   */
  async function setClarifyTimeout(secs: number) {
    const previous = clarifyTimeout.value;
    try {
      clarifyTimeout.value = await invoke<number>("set_clarify_timeout", { secs });
    } catch {
      clarifyTimeout.value = previous;
    }
  }
```

在 return 对象中，`preventSleep, loadPreventSleep, setPreventSleep,` 之后加：

```typescript
    clarifyTimeout, loadClarifyTimeout, setClarifyTimeout,
```

- [ ] **Step 4: 运行测试确认通过**

Run: `npm test -- src/stores/__tests__/settings.test.ts`
Expected: PASS，新增 5 个 + 原有测试全绿

- [ ] **Step 5: 提交**

```bash
git add src/types.ts src/stores/settings.ts src/stores/__tests__/settings.test.ts
git commit -m "feat: 前端 store 支持澄清超时设置"
```

---

### Task 11: 设置页超时输入项

**Files:**
- Modify: `src/views/SettingsWindow.vue`（Function 面板、`onMounted`）
- Test: `src/views/__tests__/SettingsWindow.test.ts`

**Interfaces:**
- Consumes: `useSettingsStore().clarifyTimeout` / `setClarifyTimeout` / `loadClarifyTimeout`、`CLARIFY_TIMEOUT_MIN` / `MAX`（Task 10）
- Produces: 无（UI 终点）

- [ ] **Step 1: 写失败测试**

在 `src/views/__tests__/SettingsWindow.test.ts` 末尾（最后一个 `});` 之前不动，另起一个 describe）追加：

```typescript
describe("SettingsWindow — Function Tab", () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  function mountComponent() {
    return mount(SettingsWindow, {
      global: { stubs: { FloatingIconView: true } },
    });
  }

  async function openFunctionTab() {
    const wrapper = mountComponent();
    const nav = wrapper.findAll(".nav-item").find((n) => n.text().trim() === "Function");
    expect(nav).toBeTruthy();
    await nav!.trigger("click");
    return wrapper;
  }

  it("renders the clarify timeout input with the backend's range", async () => {
    const wrapper = await openFunctionTab();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    expect(input.exists()).toBe(true);
    expect(input.attributes("type")).toBe("number");
    expect(input.attributes("min")).toBe("30");
    expect(input.attributes("max")).toBe("590");
  });

  it("shows the current timeout value", async () => {
    const wrapper = await openFunctionTab();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    expect((input.element as HTMLInputElement).value).toBe("590");
  });

  it("pushes the edited value to the backend on change", async () => {
    const wrapper = await openFunctionTab();
    vi.mocked(invoke).mockClear();
    const input = wrapper.find('input[data-test="clarify-timeout"]');
    await input.setValue("120");
    await input.trigger("change");
    expect(invoke).toHaveBeenCalledWith("set_clarify_timeout", { secs: 120 });
  });

  it("warns that a timeout auto-approves the request", async () => {
    // 超时等同延迟生效的 auto-approve，文案必须写明会执行命令和写文件
    const wrapper = await openFunctionTab();
    const text = wrapper.text();
    expect(text).toContain("默认放行");
    expect(text).toContain("命令执行");
  });
});
```

同时把该测试文件顶部的 `invoke` mock 补上新命令（替换现有 `vi.mock("@tauri-apps/api/core", …)` 块）：

```typescript
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn((cmd: string, args?: any) => {
    if (cmd === "list_available_sounds") return Promise.resolve(mockSounds);
    if (cmd === "get_config_path") return Promise.resolve("/fake/config.toml");
    if (cmd === "read_config_file") return Promise.resolve("");
    if (cmd === "get_clarify_timeout") return Promise.resolve(590);
    if (cmd === "set_clarify_timeout") return Promise.resolve(args?.secs ?? 590);
    return Promise.resolve("");
  }),
}));
```

- [ ] **Step 2: 运行测试确认失败**

Run: `npm test -- src/views/__tests__/SettingsWindow.test.ts`
Expected: FAIL，`input[data-test="clarify-timeout"]` 不存在

- [ ] **Step 3: 写实现**

在 `src/views/SettingsWindow.vue` 的 `<script setup>` 中，`const settings = useSettingsStore();` 之后加：

```typescript
import { CLARIFY_TIMEOUT_MIN, CLARIFY_TIMEOUT_MAX } from "../stores/settings";

function onClarifyTimeoutChange(event: Event) {
  const raw = Number((event.target as HTMLInputElement).value);
  if (!Number.isFinite(raw)) return;
  settings.setClarifyTimeout(Math.round(raw));
}
```

（`import` 语句实际应并入文件顶部已有的 `import { useSettingsStore } from "../stores/settings";`，写成
`import { useSettingsStore, CLARIFY_TIMEOUT_MIN, CLARIFY_TIMEOUT_MAX } from "../stores/settings";`）

在第一个 `onMounted` 中，`await settings.loadPreventSleep();` 之后加：

```typescript
  await settings.loadClarifyTimeout();
```

在 Function 面板内，"Keep the Mac awake" 那段 `<p class="log-hint">` 之后插入：

```html
          <div class="log-toggle-row">
            <span class="log-toggle-label">澄清/权限请求超时（秒）</span>
            <input
              class="timeout-input"
              data-test="clarify-timeout"
              type="number"
              :min="CLARIFY_TIMEOUT_MIN"
              :max="CLARIFY_TIMEOUT_MAX"
              step="10"
              :value="settings.clarifyTimeout"
              @change="onClarifyTimeoutChange"
            />
          </div>
          <p class="log-hint">
            无人处理的澄清或权限请求等待多久后自动作答，范围 {{ CLARIFY_TIMEOUT_MIN }}–{{ CLARIFY_TIMEOUT_MAX }} 秒
            （上限由 Claude Code 的 hook 超时决定）。超时后请求将按<strong>默认放行</strong>：
            问题类取每题第一个选项，其他工具等同 allow —— 这包括文件写入与<strong>命令执行</strong>。
            每次超时都会在 IM 中留下一条通知。
          </p>
```

在 `<style>` 中 `.log-toggle-label` 那行之后加：

```css
.timeout-input { width: 88px; padding: 4px 8px; font-size: 12px; text-align: right; border: 1px solid #cbd5e1; border-radius: 6px; color: #374151; }
```

- [ ] **Step 4: 运行测试确认通过**

Run: `npm test -- src/views/__tests__/SettingsWindow.test.ts`
Expected: PASS，新增 4 个测试全绿

- [ ] **Step 5: 提交**

```bash
git add src/views/SettingsWindow.vue src/views/__tests__/SettingsWindow.test.ts
git commit -m "feat: 设置页支持配置澄清超时时长"
```

---

### Task 12: 悬浮窗会话名带序号 + 全量验证

**Files:**
- Modify: `src/views/FloatingWidget.vue:161-164`

**Interfaces:**
- Consumes: `SessionInfo.index`（Task 10 的类型 + Task 6 的后端字段）
- Produces: 无（UI 终点）

- [ ] **Step 1: 改实现**

`src/views/FloatingWidget.vue` 的 `sessionName` 替换为：

```typescript
function sessionName(s: { id: string; agent: string; workingDir: string | null; index: number }) {
  const dir = s.workingDir ? (s.workingDir.split("/").pop() || "~") : "~";
  // 与 IM 侧共用同一套编号：桌面看到的 #3 就是 /switch 3 的目标
  return `#${s.index} ${dir} [${s.agent}]`;
}
```

- [ ] **Step 2: 类型检查与构建**

Run: `npm run build`
Expected: `vue-tsc --noEmit` 通过，vite build 成功

- [ ] **Step 3: 跑全量测试**

Run: `npm test && (cd src-tauri && cargo test)`
Expected: 前端全部 PASS；Rust 全部 PASS

- [ ] **Step 4: 人工验证清单（在真实 app 中）**

```bash
npm run tauri dev
```

逐项确认：
1. IM 发 `/list` → 每行以 `#N` 开头，序号升序。
2. IM 发 `/switch 2` → 切到 `#2` 对应窗口，回复带 `#2 项目 · #短id`。
3. IM 发 `/status` → Session 行带序号。
4. 让某会话跑长任务，IM 发 `/p test` → 回复形如 `⏳ [#3 项目 · #b7e912] 正忙…`。
5. 悬浮窗展开 → 会话行以 `#N` 开头，与 `/list` 一致。
6. 设置页 Function → 超时输入框显示 590，改成 60 后重开设置页仍是 60；`~/.cc-remote/config.toml` 中出现 `clarify_timeout_secs = 60`。
7. 超时验证：把超时设为 30，触发一次 AskUserQuestion 并不作答 → 30s 后 Agent 收到第一个选项、IM 出现 `⚠️ … 请求等待 30s 无人处理，已按默认选项回答 N 个问题`。
8. 确认 `~/.claude/settings.json` 中 `_owner: cc-remote-seamless` 的 Elicitation 条目带 `"timeout": 600`，且 Clawd on Desk 的那条仍在。

- [ ] **Step 5: 提交**

```bash
git add src/views/FloatingWidget.vue
git commit -m "feat: 悬浮窗会话名带序号"
```

