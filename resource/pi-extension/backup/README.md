# Pi 扩展备份

本目录是 `~/.pi/agent/extensions/` 下已安装 pi 扩展的项目内备份快照，用于留痕与恢复。

| 文件 | 说明 | 权威来源 |
| --- | --- | --- |
| `cc-remote.ts` | 本项目的 pi 扩展（会话上报、注入服务、hook 转发） | `resource/pi-extension/cc-remote.ts`（app 启动时安装到 `~/.pi/agent/extensions/`） |
| `cc_history_pi.ts` | 外部扩展备份（非本项目维护） | 见备份文件本身 |
| `yy-media.ts` | 外部扩展备份（非本项目维护） | 见备份文件本身 |

说明：
- `cc-remote.ts` 的权威副本是 `resource/pi-extension/cc-remote.ts`，本目录中的同名文件已与其保持一致。
- 其余为其它工具安装的扩展，仅作快照备份，不由本项目安装或更新。
