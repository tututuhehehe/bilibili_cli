//! Glue from the front door to `proto-rs`：`search` 命令。
//! 逐字对齐 `cmd_search`（bilibili_cli.py:1409）的输出与退出码。

use std::collections::HashMap;
use std::ffi::OsString;
use std::process::ExitCode;

use clap::ArgMatches;
use serde_json::{Map, Value, json};

use crate::glue::creds::load_creds;
use crate::glue::err::{CliError, Failure, fail_exit};
use crate::glue::grpc::{SearchOpts, grpc_search, grpc_view, is_blocked_failure, jitter_sleep, search_collect};
use crate::glue::http::{FetchSpec, fetch_json, view};

/// 契约信封版本（MERGE-HOOK：并入 A 的 `glue::err` 后改用其常量）。
pub const SCHEMA_V2: &str = "bilibili_cli.v2";

/// 成功信封：`{"ok":true,"schema":…,"data":{…}}`。
/// MERGE-HOOK(任务 A)：换成 `glue::err::ok_line`。
pub fn ok_line(data: Value) -> String {
    let mut env = Map::new();
    env.insert("ok".into(), json!(true));
    env.insert("schema".into(), json!(SCHEMA_V2));
    env.insert("data".into(), data);
    serde_json::to_string_pretty(&Value::Object(env)).unwrap_or_default()
}

/// 失败信封：`{"ok":false,"schema":…,"error":{"code":…,"message":…}}`。
/// MERGE-HOOK(任务 A)：换成 `glue::err::err_line`。
pub fn err_line(code: &str, message: &str) -> String {
    let mut env = Map::new();
    env.insert("ok".into(), json!(false));
    env.insert("schema".into(), json!(SCHEMA_V2));
    let mut e = Map::new();
    e.insert("code".into(), json!(code));
    e.insert("message".into(), json!(message));
    env.insert("error".into(), Value::Object(e));
    serde_json::to_string_pretty(&Value::Object(env)).unwrap_or_default()
}

/// 失败收尾：默认（JSON）模式把错误也装进信封，`--text` 保持人类报错。
/// `error.code` 用错误分层名（`blocked` / `interface` / `network` …），退出码与
/// `glue::err::fail_exit` 同映射（rights→7 / auth→5 / missing→6 / 其余→3）。
fn json_error(f: Failure, text: bool) -> Result<u32, Failure> {
    if text {
        return Err(f);
    }
    match f {
        Failure::Cli(e) => {
            println!("{}", err_line(e.category, &e.summary));
            let code = match e.category {
                "rights" => 7,
                "auth" => 5,
                "missing" => 6,
                _ => 3,
            };
            Ok(code)
        }
        other => Err(other),
    }
}

pub fn run(command: &str, matches: &ArgMatches) -> ExitCode {
    if command == "doctor" {
        return match cmd_doctor() {
            Ok(code) => ExitCode::from(code as u8),
            Err(f) => fail_exit(f),
        };
    }
    let keyword = matches
        .get_one::<OsString>("keyword")
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args = SearchArgs {
        keyword,
        n: (*matches.get_one::<i64>("limit").unwrap_or(&10)).clamp(1, 100) as usize,
        sort: matches
            .get_one::<String>("sort")
            .cloned()
            .unwrap_or_else(|| "totalrank".into()),
        users: matches.get_flag("users"),
        desc: matches.get_flag("desc"),
        text: matches.get_flag("text"),
        full: matches.get_flag("full"),
        no_fill: matches.get_flag("no_fill"),
        cursor: matches.get_one::<String>("cursor").cloned(),
    };

    match cmd_search(&args) {
        Ok(code) => ExitCode::from(code as u8),
        Err(f) => fail_exit(f),
    }
}

/// `search` 的入参（`--json` 只是兼容旧调用面的空操作：默认已是 JSON）。
struct SearchArgs {
    keyword: String,
    n: usize,
    sort: String,
    users: bool,
    desc: bool,
    text: bool,
    full: bool,
    no_fill: bool,
    cursor: Option<String>,
}

fn cmd_doctor() -> Result<u32, Failure> {
    use crate::glue::creds::load_creds;
    use crate::glue::download::which;
    use crate::glue::err::report;
    use crate::glue::http::{nav_name, user_videos};

    let mut ok = true;
    println!("环境检查：");
    for name in ["curl", "ffmpeg", "qrencode", "uv"] {
        let mark = if which(name).is_some() { "✓" } else { "·" };
        println!("  {mark} {name}");
    }
    let ff = which("ffmpeg").is_some();
    println!("  {} ffmpeg（合并音视频必需）", if ff { "✓" } else { "✗" });
    ok = ok && ff;

    let c = load_creds();
    println!("登录态：");
    let cookie = c
        .get("cookie")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if !cookie.is_empty() {
        let who = nav_name(&cookie)?;
        let who_disp = if who.is_empty() {
            String::new()
        } else {
            format!("（{who}）")
        };
        let saved = c.get("saved_at").and_then(|x| x.as_i64()).unwrap_or(0);
        let saved_disp = if saved != 0 {
            parse::port::iso(saved).map_err(Failure::Raw)?[..10].to_string()
        } else {
            "未知".to_string()
        };
        println!("  ✓ 网页 cookie{who_disp} · 保存于 {saved_disp}");
    } else {
        println!("  · 未登录网页（只能拿 480P）");
    }
    if c.get("tv_access_token")
        .and_then(|x| x.as_str())
        .is_some_and(|t| !t.is_empty())
    {
        println!("  ✓ TV access_token（TV 通道可用）");
    } else {
        println!("  · 未登录 TV（TV 通道会跳过）");
    }

    match user_videos("23947287", 3) {
        Ok(v) => println!(
            "环境接口：✓ 投稿接口连通（样例 {} 条）",
            v.get("total").and_then(|x| x.as_i64()).unwrap_or(0)
        ),
        Err(Failure::Cli(e)) => {
            println!("环境接口：✗");
            report(&e);
            ok = false;
        }
        Err(other) => return Err(other),
    }

    let t0 = std::time::Instant::now();
    match grpc_search("露营", 1, "totalrank", false, false) {
        Ok(hits) => {
            let dt = t0.elapsed().as_secs_f64();
            if let Some(first) = hits.first() {
                let t24: String = first
                    .get("title")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .chars()
                    .take(24)
                    .collect();
                println!("搜索接口：✓ gRPC 搜索连通（{dt:.1}s，样例「{t24}」）");
            } else {
                println!("搜索接口：✗ gRPC 返回空（接口可能改版）");
                ok = false;
            }
        }
        Err(Failure::Cli(e)) => {
            println!("搜索接口：✗");
            report(&e);
            ok = false;
        }
        Err(other) => return Err(other),
    }
    Ok(if ok { 0 } else { 3 })
}

fn s_of(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn i64_of(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_i64()).unwrap_or(0)
}

/// `SORT_LABEL`（bilibili_cli.py:1115）。
fn sort_label(sort: &str) -> &str {
    match sort {
        "totalrank" => "综合",
        "play" => "最多播放",
        "new" => "最新",
        "dm" => "最多弹幕",
        "stow" => "最多收藏",
        other => other,
    }
}

/// `search` 主流程：分页 → 裁剪/补数 → JSON 信封或 `--text` 人类输出。
fn cmd_search(a: &SearchArgs) -> Result<u32, Failure> {
    let opts = SearchOpts {
        keyword: &a.keyword,
        sort: &a.sort,
        users: a.users,
        cursor: a.cursor.as_deref(),
    };
    let page = match search_collect(&opts, a.n) {
        Ok(page) => page,
        Err(f) => return json_error(f, a.text),
    };
    if page.items.is_empty() {
        if a.text {
            eprintln!("没有结果：{}", a.keyword);
            return Ok(4);
        }
        println!(
            "{}",
            err_line("no_result", &format!("没有结果：{}", a.keyword))
        );
        return Ok(4);
    }

    // `--text`：人类输出逐字保持旧样式（渲染靠底层原始数据，不因 JSON 裁剪而降级）。
    if a.text {
        let mut items = page.items;
        if a.desc {
            fill_desc(&mut items)?;
        }
        return render_text(&items, &a.keyword, &a.sort, a.users, a.desc);
    }

    // 排序补数：`stow` 必有 favorite、`dm` 必有 danmaku；`--no-fill` 关闭。
    let fill_key = if a.users || a.no_fill {
        None
    } else {
        match a.sort.as_str() {
            "stow" | "favorite" => Some("favorite"),
            "dm" | "danmaku" => Some("danmaku"),
            _ => None,
        }
    };

    let mut cache = DetailCache::default();
    let mut items: Vec<Value> = Vec::with_capacity(page.items.len());
    for raw in &page.items {
        if a.users {
            items.push(shape_user(raw, a.full));
            continue;
        }
        let bvid = s_of(raw, "bvid");
        let detail = if (a.full || fill_key.is_some()) && !bvid.is_empty() {
            match cache.get(&bvid, a.full) {
                Ok(v) => v,
                Err(f) => return json_error(f, a.text),
            }
        } else {
            None
        };
        let mut item = shape_video(raw, detail.as_ref(), a.full)?;
        if let Some(key) = fill_key
            && let Some(d) = &detail
        {
            let v = d
                .get("stats")
                .and_then(|s| s.get(key))
                .cloned()
                .or_else(|| d.get(key).cloned())
                .filter(|v| !v.is_null());
            if let Some(v) = v
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert(key.to_string(), v);
            }
        }
        items.push(item);
    }

    let mut data = Map::new();
    data.insert("keyword".into(), json!(a.keyword));
    data.insert("sort".into(), json!(a.sort));
    data.insert("count".into(), json!(items.len()));
    data.insert("next".into(), json!(page.next));
    data.insert("items".into(), Value::Array(items));
    println!("{}", ok_line(Value::Object(data)));
    Ok(0)
}

// ── 默认输出裁剪（每类只留约定字段）────────────────────────────────────────

/// 视频卡：默认 7 键（bvid/title/url/author/play/duration_sec/published_at）。
/// `--full` 再按 `detail` 追加 aid/cover/duration_text/pubdate/desc/stats/pages/subtitle_list。
/// `detail` 为 `None`（取详情失败）时这些字段整体缺省——该条降级，不影响其它条。
fn shape_video(raw: &Value, detail: Option<&Value>, full: bool) -> Result<Value, Failure> {
    let bvid = s_of(raw, "bvid");
    let mut out = Map::new();
    out.insert("bvid".into(), json!(bvid));
    out.insert("title".into(), json!(s_of(raw, "title")));
    out.insert("url".into(), json!(s_of(raw, "url")));
    let mut author = Map::new();
    author.insert("mid".into(), raw.get("mid").cloned().unwrap_or(json!(0)));
    author.insert("name".into(), json!(s_of(raw, "author")));
    out.insert("author".into(), Value::Object(author));
    out.insert("play".into(), raw.get("play").cloned().unwrap_or(json!(0)));
    out.insert("duration_sec".into(), json!(i64_of(raw, "duration_sec")));
    let pubdate = i64_of(raw, "pubdate");
    out.insert(
        "published_at".into(),
        if pubdate != 0 {
            json!(parse::port::iso(pubdate).map_err(Failure::Raw)?)
        } else {
            json!(null)
        },
    );
    if full
        && let Some(d) = detail
    {
        let pick = |k: &str| d.get(k).cloned().unwrap_or(json!(null));
        let or_raw = |k: &str| {
            d.get(k)
                .cloned()
                .or_else(|| raw.get(k).cloned())
                .unwrap_or(json!(null))
        };
        out.insert(
            "aid".into(),
            d.get("aid").cloned().unwrap_or_else(|| or_raw("aid")),
        );
        out.insert(
            "cover".into(),
            d.get("cover")
                .or_else(|| d.get("pic"))
                .cloned()
                .unwrap_or_else(|| raw.get("cover").cloned().unwrap_or(json!(null))),
        );
        out.insert("duration_text".into(), or_raw("duration_text"));
        out.insert(
            "pubdate".into(),
            d.get("pubdate").cloned().unwrap_or(json!(pubdate)),
        );
        out.insert("desc".into(), d.get("desc").cloned().unwrap_or(json!("")));
        out.insert("stats".into(), pick("stats"));
        out.insert("pages".into(), d.get("pages").cloned().unwrap_or(json!([])));
        out.insert(
            "subtitle_list".into(),
            d.get("subtitle_list").cloned().unwrap_or(json!([])),
        );
    }
    Ok(Value::Object(out))
}

/// UP 主卡：默认 4 键（mid/name/url/fans），`--full` 追加 archives/level/sign/official/avatar。
fn shape_user(raw: &Value, full: bool) -> Value {
    let mut out = Map::new();
    out.insert("mid".into(), raw.get("mid").cloned().unwrap_or(json!(0)));
    out.insert("name".into(), json!(s_of(raw, "name")));
    out.insert("url".into(), json!(s_of(raw, "url")));
    out.insert("fans".into(), raw.get("fans").cloned().unwrap_or(json!(0)));
    if full {
        out.insert(
            "archives".into(),
            raw.get("archives").cloned().unwrap_or(json!(0)),
        );
        out.insert("level".into(), raw.get("level").cloned().unwrap_or(json!(0)));
        out.insert("sign".into(), json!(s_of(raw, "sign")));
        out.insert("official".into(), json!(s_of(raw, "official")));
        out.insert("avatar".into(), json!(s_of(raw, "avatar")));
    }
    Value::Object(out)
}

/// 逐条的详情缓存兼节流：同一 bvid 每进程只请求一次，请求间 250~600ms 抖动、串行。
#[derive(Default)]
struct DetailCache {
    map: HashMap<String, Option<Value>>,
    calls: usize,
}

impl DetailCache {
    fn get(&mut self, bvid: &str, with_subs: bool) -> Result<Option<Value>, Failure> {
        if let Some(hit) = self.map.get(bvid) {
            return Ok(hit.clone());
        }
        if self.calls > 0 {
            jitter_sleep();
        }
        self.calls += 1;
        match fetch_detail(
            bvid,
            &DetailOpts {
                with_subs,
                with_channels: false,
            },
        ) {
            Ok(v) => {
                self.map.insert(bvid.to_string(), Some(v.clone()));
                Ok(Some(v))
            }
            Err(f) if is_blocked_failure(&f) => Err(f),
            Err(_) => {
                self.map.insert(bvid.to_string(), None);
                Ok(None)
            }
        }
    }
}

// ── detail 基座 ──────────────────────────────────────────────────────────────
//
// MERGE-HOOK(任务 A)：`glue::detail::fetch_detail(bvid, &DetailOpts{..})` 合入后，
// 删掉下面的 `DetailOpts` / `fetch_detail` / `detail_fixture` / `subtitle_list`，
// 改为 `use crate::glue::detail::{DetailOpts, fetch_detail};`。
// 契约：返回结构与 `info` 完全一致（同一个 detail 结构，搜索侧只挑字段，不自己拼）。

/// 详情抓取开关。
pub struct DetailOpts {
    pub with_subs: bool,
    pub with_channels: bool,
}

/// 最简本版 detail：REST `view` + 可选字幕清单。
pub fn fetch_detail(bvid: &str, opts: &DetailOpts) -> Result<Value, Failure> {
    if let Some(dir) = crate::glue::grpc::fixture_dir() {
        return detail_fixture(&dir, bvid);
    }
    let d = view(bvid)?;
    let aid = i64_of(&d, "aid");
    let cid = i64_of(&d, "cid");
    let pubdate = i64_of(&d, "pubdate");
    let iso_s = parse::port::iso(pubdate).map_err(Failure::Raw)?;
    let dur = i64_of(&d, "duration");
    let owner = d.get("owner").cloned().unwrap_or(json!({}));
    let stat = d.get("stat").cloned().unwrap_or(json!({}));
    let num = |k: &str| {
        stat.get(k)
            .and_then(|v| v.as_i64())
            .map(|v| json!(v))
            .unwrap_or(json!(0))
    };
    let mut stats = Map::new();
    stats.insert("play".into(), num("view"));
    stats.insert("danmaku".into(), num("danmaku"));
    stats.insert("reply".into(), num("reply"));
    stats.insert("favorite".into(), num("favorite"));
    stats.insert("coin".into(), num("coin"));
    stats.insert("share".into(), num("share"));
    stats.insert("like".into(), num("like"));
    let pages: Vec<Value> = d
        .get("pages")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| {
            json!({
                "page": p.get("page").cloned().unwrap_or(json!(null)),
                "cid": p.get("cid").cloned().unwrap_or(json!(null)),
                "title": p.get("part").cloned().unwrap_or(json!(null)),
                "duration": p.get("duration").cloned().unwrap_or(json!(null)),
            })
        })
        .collect();

    let mut out = Map::new();
    out.insert("id".into(), json!(bvid));
    out.insert("aid".into(), json!(aid));
    out.insert("cid".into(), json!(cid));
    out.insert("title".into(), d.get("title").cloned().unwrap_or(json!(null)));
    out.insert(
        "url".into(),
        json!(format!("https://www.bilibili.com/video/{bvid}")),
    );
    out.insert("cover".into(), d.get("pic").cloned().unwrap_or(json!(null)));
    let mut author = Map::new();
    author.insert("uid".into(), owner.get("mid").cloned().unwrap_or(json!(null)));
    author.insert(
        "name".into(),
        owner.get("name").cloned().unwrap_or(json!(null)),
    );
    out.insert("author".into(), Value::Object(author));
    out.insert("published_at".into(), json!(iso_s));
    out.insert("published_date".into(), json!(&iso_s[..10]));
    out.insert("pubdate".into(), json!(pubdate));
    out.insert("duration_sec".into(), json!(dur));
    out.insert(
        "duration_text".into(),
        json!(parse::port::fmt_dur(dur as f64).map_err(Failure::Raw)?),
    );
    out.insert("pages".into(), Value::Array(pages));
    out.insert("stats".into(), Value::Object(stats));
    out.insert("desc".into(), d.get("desc").cloned().unwrap_or(json!("")));
    out.insert(
        "subtitle_list".into(),
        if opts.with_subs {
            subtitle_list(bvid, cid)?
        } else {
            json!([])
        },
    );
    if opts.with_channels {
        out.insert("channels".into(), json!([]));
    }
    Ok(Value::Object(out))
}

/// 字幕清单（`x/player/wbi/v2`）。取不到不算错：返回空数组，`blocked` 仍然上抛。
fn subtitle_list(bvid: &str, cid: i64) -> Result<Value, Failure> {
    let creds = load_creds();
    let cookie = creds
        .get("cookie")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let url = format!("https://api.bilibili.com/x/player/wbi/v2?bvid={bvid}&cid={cid}");
    let mut spec = FetchSpec::new().channel("web");
    if !cookie.is_empty() {
        spec = spec.cookie(&cookie);
    }
    let j = match fetch_json(&url, &spec) {
        Ok(j) => j,
        Err(f) if is_blocked_failure(&f) => return Err(f),
        Err(_) => return Ok(json!([])),
    };
    let subs = j
        .get("data")
        .and_then(|d| d.get("subtitle"))
        .and_then(|s| s.get("subtitles"))
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let list: Vec<Value> = subs
        .iter()
        .map(|s| {
            let raw = s
                .get("subtitle_url")
                .and_then(|u| u.as_str())
                .unwrap_or_default();
            json!({
                "lan": s.get("lan").cloned().unwrap_or(json!("")),
                "lan_doc": s.get("lan_doc").cloned().unwrap_or(json!("")),
                "url": if raw.starts_with("//") {
                    format!("https:{raw}")
                } else {
                    raw.to_string()
                },
            })
        })
        .collect();
    Ok(Value::Array(list))
}

/// 离线 detail 夹具：`detail_<bvid>.json` 优先，其次 `detail.json`（形状基线用）。
fn detail_fixture(dir: &std::path::Path, bvid: &str) -> Result<Value, Failure> {
    for name in [format!("detail_{bvid}.json"), "detail.json".to_string()] {
        let p = dir.join(&name);
        if let Ok(text) = std::fs::read_to_string(&p) {
            return serde_json::from_str(&text)
                .map_err(|e| Failure::Raw(format!("夹具 {} 解析失败：{e}", p.display())));
        }
    }
    Err(CliError::new(
        "interface",
        format!("离线夹具里没有 {bvid} 的 detail"),
    )
    .endpoint("fixtures/detail.json")
    .into())
}

// ── `--text`：人类输出（逐字保持旧版）───────────────────────────────────────

/// `--desc` 的简介/统计补数：走 `grpc_view`，串行 + 抖动；仅 `blocked` 上抛。
fn fill_desc(items: &mut [Value]) -> Result<(), Failure> {
    let mut calls = 0usize;
    for one in items.iter_mut() {
        let bvid = s_of(one, "bvid");
        if bvid.is_empty() {
            continue;
        }
        if calls > 0 {
            jitter_sleep();
        }
        calls += 1;
        match grpc_view(&bvid) {
            Ok(d) => {
                if let Some(obj) = one.as_object_mut() {
                    obj.insert("desc".into(), d.get("desc").cloned().unwrap_or(json!("")));
                    obj.insert("stats".into(), d.get("stats").cloned().unwrap_or(json!(null)));
                    let cur = obj
                        .get("duration_sec")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    if cur == 0
                        && let Some(dv) = d.get("duration_sec")
                    {
                        obj.insert("duration_sec".into(), dv.clone());
                    }
                }
            }
            Err(f) if is_blocked_failure(&f) => return Err(f),
            Err(_) => {
                if let Some(obj) = one.as_object_mut() {
                    obj.insert("desc".into(), json!(""));
                }
            }
        }
    }
    Ok(())
}

fn render_text(
    items: &[Value],
    keyword: &str,
    sort: &str,
    users: bool,
    desc: bool,
) -> Result<u32, Failure> {
    let head = if users { "UP 主" } else { "视频" };
    let suffix = if users || sort == "totalrank" {
        String::new()
    } else {
        format!("（排序：{}）", sort_label(sort))
    };
    println!("「{keyword}」{head} {} 条{suffix}", items.len());

    for (idx, one) in items.iter().enumerate() {
        let i = idx + 1;
        if users {
            let name = s_of(one, "name");
            let mid = one.get("mid").cloned().unwrap_or(json!(0));
            println!("\n{i:2}. {name}   <mid={mid}>");
            let fans = parse::port::_fmt_count(i64_of(one, "fans")).map_err(Failure::Raw)?;
            let archives = i64_of(one, "archives");
            let level = i64_of(one, "level");
            println!("    粉丝 {fans} · 投稿 {archives} · Lv{level}");
            let official = s_of(one, "official");
            if !official.is_empty() {
                println!("    认证：{official}");
            }
            let sign = s_of(one, "sign");
            if !sign.is_empty() {
                let sign60: String = sign.chars().take(60).collect();
                println!("    签名：{sign60}");
            }
        } else {
            let title = s_of(one, "title");
            let bvid = s_of(one, "bvid");
            println!("\n{i:2}. {title}   <{bvid}>");
            let dur_text = s_of(one, "duration_text");
            let dur_sec = i64_of(one, "duration_sec");
            let mut dur = if dur_sec != 0 {
                parse::port::fmt_dur(dur_sec as f64).map_err(Failure::Raw)?
            } else {
                dur_text.clone()
            };
            if dur_text.contains("集") {
                dur = dur_text;
            }
            let author = s_of(one, "author");
            let play = parse::port::_fmt_count(i64_of(one, "play")).map_err(Failure::Raw)?;
            let pubdate = i64_of(one, "pubdate");
            let date = if pubdate != 0 {
                parse::port::iso(pubdate).map_err(Failure::Raw)?[..10].to_string()
            } else {
                "-".to_string()
            };
            println!("    {author} · {play}播放 · {dur} · {date}");
            if desc {
                let d = s_of(one, "desc");
                if !d.is_empty() {
                    let d120: String = d.chars().take(120).collect::<String>().replace('\n', " / ");
                    println!("    简介：{d120}");
                    let st = one.get("stats").cloned().unwrap_or(json!({}));
                    let favorite =
                        parse::port::_fmt_count(i64_of(&st, "favorite")).map_err(Failure::Raw)?;
                    let like =
                        parse::port::_fmt_count(i64_of(&st, "like")).map_err(Failure::Raw)?;
                    let coin =
                        parse::port::_fmt_count(i64_of(&st, "coin")).map_err(Failure::Raw)?;
                    println!("    收藏 {favorite} · 点赞 {like} · 投币 {coin}");
                }
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_video() -> Value {
        json!({
            "kind": "video",
            "bvid": "BV1K7tgzfEr4",
            "aid": 114969496520225i64,
            "title": "海边山脉-野营车探险_ASMR",
            "author": "神秘的小白QAQ",
            "mid": 235733713,
            "play": 469488,
            "danmaku": 546,
            "duration_text": "25:19",
            "duration_sec": 1519,
            "pubdate": 1754295882,
            "url": "https://www.bilibili.com/video/BV1K7tgzfEr4",
            "cover": "http://i0.hdslb.com/bfs/archive/x.jpg",
        })
    }

    fn detail() -> Value {
        json!({
            "id": "BV1K7tgzfEr4",
            "aid": 114969496520225i64,
            "cid": 31478451712i64,
            "title": "海边山脉-野营车探险_ASMR",
            "url": "https://www.bilibili.com/video/BV1K7tgzfEr4",
            "cover": "http://i0.hdslb.com/bfs/archive/x.jpg",
            "author": {"uid": 235733713, "name": "神秘的小白QAQ"},
            "published_at": "2025-08-04T16:24:42+08:00",
            "published_date": "2025-08-04",
            "pubdate": 1754295882,
            "duration_sec": 1519,
            "duration_text": "25:19",
            "pages": [{"page": 1, "cid": 31478451712i64, "title": "正片", "duration": 1519}],
            "stats": {
                "play": 470616, "danmaku": 546, "reply": 614, "favorite": 16301,
                "coin": 851, "share": 2936, "like": 17903
            },
            "desc": "简介",
            "subtitle_list": [{"lan": "zh-CN", "lan_doc": "中文（中国）", "url": "https://x"}],
        })
    }

    fn keys(v: &Value) -> Vec<&str> {
        v.as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    #[test]
    fn default_video_item_keeps_only_seven_keys() {
        let item = shape_video(&raw_video(), None, false).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(
            keys(&item),
            vec![
                "bvid",
                "title",
                "url",
                "author",
                "play",
                "duration_sec",
                "published_at"
            ]
        );
        // 裁掉的字段一个都不留（尤其 subtitle 相关）
        for gone in [
            "kind",
            "aid",
            "danmaku",
            "cover",
            "pubdate",
            "duration_text",
            "stats",
            "subtitle",
            "subtitle_list",
            "published_date",
        ] {
            assert!(item.get(gone).is_none(), "{gone} 不该出现在默认 item 里");
        }
        assert_eq!(item["author"]["mid"], json!(235733713));
        assert_eq!(item["author"]["name"], json!("神秘的小白QAQ"));
        assert_eq!(item["published_at"], json!("2025-08-04T16:24:42+08:00"));
    }

    #[test]
    fn full_video_item_carries_detail_fields() {
        let d = detail();
        let item = shape_video(&raw_video(), Some(&d), true).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(
            keys(&item),
            vec![
                "bvid",
                "title",
                "url",
                "author",
                "play",
                "duration_sec",
                "published_at",
                "aid",
                "cover",
                "duration_text",
                "pubdate",
                "desc",
                "stats",
                "pages",
                "subtitle_list"
            ]
        );
        // 与 detail 结构逐字段一致（不自己拼）
        assert_eq!(item["stats"], d["stats"]);
        assert_eq!(item["pages"], d["pages"]);
        assert_eq!(item["subtitle_list"], d["subtitle_list"]);
        assert_eq!(item["aid"], d["aid"]);
        assert_eq!(item["duration_text"], json!("25:19"));
    }

    #[test]
    fn full_item_degrades_when_detail_missing() {
        let item = shape_video(&raw_video(), None, true).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(keys(&item).len(), 7, "取详情失败：只留默认 7 键，不整体失败");
    }

    #[test]
    fn user_item_trims_and_extends() {
        let raw = json!({
            "kind": "user", "mid": 1499086905i64, "name": "Smore精致露营生活",
            "fans": 111, "archives": 23, "level": 2, "sign": "签名",
            "official": "官方", "avatar": "https://i0.hdslb.com/x.jpg",
            "url": "https://space.bilibili.com/1499086905",
        });
        let lean = shape_user(&raw, false);
        assert_eq!(keys(&lean), vec!["mid", "name", "url", "fans"]);
        let full = shape_user(&raw, true);
        assert_eq!(
            keys(&full),
            vec!["mid", "name", "url", "fans", "archives", "level", "sign", "official", "avatar"]
        );
    }

    #[test]
    fn envelope_has_ok_and_error_shapes() {
        let ok: Value = serde_json::from_str(&ok_line(json!({"count": 0}))).expect("ok json");
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["schema"], json!("bilibili_cli.v2"));
        assert_eq!(ok["data"]["count"], json!(0));
        let err: Value =
            serde_json::from_str(&err_line("no_result", "没有结果：露营")).expect("err json");
        assert_eq!(err["ok"], json!(false));
        assert_eq!(err["error"]["code"], json!("no_result"));
    }

    /// 真实帧 → 端口 → 裁剪：形状对得上（默认 7 键，值与帧一致）。
    #[test]
    fn fixture_frame_shapes_into_trimmed_items() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/searchall_1.resp.bin");
        let frame = std::fs::read(&path).unwrap_or_else(|e| panic!("读 {path:?}: {e}"));
        let top = proto::port::_pread(json!({ "$bytes": frame })).unwrap_or_else(|e| panic!("pread: {e}"));
        let cards = proto::port::_prep(top, 4).unwrap_or_else(|e| panic!("prep: {e}"));
        assert!(!cards.is_empty(), "夹具里应有 Item");
        let item = proto::port::_pread(cards[0].clone()).unwrap_or_else(|e| panic!("item: {e}"));
        let raw = proto::port::_video_from_item(item).unwrap_or_else(|e| panic!("port: {e}"));
        let shaped = shape_video(&raw, None, false).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(
            keys(&shaped),
            vec![
                "bvid",
                "title",
                "url",
                "author",
                "play",
                "duration_sec",
                "published_at"
            ]
        );
        assert_eq!(shaped["bvid"], raw["bvid"]);
        assert_eq!(shaped["author"]["mid"], raw["mid"]);
        assert_eq!(shaped["author"]["name"], raw["author"]);
        assert_eq!(shaped["play"], raw["play"]);
        assert!(
            shaped["url"]
                .as_str()
                .unwrap_or("")
                .starts_with("https://www.bilibili.com/video/BV")
        );
    }

    #[test]
    fn detail_fixture_has_full_shape() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/search/detail_BV1K7tgzfEr4.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读 {path:?}: {e}"));
        let d: Value = serde_json::from_str(&text).expect("detail json");
        for k in [
            "id",
            "aid",
            "cid",
            "title",
            "url",
            "cover",
            "author",
            "published_at",
            "published_date",
            "pubdate",
            "duration_sec",
            "duration_text",
            "pages",
            "stats",
            "desc",
            "subtitle_list",
        ] {
            assert!(d.get(k).is_some(), "detail 夹具缺 {k}");
        }
        let item = shape_video(&raw_video(), Some(&d), true).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(keys(&item).len(), 15);
    }
}
