/**
 * 文件: cc_history_pi.ts
 * 用途: pi coding agent 的对话历史采集扩展 —— 把 pi 的对话按 Claude Code 同一套
 *       格式与目录 (~/.cc_history/<工程编码>.md) 落盘, 与 CC 历史共用一个查看器。
 *
 * 核心功能:
 *   1. 订阅 `input` 事件采集用户发言, 订阅 `message_end` + `agent_settled` 采集 agent 回复;
 *      与 Claude Code 的 UserPromptSubmit / Stop 两个 hook 一一对应, 语义完全对齐。
 *   2. 把事件转换成与 CC hook **同构**的 JSON, 经 stdin 交给既有的 cc_save_chat.py 落盘 ——
 *      存储格式、路径编码、session 分隔线等逻辑全部复用, 不在 TS 侧重复实现。
 *   3. 额外传 agent="pi" 与 project_dir=<session 起始目录>, 前者让网页区分来源,
 *      后者等价于 CC 的 CLAUDE_PROJECT_DIR (稳定入口目录, 不随会话内目录切换漂移)。
 *
 * 只记录用户发言与 agent 回复; 思考过程 (thinking 块)、工具调用与工具结果都不写入,
 * 与 CC 侧行为一致。
 *
 * 用法(部署):
 *   1. 确保 cc_save_chat.py 与 cc_history_common.py 已部署 (二者须同目录), 常见位置
 *      ~/.claude/hooks/ —— 本扩展会自动去那里找; 也可用环境变量显式指定:
 *        export CC_HISTORY_SAVE_SCRIPT=/Volumes/green/project/cc_history/cc_save_chat.py
 *   2. 把本文件拷到 pi 的扩展目录, 之后新开 pi 会话即自动生效:
 *        cp cc_history_pi.ts ~/.pi/agent/extensions/          # 全局(所有工程)
 *        cp cc_history_pi.ts <项目>/.pi/extensions/           # 仅当前项目
 *      或临时加载: pi -e /Volumes/green/project/cc_history/cc_history_pi.ts
 *   3. 查看历史 (与 CC 共用):
 *        python3 /Volumes/green/project/cc_history/cc_history_viewer.py serve
 *
 * 环境变量:
 *   CC_HISTORY_SAVE_SCRIPT  cc_save_chat.py 的绝对路径 (优先级最高)
 *   CC_HISTORY_PYTHON       python 解释器, 默认 "python3"
 *   CC_HISTORY_DEBUG        非空时 cc_save_chat.py 会写 ~/.cc_history/debug.log
 *
 * 说明:
 *   落盘失败 (脚本缺失 / python 不可用) 一律静默跳过, 绝不打断 pi 主流程;
 *   所有写入串行排队, 保证「用户发言先于本轮回复」的顺序不会因并发而错乱。
 */
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

/** 来源标记: 写入锚点的 agent 字段, 网页据此区分 CC / pi 两种对话。 */
const AGENT = "pi";
/** 落盘脚本单次执行的超时上限 (ms), 防止异常情况下卡住 pi 主流程。 */
const WRITE_TIMEOUT_MS = 5000;

/** 本扩展文件所在目录 (jiti 以 ESM 加载, import.meta.url 可用)。 */
const EXTENSION_DIR = dirname(fileURLToPath(import.meta.url));

/**
 * 定位 cc_save_chat.py。按优先级取第一个存在的路径:
 *   1. 环境变量 CC_HISTORY_SAVE_SCRIPT —— 显式指定, 便于直接指向源码目录调试;
 *   2. 本扩展同目录 —— 把三个文件一起拷到扩展目录的部署方式;
 *   3. ~/.claude/hooks/ —— 复用 Claude Code 侧已有的部署副本 (推荐, 无需拷两份)。
 * 都不存在则返回 undefined, 扩展随后静默停用。
 */
function resolveSaveScript(): string | undefined {
  const candidates = [
    process.env.CC_HISTORY_SAVE_SCRIPT,
    join(EXTENSION_DIR, "cc_save_chat.py"),
    join(homedir(), ".claude", "hooks", "cc_save_chat.py"),
  ];
  return candidates.find((p): p is string => Boolean(p) && existsSync(p!));
}

/** 与 cc_save_chat.py 约定的事件载荷 (字段名与 Claude Code hook 保持一致)。 */
interface SavePayload {
  hook_event_name: "UserPromptSubmit" | "Stop";
  /** UserPromptSubmit 用: 用户发言正文。 */
  prompt?: string;
  /** Stop 用: agent 本轮最终回复正文。 */
  last_assistant_message?: string;
  session_id: string;
  /** 触发时的真实工作目录, 写入锚点。 */
  cwd: string;
  /** 归档基准目录 (稳定入口目录), 等价于 CC 的 CLAUDE_PROJECT_DIR。 */
  project_dir: string;
  agent: typeof AGENT;
}

/**
 * 调用 cc_save_chat.py 落盘一条消息。
 * 失败 (脚本缺失 / 非零退出 / 超时) 只解析为 void, 不抛异常 —— 采集是旁路功能,
 * 任何问题都不应影响用户与 agent 的对话。
 */
function runSaveScript(script: string, payload: SavePayload): Promise<void> {
  return new Promise((resolve) => {
    let child: ReturnType<typeof spawn>;
    try {
      child = spawn(process.env.CC_HISTORY_PYTHON || "python3", [script], {
        stdio: ["pipe", "ignore", "ignore"],
        timeout: WRITE_TIMEOUT_MS,
      });
    } catch {
      resolve();
      return;
    }
    child.once("error", () => resolve());
    child.once("close", () => resolve());
    child.stdin?.once("error", () => resolve());   // 子进程提前退出时避免 EPIPE 抛出
    child.stdin?.end(JSON.stringify(payload));
  });
}

/**
 * 从 agent 消息中抽取纯文本正文。
 * content 可能是字符串, 也可能是内容块数组; 只取 type==="text" 的块,
 * thinking / toolCall 等一律丢弃 —— 与 CC 的 last_assistant_message 语义一致。
 */
function extractText(content: unknown): string {
  if (typeof content === "string") return content.trim();
  if (!Array.isArray(content)) return "";
  return content
    .filter((block: any) => block?.type === "text" && typeof block.text === "string")
    .map((block: any) => block.text)
    .join("")
    .trim();
}

/**
 * 归档基准目录: 优先取 session 起始目录 (写在会话头里, 全程不变),
 * 取不到再回退当前 cwd。作用等同 CC 的 CLAUDE_PROJECT_DIR: 同一会话的消息
 * 始终落到同一个 md, 不会因目录变化被拆散。
 */
function resolveProjectDir(ctx: ExtensionContext): string {
  return ctx.sessionManager.getCwd() || ctx.cwd;
}

export default function (pi: ExtensionAPI) {
  const script = resolveSaveScript();
  if (!script) return;                              // 未部署落盘脚本 -> 静默停用

  // 串行写入队列: 所有落盘按事件发生顺序排队, 避免并发追加导致消息交错。
  let queue: Promise<void> = Promise.resolve();
  const enqueue = (payload: SavePayload): Promise<void> => {
    queue = queue.then(() => runSaveScript(script, payload));
    return queue;
  };

  const buildPayload = (
    ctx: ExtensionContext,
    event: Pick<SavePayload, "hook_event_name" | "prompt" | "last_assistant_message">,
  ): SavePayload => ({
    ...event,
    session_id: ctx.sessionManager.getSessionId(),
    cwd: ctx.cwd,
    project_dir: resolveProjectDir(ctx),
    agent: AGENT,
  });

  // 本轮 agent 回复的最终文本。message_end 里持续覆盖 (工具调用轮次会产生多条
  // assistant 消息), agent_settled 时落盘最后一条 —— 对应 CC 的 last_assistant_message。
  let lastAssistantText = "";

  // 用户发言: input 事件拿到的是展开 skill / 模板之前的原始输入, 与用户实际敲下的内容一致。
  // 返回 continue 表示不干预后续处理。
  pi.on("input", async (event, ctx) => {
    const text = (event.text || "").trim();
    if (text) await enqueue(buildPayload(ctx, { hook_event_name: "UserPromptSubmit", prompt: text }));
    return { action: "continue" };
  });

  // 新一轮开始先清空缓存, 避免本轮没有文本回复时把上一轮的内容重复写入。
  pi.on("agent_start", async () => {
    lastAssistantText = "";
  });

  pi.on("message_end", async (event) => {
    if (event.message?.role !== "assistant") return;
    const text = extractText((event.message as any).content);
    if (text) lastAssistantText = text;
  });

  // agent_settled 表示 pi 不会再自动重试 / 压缩续跑 / 消费排队消息, 是本轮真正结束的时刻,
  // 语义与 CC 的 Stop hook 对齐 (agent_end 一轮内可能触发多次, 不适合作为落盘点)。
  pi.on("agent_settled", async (_event, ctx) => {
    const text = lastAssistantText;
    lastAssistantText = "";
    if (text) await enqueue(buildPayload(ctx, { hook_event_name: "Stop", last_assistant_message: text }));
  });
}
