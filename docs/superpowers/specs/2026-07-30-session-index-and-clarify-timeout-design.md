# Session 序号、Busy 提示标识、澄清超时可配 — 设计

日期：2026-07-30

## 背景与动机

多窗口并行开发时，IM 侧只能看到 6 位短 session id（`#a3f2c1`）。切换会话要输入 `/switch a3f2c1`，
从手机上敲十六进制串既慢又容易错。同时有两个体验缺口：

1. `Session is busy, please wait until idle` 不说明是哪个 session 忙 —— 在多窗口下这条提示等于没说。
2. 需要用户澄清的请求（AskUserQuestion / Elicitation / 普通权限卡）超时后统一 `deny("Timeout")`，
   Agent 侧表现为被拒绝，用户离开电脑一段时间回来发现任务白跑了。

### 代码现状勘查（决定了第 3 项的真实范围）

| 路径 | 我们等待时长 | 写入 settings.json 的 hook timeout | 实际生效上限 |
|---|---|---|---|
| `POST /permission`（PermissionRequest） | 590s | `Some(600)`（installer.rs:147） | ≈600s |
| `POST /hook/elicitation`（Elicitation） | 590s | **`None`**（installer.rs:144） | **CC 默认 60s** |
| `POST /pi/permission` | 590s | 不经 settings.json（Pi extension 直连） | 590s |

结论：Elicitation 路径上我们等 590s 是无效的 —— Claude Code 在 60s 就掐断连接，
`WaiterCleanup` 随即回收 waiter。所以"超时改成 10 分钟"对 Elicitation 是**修 hook 配置**，
对 PermissionRequest 是**改成可配置**。

用户已手动在 `~/.claude/settings.json` 的 Elicitation 条目上加了 `"timeout": 600`。
但该条目带 `_owner: "cc-remote-seamless"` 标记，而 `install_claude_hooks` 在每次启动时
按 `_owner` 删除并用 `desired_hooks()` 重建 —— 重建出的条目不含 `timeout`。
因此**下次启动会把手改抹掉**，installer 必须同步修正。
（同事件下 Clawd on Desk 的条目无 `_owner`、命令中也不含 `127.0.0.1:23399`，会被保留。）

## 需求与决策

| # | 需求 | 决策 |
|---|---|---|
| 1 | session 序号 | 稳定序号、终身不变；跨 agent 共享同一编号空间；退出后号位留空不复用 |
| 1 | 展示范围 | IM（`/status` `/list` `/radar` `/p` 回执、推送消息前缀）+ 桌面悬浮窗 |
| 2 | busy 提示 | 带上 `#序号 项目 · #短id` |
| 3 | 超时时长 | 单一配置项 `general.clarify_timeout_secs`，默认 590，范围 30–590 |
| 3 | 超时默认回复范围 | 所有权限请求 |
| 3 | 非问题类工具的"默认" | `allow()` —— 等价于"选第一个选项" |

## 一、Session 序号

### 编号注册表

新增 `src-tauri/src/agent/index.rs`：进程级、跨 agent 共享的序号注册表。

```rust
/// 返回该 session 的稳定序号；首次见到时分配下一个整数，之后永远返回同一个值。
pub fn index_for(session_id: &str) -> u32;
```

- 内部 `Mutex<HashMap<String, u32>>` + `AtomicU32` 计数器，从 1 开始。
- **只增不删**：session 结束后其号位永久留空（可能出现 `#1 #3 #4`）。
  这是"终身不变"的代价，换来的是 `/switch 3` 在会话生命周期内永远指向同一个窗口。
- Claude Code 与 Pi 的 session 共用一个编号空间，`/switch 3` 无歧义。

### SessionInfo 扩展

`SessionInfo` 增加 `index: u32`（serde 直出 `index`，前端 `types.ts` 同步加字段）。
两个 connector 在 `discover_sessions()` 构造 `SessionInfo` 时调用 `index_for(&id)` 填入。

**所有会话列表按 `index` 升序排序。** 当前 `discover_sessions()` 直接遍历 HashMap，
顺序在每次调用间都可能变化 —— 这本身是缺陷，序号排序顺带修掉它。
受影响的读取点：`/list`、`/radar`、`/switch`、`/pin`、`/change`（`sessions.first()`）、
`engine.get_sessions()`、`lib.rs` 的初始 auto-bind（`sessions.last()`）。

### 标签渲染

`engine/label.rs` 新增：

```rust
/// `#2 cc_remote_seamless · #a3f2c1`；working_dir 缺失时 `#2 #a3f2c1`
pub fn indexed_label(index: u32, session_id: &str, working_dir: Option<&str>) -> String;
```

复用既有 `window_label` 作为后半段，避免两套格式漂移。

### /switch 参数解析

```
/switch 3        → 参数全为数字：先按序号精确匹配；未命中则退回 id 前缀匹配
/switch #3       → 强制按序号
/switch a3f2c1   → id 前缀匹配（现有行为，不变）
```

必须保留"数字未命中时退回前缀匹配"的路径：session id 是十六进制，
`3f2a...` 这样以数字开头的 id 合法且常见。

### 展示样例

```
/list
#1  <<idle>>   cc_remote_seamless · #a3f2c1   (/Volumes/green/project/cc_remote_seamless)
#3  <<busy>>   other_proj · #b7e912           (/Users/x/other_proj)

/status
Session: #1 cc_remote_seamless · #a3f2c1
Agent: claude-code
State: Idle
Dir: /Volumes/green/project/cc_remote_seamless
```

悬浮窗会话行在项目名前加 `#序号`，与 IM 使用同一套编号。

## 二、Busy 提示带 session 标识

`engine/slash.rs` 中 `/p` 的 busy 分支（当前第 57 行）改为：

```
⏳ [#3 other_proj · #b7e912] 正忙，请等待空闲后再发送
```

标识由 `indexed_label` 生成，与 `/list`、推送前缀完全一致。

## 三、澄清超时可配 + 超时默认回复

### 配置项

`general.clarify_timeout_secs`，默认 **590**，合法范围 **30–590**。
590 的上限来自 Claude Code hook `timeout: 600` —— 超过它我们的等待不会生效。
一个值同时约束 AskUserQuestion / Elicitation / 普通权限卡三条路径。

实现：
- `config/settings.rs` 补 `read_int(path, key, default) -> u64` 与 `write_int(path, key, v)`，
  与既有 bool 版同构：`toml_edit` 保留注释与密钥，临时文件 + rename 原子写。
  读到非整数或越界时钳制到合法范围并返回。
- 新增 `src-tauri/src/clarify_timeout.rs` 持有 `AtomicU64`，启动时从 config 初始化。
  `hook/server.rs` 三处 `Duration::from_secs(590)` 改为读该模块 —— 改设置后无需重启即生效。

### 修复 Elicitation 的 hook timeout

`hook/installer.rs:144` 的 `Elicitation` 条目从 `entry(..., None)` 改为 `entry(..., Some(600))`，
与 `PermissionRequest` 一致。

用户已手动在 settings.json 中加了 `"timeout": 600`，但那个条目带 `_owner: "cc-remote-seamless"`，
`install_claude_hooks` 每次启动都会按 `_owner` 删除重建，重建出的条目不含 `timeout` —— 手改会被抹掉。
所以这处 installer 修改是必须的，不是可选优化。

### 超时默认回复

新增 `src-tauri/src/hook/timeout_default.rs`，一个纯函数便于单测：

```rust
pub fn default_response(
    input: &serde_json::Value,
    pending_answers: &HashMap<String, String>,
) -> PermissionResponse;
```

分派规则：

- **input 含 `questions` 数组（AskUserQuestion）**：逐题取 `options[0].label`。
  - 多选题（`multiSelect: true`）同样只取第一个选项。
  - `pending_answers` 中已通过 `/answer Q1 2` 记录的答案**优先保留**，只补未答的题。
  - 返回 `allow_with(Some({ questions, answers }), None)`。
    `questions` 必须回显 —— AskUserQuestion 的 input schema 要求它，
    缺失会被 CC 以 schema 错误拒绝（既有 `answer_question` 已踩过此坑）。
  - 某题缺 `options` 或 `options` 为空 → 该题跳过，不写入 answers。
- **其他工具**：`allow()`。等价于权限卡上的"第一个选项"。

三处超时分支（`/permission`、`/hook/elicitation`、`/pi/permission`）替换
`PermissionResponse::deny("Timeout")` 为 `default_response(&entry.input, &entry.pending_answers)`。

注意：现有超时分支先 `remove(&request_id)` 再构造响应，而 `input`/`pending_answers`
在被移除的 entry 里。实现时需先取出 entry 再读取其字段。

### 超时必须留痕

新增 `HookEvent::PermissionTimedOut { session_id, tool, summary }`。
`lib.rs` 的 hook 事件循环收到后向绑定的 IM 推一条消息：

```
⚠️ [#3 other_proj · #b7e912] Bash 请求等待 590s 无人处理，已按默认放行
```

理由：本仓库上一个提交刚修"飞书消息静默丢失"。10 分钟后静默自动放行一条 Bash
而不留任何痕迹属于同一类问题 —— 用户必须能在 IM 历史里看到发生了什么。

### 设置页

Function 标签页新增数字输入项"澄清/权限请求超时（秒）"，范围 30–590，
说明文案需明确写出：**超时后请求将按默认放行（问题类取每题第一个选项，
其他工具等同 allow），包括文件写入与命令执行。**

- 后端命令：`get_clarify_timeout` / `set_clarify_timeout`（`commands.rs` + `lib.rs` 注册）。
- 前端 store 与 `preventSleep` 同构：后端为准，写入失败回滚 UI 值。
- 越界输入由后端钳制，前端展示钳制后的实际值。

## 风险

**"所有权限请求超时 allow" 等同于延迟 10 分钟生效的 auto-approve。**
无人看守时，Bash 命令与文件写入会在超时后自动执行。此行为已与用户确认，
通过设置页说明文案与 IM 超时通知两处使其可见。

## 测试计划

TDD：每项先写失败测试再实现。

Rust（`cargo test`）：
- `agent/index.rs`：连续分配递增；同一 id 重复查询稳定；已消失 session 的号位不被新 session 复用
- `engine/label.rs`：`indexed_label` 在 working_dir 存在 / 缺失 / 空串 / 多字节 id 下的输出
- `engine/slash.rs`：按序号切换命中；序号未命中时退回 id 前缀；`#3` 形式；busy 回复含标识；`/list` 按序号升序
- `hook/timeout_default.rs`：单问题；多问题；多选题取首项；部分已答时保留已答项；缺 options 的题被跳过；非问题输入返回 Allow
- `config/settings.rs`：int 读写往返；越界钳制；非整数回落默认；不破坏既有键、注释与密钥
- `hook/installer.rs`：Elicitation 条目带 `timeout: 600`

前端（`npm test`）：
- `stores/settings.test.ts`：clarify timeout 加载 / 写入 / 失败回滚
- `views/SettingsWindow.test.ts`：输入项渲染与范围约束

验证命令：`cargo test`（src-tauri）、`npm test`、`npm run build`。
