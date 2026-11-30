# AGENTS.md — bilibili_cli

给 agent 的操作手册。功能与设计取舍看 `README.md`；把 `bcli` 用起来的说明书是 `SKILL.md`。

## 交付前的 gate

```bash
./scripts/gate.sh        # 全绿才算做完；任何一步红就不要提交
```

脚本按顺序跑五步并在末尾打一张汇总表：`lock`（`Cargo.lock` 与 `Cargo.toml` 一致）、`fmt`、`clippy -D warnings`、五个 crate 的 `cargo test`（逐 crate 比最少通过数，`cargo test` 空跑不算绿）、`replay`（基线 passed == total 且 total ≥ 174，`Fallback rate: 0.0%`）。退出码：**0 全绿 / 1 有红 / 2 本机缺 `rust-anything`**（gate 不完整，不是绿）；`--no-replay` 跳过第 5 步。

`parse` 与 `play` 目前没有单测，它们的正确性由 `replay` 基线与 `app` 的单测间接覆盖 —— 不要为了 gate 好看临时加测试。

`replay` 依赖本机的 `rust-anything`，所以在 CI 里不跑——**push 前必须本地跑过 `./scripts/gate.sh`，CI 绿不等于 gate 绿**。

## 发版（两步，其余全自动）

1. 改 `rust/app/Cargo.toml` 的 `version`。流水线会拿它与 tag 比对，不一致直接失败。
2. `git tag -a vX.Y.Z -m "变更清单" && git push origin main --tags`

tag message 原样成为 release notes，剩下交给 `.github/workflows/release.yml`（约 2 分钟）。
流水线细节见 `README.md` 的「发版」；token 与踩坑见父目录 `AGENTS.md` 的「GitHub Actions 发版流水线坑」。

一个 agent 常犯的错：只打 tag 不 bump `Cargo.toml`。流水线会拦下来，但白等一次 run。

## 不可破坏的不变量

- **stdout 只有一行交付物**（v2 信封），过程人话（下载进度、合并、字幕）走 stderr。新增输出用 `crate::ui::say`，它会按 `--text` 自动分流。
- `schema` 只增不删；改字段名是破坏性变更，必须升版本号并写进 release notes。
- 搜索只走匿名 gRPC `SearchAll`；字幕接口 `x/player/v2` **恒串行 + 300~800ms 抖动、并发 1**；403/412/429 或拦截页立即 `blocked`，不重试。
- 离线夹具（`BCLI_FIXTURE_DIR`）模式下禁止回落网络，否则基线会随线上播放量漂。

## 参数层有两个解析器

`cli.rs`（clap）和 `frontspec.rs`（Python argparse 复刻）必须同时改，只改一个会在解析阶段就报 `unrecognized arguments`。三个反复踩到的点：

- clap 别名：`--full` 是 `--desc` 的 alias，代码只能 `get_flag("desc")`；`get_flag("full")` 会 panic。
- 变长位置参数不能开 `allow_hyphen_values`，否则 `--lang all` 会被当成位置参数吃掉。
- 类型必须对齐：`cli.rs` 里声明 `OsString` 的，读取也要 `OsString`，按 `String` 读会 downcast panic。

## 多 agent 并行时按文件切所有权

一任务 = 一分支 = 一 worktree = 一写手。切分按文件，不按功能名：

- `cli.rs` / `frontspec.rs` / `front_texts.rs`：整块只给一个人（三个功能都要加参数，这里必冲突）
- `glue/err.rs`（信封）+ `glue/detail.rs`：整块只给一个人，其余人按签名调用
- 其他人按 `units/*.rs` 各占一个文件

合并顺序 = 依赖顺序（基座先合），合并后必须在合并态重跑一遍 gate——各分支自己绿不代表合并后绿。
