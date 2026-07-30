# `/r` 需求灵感速记命令 — 设计

日期：2026-07-30

## 背景与动机

在手机上想到的需求灵感，目前只有两条路：用 `/p` 发给 agent（污染会话，agent 会当成任务去执行），
或者自己记在别处（脱离 cc-remote，回到电脑前还要再找一遍）。需要一条只做"记下来"的命令。

### 代码现状勘查（一处必须先修的缺陷）

`src-tauri/src/engine/slash.rs:28-31` 按首个**空格**切分命令与参数：

```rust
let (cmd, args) = match text.find(' ') {
    Some(i) => (&text[..i], text[i+1..].trim()),
    None => (text, ""),
};
```

在飞书手机端换行发送时——`/r` 回车再写正文——第一个空格出现在正文中间，命令被解析成
`/r\n把` 这类字符串，直接落到 `_ =>` 分支回 "Unknown command"。手机上写长灵感几乎必然换行，
所以这不是边角情况，而是 `/r` 的主要使用路径。`/p` 有同样的问题。

修法：按首个**空白字符**切分（`char::is_whitespace`）。

## 需求与决策

| # | 项 | 决策 |
|---|---|---|
| 命令 | 名称 | `/r <文本>` |
| 存储 | 文件粒度 | 全部追加到同一个文件 |
| 存储 | 路径 | `~/.cc-remote/ideas.md`（复用现有配置目录，不新建 `~/cc_remote`） |
| 内容 | 时间戳 | 本机时间，`YYYY-MM-DD HH:MM:SS` |
| 内容 | 项目上下文 | 带上当前绑定会话的项目名；未绑定则省略 |
| 回执 | 内容 | 确认 + 文件名 |
| 前置条件 | 是否需绑定会话 | 不需要 |

## 命令行为

`/r <文本>` 把文本追加到 `~/.cc-remote/ideas.md`，不触碰任何 agent 会话。

- **不要求绑定会话**：灵感不发给 agent，没有理由先 `/switch`。
- 已绑定且会话仍可发现时，记下项目名；未绑定或会话已消失则只记时间。
- 正文**原样保留**，包括换行。
- 空参数回用法提示，不写文件。

## 文件格式

```markdown
## 2026-07-30 21:40:32 · cc_remote_seamless

把 session 列表改成可拖拽排序

## 2026-07-30 22:03:11

考虑支持 Windows 的注入
```

- 时间用**本机时间**而非 UTC：这是给人读的日志，UTC 会让回顾时反复换算。
- 项目名取自当前绑定会话 `working_dir` 的最后一段，与 `/list` 显示的项目名同源。
- 分隔符与 `label.rs` 一致，使用 U+00B7 中点，两侧各一个空格。

## 代码结构

新增 `src-tauri/src/engine/ideas.rs`，纯函数与副作用分开以便测试：

```rust
/// 格式化一条条目（纯函数）
fn format_entry(now: DateTime<Local>, project: Option<&str>, text: &str) -> String

/// 追加到文件，必要时创建父目录与文件
pub fn append(path: &Path, entry: &str) -> Result<(), String>

/// 命令入口，返回给用户的回执
pub async fn record(
    args: &str,
    chat_id: &str,
    bindings: &Arc<BindingStore>,
    agents: &HashMap<String, Arc<dyn AgentConnector>>,
) -> SlashResult
```

`src-tauri/src/engine/slash.rs` 的改动仅三处：

1. `pub mod ideas;` 声明（在 `engine/mod.rs`）
2. 分发加一行 `"/r" => ideas::record(args, chat_id, bindings, agents).await`
3. `HELP_TEXT` 加一行 `/r <text> - 记录需求灵感到 ideas.md`
4. 命令切分改为按首个空白字符

## 错误处理

写盘失败**必须回报给用户，绝不静默**——一条丢掉的灵感是看不见的，用户会以为已存下。

- 失败回执：`❌ 记录失败：<原因>，请重发`
- 成功回执：`✅ 已记录 ideas.md`

## 测试计划

TDD，每项先写失败测试。

`ideas.rs` 单元测试：
- `format_entry`：带项目名 / 不带项目名 / 多行正文 / 正文以 `## ` 开头（不得破坏文件结构）/ 正文首尾空白
- `append`：文件不存在时创建；已有内容后追加而非覆盖；父目录不存在时创建；两次追加之间有空行分隔
- `record`：空参数回用法且不写文件；未绑定会话时不带项目名；绑定的会话已消失时不带项目名

`slash.rs` 单元测试：
- 命令切分：`/r` 后紧跟换行的多行消息被正确解析为 `cmd="/r"` + 完整正文（同时是上述缺陷的回归测试）
- `/p` 的多行消息同样被正确解析

验证命令：`cargo test`（在 `src-tauri/` 下）。前端不涉及。

## 不做什么

- 不做标签、分类、搜索、编辑、删除。文件是 Markdown，用编辑器改比造命令便宜。
- 不做按日期或项目分文件。单文件足够，真有拆分压力时再说。
- 不推送到 IM 之外的任何地方。
