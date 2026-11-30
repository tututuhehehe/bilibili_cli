//! Glue from the front door to `proto-rs`：`search` 命令。
//! 逐字对齐 `cmd_search`（bilibili_cli.py:1409）的输出与退出码。

use std::collections::HashMap;
use std::ffi::OsString;
use std::process::ExitCode;

use clap::ArgMatches;
use serde_json::{Map, Value, json};

use crate::glue::creds::load_creds;
use crate::glue::detail::{DetailOpts, fetch_detail};
use crate::glue::err::{Failure, err_line_parts, error_code, fail_exit, ok_line};
use crate::glue::grpc::{
    SearchOpts, grpc_search, is_blocked_failure, jitter_sleep, search_collect,
};

/// 失败收尾：默认（JSON）模式把错误也装进信封，`--text` 保持人类报错。
/// `error.code` 用错误分层名（`blocked` / `interface` / `network` …），退出码与
/// `glue::err::fail_exit` 同映射（rights→7 / auth→5 / missing→6 / 其余→3）。
fn json_error(f: Failure, text: bool) -> Result<u32, Failure> {
    if text {
        return Err(f);
    }
    match f {
        Failure::Cli(e) => {
            println!("{}", err_line_parts(error_code(e.category), &e.summary));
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
        let text = matches.get_flag("text");
        crate::ui::set_text(text);
        return match cmd_doctor(text) {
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
        // --full 与 --desc 同一个 id（cli.rs 里 --full 是 --desc 的别名），
        // get_flag("full") 会 panic：clap 只认 id="desc"。
        full: matches.get_flag("desc"),
        no_fill: matches.get_flag("no_fill"),
        // cli.rs 里 cursor 是 OsString（与 keyword 一致），按 String 读会 downcast panic。
        cursor: matches
            .get_one::<OsString>("cursor")
            .map(|s| s.to_string_lossy().into_owned()),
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

fn cmd_doctor(text: bool) -> Result<u32, Failure> {
    use crate::glue::download::which;
    use crate::glue::err::report;
    use crate::glue::http::{nav_name, user_videos};

    // 每个检查项同时产出「人话行」与「结构化对象」，两条输出通道内容不漂。
    let mut checks: Vec<Value> = Vec::new();
    let mut say = |line: String, name: &str, ok: bool, detail: String| {
        if text {
            println!("{line}");
        } else {
            eprintln!("{line}");
        }
        checks.push(json!({"name": name, "ok": ok, "detail": detail}));
    };

    let mut ok = true;
    let bins: Vec<(&str, bool)> = ["curl", "ffmpeg", "qrencode", "uv"]
        .iter()
        .map(|n| (*n, which(n).is_some()))
        .collect();
    for (name, found) in &bins {
        say(
            format!("  {} {name}", if *found { "✓" } else { "·" }),
            name,
            *found,
            if *found {
                "已安装".into()
            } else {
                "未安装".into()
            },
        );
    }
    let ff = which("ffmpeg").is_some();
    ok = ok && ff;
    if !ff {
        say(
            "  ✗ ffmpeg（合并音视频必需）".to_string(),
            "ffmpeg_required",
            false,
            "brew install ffmpeg".into(),
        );
    }

    let c = load_creds();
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
        say(
            format!("  ✓ 网页 cookie{who_disp} · 保存于 {saved_disp}"),
            "login_web",
            true,
            who,
        );
    } else {
        say(
            "  · 未登录网页（只能拿 480P）".to_string(),
            "login_web",
            false,
            "bcli login".into(),
        );
    }
    let tv = c
        .get("tv_access_token")
        .and_then(|x| x.as_str())
        .is_some_and(|t| !t.is_empty());
    say(
        if tv {
            "  ✓ TV access_token（TV 通道可用）".to_string()
        } else {
            "  · 未登录 TV（TV 通道会跳过）".to_string()
        },
        "login_tv",
        tv,
        if tv {
            "已登录".into()
        } else {
            "bcli login --tv".into()
        },
    );

    match user_videos("23947287", 3) {
        Ok(v) => {
            let total = v.get("total").and_then(|x| x.as_i64()).unwrap_or(0);
            say(
                format!("环境接口：✓ 投稿接口连通（样例 {total} 条）"),
                "api_space",
                true,
                format!("{total}"),
            );
        }
        Err(Failure::Cli(e)) => {
            say(
                "环境接口：✗".to_string(),
                "api_space",
                false,
                e.summary.clone(),
            );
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
                say(
                    format!("搜索接口：✓ gRPC 搜索连通（{dt:.1}s，样例「{t24}」）"),
                    "api_search",
                    true,
                    format!("{dt:.2}s"),
                );
            } else {
                say(
                    "搜索接口：✗ gRPC 返回空（接口可能改版）".to_string(),
                    "api_search",
                    false,
                    "空结果".into(),
                );
                ok = false;
            }
        }
        Err(Failure::Cli(e)) => {
            say(
                "搜索接口：✗".to_string(),
                "api_search",
                false,
                e.summary.clone(),
            );
            report(&e);
            ok = false;
        }
        Err(other) => return Err(other),
    }

    let data = json!({
        "ok": ok,
        "checks": checks,
        "binaries": bins.iter().map(|(n, f)| json!({"name": n, "found": f})).collect::<Vec<_>>(),
    });
    println!("{}", ok_line(data));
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
            err_line_parts("no_result", format!("没有结果：{}", a.keyword))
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
    if full && let Some(d) = detail {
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
        // 字幕不进 search（产品决策：要字幕走 `bcli sub`），--full 也不给。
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
        out.insert(
            "level".into(),
            raw.get("level").cloned().unwrap_or(json!(0)),
        );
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
        // 字段与 `info` 同源（同一个 detail 结构）：--full / 补数不许自己拼。
        match fetch_detail(&bvid, &DetailOpts::default()) {
            Ok(d) => {
                if let Some(obj) = one.as_object_mut() {
                    for (k, v) in [
                        ("aid", d.get("aid")),
                        ("cover", d.get("cover")),
                        ("desc", d.get("desc")),
                        ("stats", d.get("stats")),
                        ("duration_text", d.get("duration_text")),
                        ("pubdate", d.get("pubdate")),
                        ("pages", d.get("pages")),
                    ] {
                        if let Some(v) = v {
                            obj.insert(k.into(), v.clone());
                        }
                    }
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
        let item =
            shape_video(&raw_video(), None, false).unwrap_or_else(|_| panic!("shape_video 失败"));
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
        let item = shape_video(&raw_video(), Some(&d), true)
            .unwrap_or_else(|_| panic!("shape_video 失败"));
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
            ]
        );
        // 与 detail 结构逐字段一致（不自己拼）
        assert_eq!(item["stats"], d["stats"]);
        assert_eq!(item["pages"], d["pages"]);
        assert!(
            item.get("subtitle_list").is_none(),
            "search 不出字幕字段：要字幕走 bcli sub"
        );
        assert_eq!(item["aid"], d["aid"]);
        assert_eq!(item["duration_text"], json!("25:19"));
    }

    #[test]
    fn full_item_degrades_when_detail_missing() {
        let item =
            shape_video(&raw_video(), None, true).unwrap_or_else(|_| panic!("shape_video 失败"));
        assert_eq!(
            keys(&item).len(),
            7,
            "取详情失败：只留默认 7 键，不整体失败"
        );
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
            vec![
                "mid", "name", "url", "fans", "archives", "level", "sign", "official", "avatar"
            ]
        );
    }

    #[test]
    fn envelope_has_ok_and_error_shapes() {
        let ok: Value = serde_json::from_str(&ok_line(json!({"count": 0}))).expect("ok json");
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["schema"], json!("bilibili_cli.v2"));
        assert_eq!(ok["data"]["count"], json!(0));
        let err: Value =
            serde_json::from_str(&err_line_parts("no_result", "没有结果：露营")).expect("err json");
        assert_eq!(err["ok"], json!(false));
        assert_eq!(err["error"]["code"], json!("no_result"));
    }

    /// 真实帧 → 端口 → 裁剪：形状对得上（默认 7 键，值与帧一致）。
    #[test]
    fn fixture_frame_shapes_into_trimmed_items() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fixtures/searchall_1.resp.bin");
        let frame = std::fs::read(&path).unwrap_or_else(|e| panic!("读 {path:?}: {e}"));
        let top = proto::port::_pread(json!({ "$bytes": frame }))
            .unwrap_or_else(|e| panic!("pread: {e}"));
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
        ] {
            assert!(d.get(k).is_some(), "detail 夹具缺 {k}");
        }
        let item = shape_video(&raw_video(), Some(&d), true)
            .unwrap_or_else(|_| panic!("shape_video 失败"));
        // 默认 7 键 + aid/cover/desc/stats/pages/duration_text/pubdate（subtitles 不进 search）
        assert_eq!(keys(&item).len(), 14);
    }
}
