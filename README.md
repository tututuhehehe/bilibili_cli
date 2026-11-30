# bcli（bilibili_cli）

B 站取用工具：**搜 → 登录 → 列投稿 → 看详情 → 取字幕 → 下载**。纯 Rust 单二进制。

```
bcli                            # 本工具（Rust 二进制，~1.7MB）
~/.bilibili_cli/creds.json      # 登录态（600）
~/Documents/bilibili_content/   # 下载产物（字幕默认落临时目录）
```

- **默认输出 JSON**（`bilibili_cli.v2` 契约信封），人类可读输出加 `--text`。
- **无守护进程、无状态**：登录态一个文件，其余全是纯函数式调用，可任意 cron / agent 编排。
- **字幕是独立能力**：`bcli sub` 取 SRT/TXT/JSON，专门服务"让 AI 读视频内容"这条链。

---

## 安装

**Homebrew（macOS / Apple Silicon）**

```bash
brew tap tututuhehehe/bcli
brew trust tututuhehehe/bcli     # 个人 tap 的标准信任步骤
brew install bcli
```

> Apple Silicon 走 release 预编译二进制；Intel Mac / Linux 自动落源码构建路径
> （`brew install --build-from-source bcli`）。

**手动构建**

```bash
git clone https://github.com/tututuhehehe/bilibili_cli && cd bilibili_cli
cd rust/app && cargo build --release
# 产物 rust/app/target/release/bcli；或直接用仓库根的 bcli 启动脚本
```

运行时依赖：系统 `curl`（macOS 自带）、`ffmpeg`（合并音视频、下载视频时需要）、可选 `qrencode`（终端二维码）。
**不依赖 Python / Node 运行时。**

---

## 30 秒上手

```bash
bcli search "露营 装备"              # 搜视频（默认 10 条，JSON）
bcli search "露营" --full            # 要详情：简介 / 完整统计 / 分P
bcli info BV1GJ411x7h7               # 单条详情（与 --full 同一套字段）
bcli login                           # 网页扫码（决定 1080P / 字幕）
bcli sub BV1GJ411x7h7                # 取字幕 → 打印文件路径
bcli sub BV1GJ411x7h7 --format txt   # 纯文本台词，喂给 LLM
bcli dl BV1GJ411x7h7 --subs --cover  # 下载视频 + 字幕 + 封面
```

---

## 输出契约（v2）

`search` / `sub` / `info` 默认输出 **JSON、紧凑单行**。

**成功**

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{…}}
```

**失败**（stdout 同一行；人类可读细节同时打到 stderr）

```json
{"ok":false,"schema":"bilibili_cli.v2","error":{"code":"no_subtitle","message":"该视频没有可用字幕","hint":"这条没有可用字幕：换一条视频，或用 bcli info 看内容指标"}}
```

- `error.code` 是稳定枚举，`error.hint` 是**可直接执行的下一步**。
- `--json` 保留为无作用别名（默认已输出 JSON）；`--text` 走人类可读输出。
- 迁就旧调用面的 `--desc` 仍是 `--full` 的别名。

### error.code 与退出码

| code | 含义 | 退出码 |
|---|---|---|
| `invalid_input` / `invalid_target` | 参数或 BV 号 / 链接不合法 | 2 |
| `network_error` | 网络、DNS、TLS、超时、空响应 | 3 |
| `blocked` | 风控拦截（403/412/429 或网页拦截页） | 3 |
| `upstream_error` | 接口改版 / 服务端异常 | 3 |
| `no_result` / `no_subtitle` / `no_page` | 没搜到 / 没字幕 / 没这个分P | 4 |
| `auth_required` | 未登录或登录态失效 | 5 |
| `missing_dependency` | 缺 ffmpeg / qrencode | 6 |
| `permission_denied` | 大会员、充电专属、版权 | 7 |

**所有命令**默认都是这套信封（`search` / `sub` / `info` / `list` / `dl` / `doctor`）；
`--text` 恢复人类可读输出。过程中的人话（`→ [app] 视频 1080P`、`✓ 合并完成`、`字幕 x.srt`）
一律走 **stderr**，stdout 只留一行交付物。

---

## 命令

```bash
bcli help                      # 总览；bcli help <cmd> 看单命令详解
bcli search <关键词> [-n 10] [--sort X] [--users] [--full] [--cursor TOKEN] [--no-fill] [--text]
bcli sub <BV|链接...> [--page N | --all] [--lang CODE|all] [--format srt|txt|json] [-o DIR] [--text]
bcli info <BV|链接> [--text]
bcli login [--tv]
bcli list <uid|链接> [-n 20] [--rights] [--json]
bcli dl <BV|链接> [--audio] [--cover] [--quality Q] [--codec C] [--parallel N] [--subs] [--keep-parts] [-o DIR] [--json]
bcli doctor
```

### `search`

默认 `-n 10`，默认排序 `totalrank`（综合）。

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{"keyword":"露营","sort":"totalrank","count":10,"next":"<游标>",
 "items":[{"bvid":"BV18s1UzJEAd","title":"…","url":"https://www.bilibili.com/video/BV18s1UzJEAd",
   "author":{"mid":19035216,"name":"吃铁丝儿"},
   "play":621,"duration_sec":980,"published_at":"2026-11-30T20:00:00+08:00"}]}}
```

- 默认每条**只有 7 个键**（上面这些），够判断"要不要点开"。
- `next` 是服务端分页游标；`--cursor <token>` 从它续页。
- `--full` 追加：`aid`、`cover`、`desc`、`duration_text`、`pubdate`、`pages[]{page,cid,title,duration}`、`stats{play,danmaku,reply,favorite,coin,share,like}`。代价是每条多一次请求。
- **排序补数**：`--sort stow` 自动补 `favorite`，`--sort dm` 带 `danmaku`；`--no-fill` 关掉。
- `--users`：默认 `mid/name/url/fans`，`--full` 再加 `archives/level/sign/official/avatar`。
- **字幕不在 search 里返回**（任何情况下）。要看视频内容用 `bcli sub`。

### `sub`（字幕）

```bash
bcli sub BV1BT4y1u739                       # 默认第 1 个分P、中文优先、srt
bcli sub BV1BT4y1u739 --all --format txt    # 全部分P，纯文本
bcli sub BV1BT4y1u739 BV1GJ411x7h7 --lang all -o /tmp/subs
```

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{"count":1,"failed":0,"items":[
  {"bvid":"BV1BT4y1u739","cid":193200068,"page":1,"lang":"ai-zh","format":"srt",
   "path":"/var/folders/…/bcli-sub-1796010868-42137/BV1BT4y1u739.p1.ai-zh.srt","bytes":11963}]}}
```

- 位置参数支持**一条或多条**视频，逐个串行取；输出**恒为数组**，失败的条目进 `items[].error`。
- `--page N` 指定分P / `--all` 全部；`--lang CODE` 指定语言，`all` 取全部，默认中文优先。
- `--format srt`（默认，带时间轴）/ `txt`（纯台词）/ `json`（B 站原始条目）。
- 默认输出目录：**每次调用新建的临时目录**，路径在 `items[].path` 返回；`-o DIR` 指定则用之。
- **不是所有视频都有字幕**：没有时 `error.code = no_subtitle`（退出码 4），不要当失败重试。
- 字幕接口需要 cookie：未登录返回 `auth_required`（退出码 5），先 `bcli login`。

### `info`

与 `search --full` **同一套字段**（同一个 `fetch_detail` 实现），额外带 `entitlement`（权益）与 `channels`（app / tv 通道可用性探测）：

```
bvid, aid, cid, title, url, author{mid,name},
published_at, duration_sec, duration_text, desc, cover,
stats{play,danmaku,reply,favorite,coin,share,like},
pages[]{page,cid,title,duration}, subtitle_list[]{lan,lan_doc,url},
entitlement{…, my_access{state,text,best_quality,via}}, channels[{channel,ok,max_quality,…}]
```

`--text` 是人类可读版（分P 列表、权益、通道探测）。

### `list`（UP 主投稿）

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{"author":{"mid":"23947287","name":"小约翰可汗"},
 "total":270,"count":10,"items":[{"bvid":"BV1fbsb6GELA","title":"…","url":"https://www.bilibili.com/video/BV1fbsb6GELA",
 "published_at":"2026-11-20T11:00:00+08:00","duration_sec":2105,"play":533582,"badges":["充电专属"]}]}}
```

`--rights` 逐条追加 `entitlement`（多一次请求/条），`--text` 是人类可读列表。

### `doctor`

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{"ok":true,
 "checks":[{"name":"curl","ok":true,"detail":"已安装"},{"name":"login_web","ok":true,"detail":"<昵称>"},
           {"name":"api_space","ok":true,"detail":"270"},{"name":"api_search","ok":true,"detail":"0.81s"}],
 "binaries":[{"name":"ffmpeg","found":true}]}}
```

`data.ok` 是全项结论，退出码 `0` 全绿 / `3` 有硬性缺失（缺 ffmpeg 或接口不通）。`--text` 打印人类报告。

### `dl`

```json
{"ok":true,"schema":"bilibili_cli.v2","data":{"bvid":"BV1Zs1mz8EQR","title":"…","path":"/…/<标题>.m4a",
 "bytes":522713,"audio_only":true,"quality":"1080P","quality_id":80,"codec":"avc1.640033",
 "channel":"app","cover":null,"subs":["/…/<标题>.ai-zh.srt"],"info_json":"/…/<标题>.info.json"}}
```

`path` 是交付物绝对路径，`subs` 是本次写出的字幕文件，`info_json` 是旁路元数据。

`--parallel N`：分段并行下载（默认 4；`0/1` = 单流；上限 8；仅 ≥32MB 生效）。
同节点单连接被 CDN 压速时实测 **9.3×**；分段与单流产物 md5 逐字节一致。
`--subs` 复用 `sub` 的实现（全部语言、srt、失败静默跳过）；`--cover` 另存封面。

---

## 数据来源与风控纪律

全部接口在开发期**逐条实测**，下面记录的是"能稳定用"的路径，不是"文档上存在"的路径。

| 用途 | 接口 | 鉴权 | 备注 |
|---|---|---|---|
| 视频/UP 搜索 | `grpc.biliapi.net` → `bilibili.polymer.app.search.v1.Search/SearchAll` | 无 | gRPC，每页 20，匿名连打不触发风控 |
| UP 主搜索 | 同上 → `Search/SearchByType`（`type=2`） | 无 | `mid` 在 `Item.param` |
| 视频详情 | `api.bilibili.com/x/web-interface/view` | 无 | 分P、`rights`、统计、封面 |
| 简介 / 统计（gRPC 侧） | `bilibili.app.view.v1.View/View` | 无 | `arc.desc` / `arc.stat` |
| 投稿列表 | `app.bilibili.com/x/v2/space/archive/cursor` | appkey + md5 签名 | 匿名可用；绕开 web 端 WBI 的 412 |
| 播放流（app） | `api.bilibili.com/x/player/playurl` | appkey 签名 + cookie | 首选通道 |
| 播放流（tv） | `api.bilibili.com/x/tv/playurl` | TV appkey + `access_token` | 降级通道 |
| 字幕 | `api.bilibili.com/x/player/v2` → `subtitle_url` | cookie | 先拿 `cid`，再取字幕表 |
| 网页 / TV 扫码 | `passport.bilibili.com` | 无 / TV 签名 | cookie 在 poll 响应里 |

**风控纪律（代码里是硬约束，不是注释）**

- web 搜索 / 空间接口会被 **412 / gaia 挑战** → 一律不用；搜索只走匿名 gRPC，列表只走 app 签名接口。
- 字幕接口 `x/player/v2` 最敏感：**串行、逐条、请求间 300~800ms 抖动，并发恒为 1**。
- 循环请求（`search --full` 逐条、排序补数、`sub` 多条、`--all` 分P）全部串行 + 抖动。
- 每个请求最多 2 次重试且只对网络类；收到 **403/412/429 或 HTML 拦截页即 `blocked`，不重试**。
- 同一进程内对同一 `bvid` / `bvid@cid` 只请求一次（详情与字幕表都有去重）。
- UA 纪律：API 请求用对应端 UA；下载流必须浏览器 UA + Referer（BiliDroid UA 直连流会被 CDN 403）。

---

## 实测结论（省得重复踩）

1. **TV 端对普通 UGC 零收益**：app / tv 同视频逐帧 PSNR = ∞，差异仅 CDN 主机；app 的 CDN 更稳。默认顺序 `app → tv`。
2. **权益绑定账号**：匿名 480P；cookie → 1080P；1080P+/4K 要大会员；充电专属要充电。
3. **App 搜索是 gRPC 不是 REST**：`x/v2/search/type` 已空壳；搜索卡不带简介，`--full` 才补。
4. **搜索卡只有播放量与弹幕数**，收藏/点赞/投币/评论只能靠 View 逐条补 —— 这就是 `--sort stow` 需要补数的原因。
5. **搜索排序实时抖动**（totalrank 第 2 条起会变）：任何对照验收一律配对跑。
6. **长视频慢的根因是单连接压速**：≥32MB 自动分段并行。
7. **不是所有视频都有字幕**：有 AI 字幕的占多数，人工字幕少；拿不到就是拿不到，不要重试。

---

## 产物与 `.info.json`

```
~/Documents/bilibili_content/<UP主>/<YYYY-MM-DD>_<标题>.mp4    # 或 .m4a
                                   同名 .info.json
                                   同名 .jpg                    # --cover 时
```

`.info.json` 现在是 v2 命名：`schema: "bilibili_cli.v2"`、`bvid`（原 `id`）、`author.mid`（原 `author.uid`）。

字幕（`dl --subs` 或 `sub -o DIR`）：`<bvid>.p<page>.<lang>.srt|txt|json`。

---

## 开发与测试

```
rust/app                       前门二进制（clap + frontspec + glue + units）
rust/{proto,parse,play,sign}   纯单元库（proto/sign 有单测；parse/play 暂无，由 replay 基线间接覆盖）
rust/app-cases/                174 条离线回归基线（trycmd 格式）
```

**gate（每次改动都要全绿）**

```bash
./scripts/gate.sh        # lock / fmt / clippy / 5 个 crate 的测试 / replay，一条命令跑完
```

`replay`（174 条离线基线）依赖本机的 `rust-anything`，**不进 CI**，所以 GitHub Actions 绿不等于 gate 绿——push 前必须本地跑过 `./scripts/gate.sh`。缺 `rust-anything` 时脚本以退出码 2 结束（不算绿），只想跑前四步用 `--no-replay`。

- `frontspec.rs` 是 Python argparse 的逐字节复刻层（参数报错、帮助文本、缩写、负数值）；
  改 CLI 必须同时改 `cli.rs` 与 `frontspec.rs`，否则 frontspec 会先报 `unrecognized arguments`。
- 离线基线靠 `BCLI_FIXTURE_DIR` 夹具；夹具模式下**禁止回落网络**，否则基线会跟着线上播放量漂。
- `SKILL.md` 是给 agent 的使用说明（命令、信封、错误码、字幕工作流、省上下文建议）。

---

## 发版

打 tag 即发版，流水线在 `.github/workflows/release.yml`：

```bash
# 1. 改 rust/app/Cargo.toml 的 version（必须与 tag 一致，流水线会校验）
# 2. 打 annotated tag（tag message 会成为 release notes）
git tag -a v2.2.0 -m "v2.2.0 —— 变更清单"
git push origin main --tags
```

流水线做四件事：

1. **gate**：`cargo fmt --check` / `clippy -D warnings` / 5 个 crate 的 `cargo test`（arm64 macOS runner）
2. **build**：`cargo build --release --locked` → `strip` → `bcli-aarch64-macos.tar.gz`
3. **release**：建 GitHub Release 并上传二进制资产
4. **tap**：算源码 tarball 与资产的 sha256，改 `homebrew-bcli` 公式并推送

前置：仓库 secret **`HOMEBREW_TAP_TOKEN`**（fine-grained PAT，只有 `homebrew-bcli` 的 `contents: write`）。
没配这个 secret 时，流水线会停在 tap 那步并明确报错——不会静默发一个指向旧版本的公式。

`replay`（离线基线）不在 CI 里跑：它依赖 `rust-anything`，本地 `push` 前跑一遍即可。

## 路线图

- `follow`：拉关注列表初始化订阅（`x/relation/followings`，需登录）。
- 番剧：`playurl_type=2` + `ep_id`；`pgc/view/web/season` 看剧集。
- 笔记流水线：`bcli sub --format txt` → LLM 结构化笔记。
- 弹幕（XML / ASS）与批量选集：目前不做，`bilix` / `yutto` 已经做得很好。

---

## 致谢

- **[bilibili-API-collect](https://github.com/SocialSisterYi/bilibili-API-collect)** —— B 站接口社区知识库。
- **[rust-anything](https://github.com/erkamyaman/rust-anything)** —— Python → Rust 迁移工具链（record / replay / lift），本仓库的 174 条行为基线与逐字节对齐工作流由它驱动。
- **[BBDown](https://github.com/nilaoda/BBDown)**、**[yutto](https://github.com/yutto-dev/yutto)**、**[bdl](https://github.com/Yuelioi/bdl)**、**[bilix](https://github.com/HFrost0/bilix)** —— 同类开源项目，本项目的 `--cover`、分段并行与字幕格式对标来自它们。
- 原版 Python 实现保留在 `legacy-python` 分支；`main` 只有 Rust。
