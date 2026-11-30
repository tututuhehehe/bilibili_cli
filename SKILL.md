---
name: bcli
description: B 站取用工具（bcli）：按关键词找视频、读视频内容（字幕）、看单条详情、下载视频/音频。当需要从 B 站找素材、判断一条视频讲什么、或把视频台词取成文本喂给后续步骤时使用。
---

# bcli — 给 agent 用的 B 站取用工具

单二进制 `bcli`。默认输出**紧凑单行 JSON**（契约信封 `bilibili_cli.v2`）到 stdout，
人类可读提示走 stderr。要看人类排版才加 `--text`。

## 何时用

- **找视频**：只知道关键词 / UP 主，要拿 `bvid` → `bcli search`
- **读视频内容**：要视频讲了什么（台词、观点、字幕）→ `bcli sub` 取字幕，读 SRT/TXT
- **判断值不值得点开**：播放 / 点赞 / 收藏、要不要大会员或充电 → `bcli info`
- **拿走视频或音频本体** → `bcli dl`

## 标准工作流：search → sub → 读字幕

```bash
# 1) 找候选：JSON 里 data.items[].bvid
bcli search "露营 装备" -n 10

# 2) 取字幕（默认 SRT；文件名形如 <BV>_P1_<lang>.srt）
bcli sub BV1ocsd6jErz

# 3) 读字幕：按需 grep / 分段读，不要整篇塞进上下文
bcli sub BV1ocsd6jErz --format txt -o /tmp/subs   # 纯台词更好切
```

完成判据：拿到 `.srt` / `.txt` 文件路径（文件系统里能 `ls` 到），或明确收到
`no_subtitle`（说明这条视频没有字幕，换一条，不要重试）。

只看视频值不值得读、不需要台词时，跳过 sub：

```bash
bcli info BV1ocsd6jErz        # stats + entitlement + 通道
```

## 命令与关键 flag

| 命令 | 用途 | 关键 flag |
|---|---|---|
| `search <关键词>` | 搜索（App gRPC，匿名可用） | `-n`（默认 10，上限 100）、`--sort totalrank\|play\|new\|dm\|stow`、`--users`、`--full`、`--cursor <token>`、`--no-fill`、`--text` |
| `sub <BV...>` | 取字幕（srt / txt / json） | `--page N`、`--all`、`--lang <code\|all>`、`--format srt\|txt\|json`、`-o DIR`、`--text` |
| `info <BV>` | 单条详情（与 `search --full` 字段一致） | `--text` |
| `list <uid>` | UP 主近 N 条投稿 | `-n`（默认 20）、`--rights`、`--text` |
| `dl <BV>` | 下载视频 / 音频 | `--audio`、`--quality`、`--subs`、`-o DIR`、`--text` |
| `doctor` | 环境 / 登录态 / 接口连通自检 | `--text`（默认输出 `data.checks[]`） |

**所有命令**默认输出 JSON 信封；`--text` 是人类可读输出，`--json` 是无作用别名。
过程进度（下载 / 合并 / 字幕）走 stderr，stdout 只有一行交付物。`bcli help <command>` 有全文。

## 输出信封

成功：

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{…}}
```

失败（stdout 也是这一行，人类细节在 stderr）：

```json
{"ok":false,"schema":"bilibili_cli.v2","error":{"code":"no_subtitle","message":"…","hint":"…"}}
```

脚本里先看 `ok`，再看 `error.code`；`error.hint` 是可直接执行的下一步。

### error.code

| code | 含义 | 该做什么 |
|---|---|---|
| `invalid_input` | 参数 / BV 号 / 链接不合法 | `bcli help <command>` 核对用法 |
| `network_error` | 网络、DNS、TLS、超时、空响应 | 检查网络后重试；持续失败跑 `bcli doctor` |
| `blocked` | 风控拦截（403/412/429 或网页拦截页） | 等几分钟、减少 `-n`；不要立刻重试 |
| `auth_required` | 未登录 / 登录态失效 | `bcli login` |
| `permission_denied` | 大会员 / 充电专属 / 版权限制 | 换一条视频，或换有权益的账号 |
| `not_found` | 视频不存在 / 已删 | 核对 `bvid`，先 `search` 拿到再复制 |
| `no_result` | 搜索无结果 | 换关键词，或 `--sort play` 看热门 |
| `no_subtitle` | 这条视频没有字幕 | 换一条；这是内容问题，不是可重试错误 |
| `upstream_error` | 接口改版 / 服务端错误 | 稍后重试；持续出现请上报 |
| `missing_dependency` | 缺 curl / ffmpeg / qrencode | 装上再跑（`brew install ffmpeg qrencode`） |
| `internal` | 未预期 | 重试一次；持续出现请上报 |

### 退出码

| 码 | 含义 |
|---|---|
| 0 | 成功 |
| 2 | 参数错 |
| 3 | 网络或接口失败 |
| 4 | 无结果 / 无字幕 |
| 5 | 需要登录 |
| 6 | 缺依赖 |
| 7 | 权益不足（大会员 / 充电） |

## 字幕的限制（先知道这些再决定用不用）

- 字幕需要**登录态**（cookie）：没登录时 `data.subtitle_list` 为 `[]`，先 `bcli login`。
- **不是所有视频都有字幕**：没有时返回 `no_subtitle`（退出码 4），换一条视频，别重试。
- 字幕**逐条探测**：一条视频一请求，多条 BV / `--all` 分P 时是串行 + 抖动（300~800ms），
  P 多的视频会慢，别并发调多个 `bcli sub`。
- 字幕地址带时效签名（`auth_key`）：拿到就下载，不要缓存 URL 以后再用。
- 一个视频可能有多种语言（`ai-zh`、`zh-CN`…），`--lang all`（默认）全取，
  只要一种就 `--lang ai-zh`。
- 搜索里**不返回字幕**：`search --full` 只补简介 / 统计 / 封面，要台词必须走 `sub`。

## 省上下文

- `-n` 默认 10 已经够筛：先用 10 条看标题，命中再 `sub`；要更多用 `--cursor` 翻页。
- `--full` 每条多一次请求（10 条 ≈ 10 次）：只在需要简介 / 统计时用，
  单条深看 cheaper 的做法是 `bcli info <bvid>`。
- `--no-fill` 关掉自动翻页补齐，拿「这一页原始结果」，`-n` 大于 20 时才省时间。
- 字幕用 `--format txt` + `grep` / 分段读，比整篇 SRT 塞进上下文省得多。
- 输出是单行 JSON，用 `jq -r '.data.items[].bvid'` 取字段，不要打印整个信封。

## 风控纪律（照做，别绕）

- 搜索只走 App gRPC 匿名接口（`bilibili.polymer.app.search.v1`）：
  **不要**改成 web 搜索或空间接口（实测 412 / gaia）。
- 详情只走 `x/web-interface/view`（无签名、无登录、单条 1 次）。
- 任何循环（`--full` 补数、多条 `sub`、`--all` 分P）都串行 + 抖动，失败单条降级继续。
- 遇到 `blocked` 就停：等几分钟，或减少 `-n`，不要连环重试。

## 边界

- 不做订阅 / 轮询：要按 UP 主追踪，调用方自己用 `bcli list <uid> --json` 编排。
- 不碰番剧 / 影视（PGC），不绕过大会员 / 充电付费墙。
- 不提供 `bcli skills install` 之类的自装机制：本文件就是全部说明。
