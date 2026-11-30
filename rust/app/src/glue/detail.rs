//! 共享详情：`fetch_detail` 是 `info` 与 `search --full` 的**唯一**数据来源，
//! 字段天然一致（顺序固定，见 `build_detail`）。
//!
//! 数据来源（风控纪律，勿改）：
//! - 基础字段：REST `x/web-interface/view`（无签名、无登录、单条 1 次）
//! - 字幕列表：`x/player/v2`（需 cookie，最敏感：**恒串行 + 300~800ms 抖动**）
//! - 权益 / 通道：app + tv 各 1 次 `playurl`（复用 `glue/play.rs`）
//!
//! 所有请求走进程内闸门 `gated`：串行（并发上限 1）+ 请求间抖动 + 失败重试
//! （每请求最多 2 次，403/412/429/HTML 拦截不重试）。同一 bvid 在单进程内
//! 只请求一次（内存去重，不落盘）。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parse::port as parse_port;
use play::port as play_port;
use serde_json::{Map, Value, json};
use sign::port as sign_port;

use crate::glue::creds::{load_creds, qn_label};
use crate::glue::err::{CliError, Failure};
use crate::glue::http::{FetchSpec, fetch_json, view};
use crate::glue::play::playurl;

/// 取详情的开关。`search --full` 用 `{with_subs:false, with_channels:false}`：
/// 字幕不在 search 里返回，channels 探测只给 `info`（少 2 次请求）。
#[derive(Clone, Copy, Debug, Default)]
pub struct DetailOpts {
    pub with_subs: bool,
    pub with_channels: bool,
}

// ------------------------------------------------------------------ 进程内去重

fn cache() -> &'static Mutex<HashMap<String, Value>> {
    static C: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn locked() -> MutexGuard<'static, HashMap<String, Value>> {
    // 中毒锁不放大成 panic：缓存只是加速手段，取回内层数据即可。
    cache().lock().unwrap_or_else(|e| e.into_inner())
}

/// 同一 key 在单进程内只真正执行一次 `f`（失败不缓存，允许上层重试）。
fn memo(key: &str, f: impl FnOnce() -> Result<Value, Failure>) -> Result<Value, Failure> {
    let hit = { locked().get(key).cloned() };
    if let Some(v) = hit {
        return Ok(v);
    }
    let v = f()?;
    locked().insert(key.to_string(), v.clone());
    Ok(v)
}

// ------------------------------------------------------------------ 串行闸门

struct Gate {
    last: Mutex<Option<Instant>>,
}

/// 所有 REST / playurl 请求共用的闸门（串行 + 抖动）。
static API_GATE: Gate = Gate {
    last: Mutex::new(None),
};
/// 字幕专用闸门：最敏感的一条，抖动区间更宽（300~800ms）。
static SUB_GATE: Gate = Gate {
    last: Mutex::new(None),
};

fn jitter_ms(min: u64, max: u64) -> u64 {
    if max <= min {
        return min;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
        .unwrap_or(0);
    min + nanos % (max - min + 1)
}

/// 持锁执行 → 串行（并发上限 1）；进入前按上一次请求的时间补足抖动。
fn gated<T>(g: &'static Gate, min_ms: u64, max_ms: u64, f: impl FnOnce() -> T) -> T {
    let mut guard = g.last.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = *guard {
        let want = jitter_ms(min_ms, max_ms);
        let elapsed = last.elapsed().as_millis() as u64;
        if elapsed < want {
            sleep(Duration::from_millis(want - elapsed));
        }
    }
    let out = f();
    *guard = Some(Instant::now());
    out
}

/// 可重试的错误：网络类 / 服务端 / 频率限制；403·412·429 与拦截页一律不重试。
fn retryable(e: &CliError) -> bool {
    if matches!(e.http, 403 | 412 | 429) {
        return false;
    }
    matches!(
        e.category,
        "network" | "timeout" | "tls" | "empty" | "server" | "rate_limit" | "unknown"
    )
}

/// 每请求最多 2 次重试，间隔递增（0.4s → 0.8s）。
fn with_retry<T>(mut f: impl FnMut() -> Result<T, Failure>) -> Result<T, Failure> {
    let mut attempt = 0u32;
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(Failure::Cli(e)) if attempt < 2 && retryable(&e) => {
                attempt += 1;
                sleep(Duration::from_millis(400 * attempt as u64));
            }
            Err(other) => return Err(other),
        }
    }
}

// ------------------------------------------------------------------ 对外入口

/// 取一条视频的完整详情。字段顺序固定：
/// bvid / aid / cid / title / url / author{mid,name} / published_at /
/// duration_sec / duration_text / desc / cover / stats{…} / pages[] /
/// subtitle_list[]（with_subs） / entitlement{…}（with_channels） / channels[]（with_channels）。
/// 离线夹具：`BCLI_FIXTURE_DIR` 下 `detail_<bvid>.json` 或 `detail.json`。
/// 只服务 trycmd 基线（replay 没有网络），生产路径不设这个环境变量。
fn detail_fixture(bvid: &str) -> Option<Result<Value, Failure>> {
    // 与 gRPC 侧同一套夹具解析（replay 的 fs.sandbox 下 CWD 不可靠，按可执行文件位置回溯）。
    let dir = crate::glue::grpc::fixture_dir()?;
    let dir = dir.as_path();
    for name in [format!("detail_{bvid}.json"), "detail.json".to_string()] {
        let p = dir.join(&name);
        if let Ok(text) = std::fs::read_to_string(&p) {
            return Some(
                serde_json::from_str(&text)
                    .map_err(|e| Failure::Raw(format!("夹具 {} 解析失败：{e}", p.display()))),
            );
        }
    }
    // 夹具目录存在但没这一条：**不许回落网络**，否则基线会跟着线上播放量漂。
    Some(Err(CliError::new(
        "interface",
        format!("离线夹具里没有 {bvid} 的 detail"),
    )
    .endpoint("fixtures/detail")
    .into()))
}

pub fn fetch_detail(bvid: &str, opts: &DetailOpts) -> Result<Value, Failure> {
    if let Some(got) = detail_fixture(bvid) {
        return got;
    }
    let key = format!("detail|{bvid}|{}|{}", opts.with_subs, opts.with_channels);
    memo(&key, || build_detail(bvid, opts))
}

/// 只取基础数据（REST view），带进程内去重与闸门。
fn view_cached(bvid: &str) -> Result<Value, Failure> {
    memo(&format!("view|{bvid}"), || {
        let got = gated(&API_GATE, 150, 400, || with_retry(|| view(bvid)));
        match got {
            // view 的 -400/-404 表示「这条视频不存在」（BV 号错 / 已删），
            // 不是接口改版：归到 not_found，agent 才知道该换 bvid 而不是等重试。
            Err(Failure::Cli(e)) if matches!(e.code, Some(-400) | Some(-404)) => {
                let mut err =
                    CliError::new("not_found", "视频不存在或 BV 号无效（BV 号错 / 已删除）")
                        .endpoint(e.endpoint)
                        .http(e.http)
                        .raw(e.raw)
                        .channel(e.channel);
                if let Some(c) = e.code {
                    err = err.code(c);
                }
                Err(err.into())
            }
            other => other,
        }
    })
}

fn i64_of(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(|x| x.as_i64()).unwrap_or(0)
}

fn build_detail(bvid: &str, opts: &DetailOpts) -> Result<Value, Failure> {
    let d = view_cached(bvid)?;
    let aid = i64_of(&d, "aid");
    let cid = i64_of(&d, "cid");
    let pubdate = i64_of(&d, "pubdate");
    let iso_s = parse_port::iso(pubdate).map_err(Failure::Raw)?;
    let dur = i64_of(&d, "duration");
    let owner = d.get("owner").cloned().unwrap_or(json!({}));

    let mut out = Map::new();
    out.insert("bvid".into(), json!(bvid));
    out.insert("aid".into(), json!(aid));
    out.insert("cid".into(), json!(cid));
    out.insert(
        "title".into(),
        d.get("title").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "url".into(),
        json!(format!("https://www.bilibili.com/video/{bvid}")),
    );
    let mut author = Map::new();
    author.insert(
        "mid".into(),
        owner.get("mid").cloned().unwrap_or(Value::Null),
    );
    author.insert(
        "name".into(),
        owner.get("name").cloned().unwrap_or(Value::Null),
    );
    out.insert("author".into(), Value::Object(author));
    out.insert("published_at".into(), json!(iso_s));
    out.insert("duration_sec".into(), json!(dur));
    out.insert(
        "duration_text".into(),
        json!(parse_port::fmt_dur(dur as f64).map_err(Failure::Raw)?),
    );
    out.insert("desc".into(), d.get("desc").cloned().unwrap_or(json!("")));
    out.insert("cover".into(), d.get("pic").cloned().unwrap_or(json!("")));

    // stats：REST view 的 stat 键名是 view，对外统一叫 play。
    let stat = d.get("stat").cloned().unwrap_or(json!({}));
    let mut stats = Map::new();
    for (to, from) in [
        ("play", "view"),
        ("danmaku", "danmaku"),
        ("reply", "reply"),
        ("favorite", "favorite"),
        ("coin", "coin"),
        ("share", "share"),
        ("like", "like"),
    ] {
        stats.insert(to.into(), stat.get(from).cloned().unwrap_or(json!(0)));
    }
    out.insert("stats".into(), Value::Object(stats));

    let pages: Vec<Value> = d
        .get("pages")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| {
            json!({
                "page": p.get("page").cloned().unwrap_or(Value::Null),
                "cid": p.get("cid").cloned().unwrap_or(Value::Null),
                "title": p.get("part").cloned().unwrap_or(Value::Null),
                "duration": p.get("duration").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    out.insert("pages".into(), Value::Array(pages));

    if opts.with_subs {
        out.insert(
            "subtitle_list".into(),
            Value::Array(subtitle_list(bvid, cid)),
        );
    }
    if opts.with_channels {
        let (ent, channels) = entitlement_and_channels(&d, bvid)?;
        out.insert("entitlement".into(), ent);
        out.insert("channels".into(), channels);
    }
    Ok(Value::Object(out))
}

// ------------------------------------------------------------------ 字幕列表

/// `x/player/v2` 的字幕清单。未登录 / 失败 → `[]`（不报错，stderr 提示一句）。
fn subtitle_list(bvid: &str, cid: i64) -> Vec<Value> {
    let key = format!("subs|{bvid}|{cid}");
    let hit = { locked().get(&key).cloned() };
    if let Some(v) = hit {
        return v.as_array().cloned().unwrap_or_default();
    }

    let creds = load_creds();
    let cookie = sign_port::cookie_header(creds).unwrap_or_default();
    if cookie.is_empty() {
        eprintln!("· 未登录：字幕列表为空（先执行 bcli login）");
        locked().insert(key, json!([]));
        return Vec::new();
    }

    let referer = format!("https://www.bilibili.com/video/{bvid}");
    let url = format!("https://api.bilibili.com/x/player/v2?bvid={bvid}&cid={cid}");
    let res = gated(&SUB_GATE, 300, 800, || {
        with_retry(|| {
            fetch_json(
                &url,
                &FetchSpec::new()
                    .referer(Some(referer.as_str()))
                    .cookie(&cookie),
            )
        })
    });
    let items = match res {
        Ok(j) => j
            .pointer("/data/subtitle/subtitles")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default(),
        Err(Failure::Cli(e)) => {
            eprintln!("· 字幕接口不可用（{}）：{}", e.category, e.summary);
            Vec::new()
        }
        Err(_) => {
            eprintln!("· 字幕接口异常，已跳过");
            Vec::new()
        }
    };

    let list: Vec<Value> = items
        .iter()
        .map(|s| {
            let raw = s.get("subtitle_url").and_then(|x| x.as_str()).unwrap_or("");
            let url = match raw.strip_prefix("//") {
                Some(rest) => format!("https://{rest}"),
                None => raw.to_string(),
            };
            json!({
                "lan": s.get("lan").cloned().unwrap_or(json!("")),
                "lan_doc": s.get("lan_doc").cloned().unwrap_or(json!("")),
                "url": url,
            })
        })
        .collect();
    locked().insert(key, Value::Array(list.clone()));
    list
}

// ------------------------------------------------------------------ 权益 / 通道

/// 复用原 `info` 的探测逻辑：app / tv 各一次 playurl → 通道快照 + 权益 + my_access。
fn entitlement_and_channels(d: &Value, bvid: &str) -> Result<(Value, Value), Failure> {
    let aid = i64_of(d, "aid");
    let cid = i64_of(d, "cid");
    let creds = load_creds();
    let mut probes: Vec<Value> = Vec::new();
    for ch in ["app", "tv"] {
        let pd = gated(&API_GATE, 150, 400, || {
            with_retry(|| playurl(ch, aid, cid, 127, &creds, bvid))
        });
        match pd {
            Ok(pd) => {
                let dash = pd.get("dash").cloned().unwrap_or(json!({}));
                let vids = dash
                    .get("video")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let best = vids
                    .iter()
                    .map(|v| v.get("id").and_then(|x| x.as_i64()).unwrap_or(0))
                    .max()
                    .unwrap_or(0);
                let available: Vec<Value> = pd
                    .get("accept_quality")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|q| json!(qn_label(q.as_i64().unwrap_or(0))))
                    .collect();
                let mut p = Map::new();
                p.insert("channel".into(), json!(ch));
                p.insert("ok".into(), json!(true));
                p.insert("max_quality".into(), json!(qn_label(best)));
                p.insert("quality_id".into(), json!(best));
                p.insert("tracks".into(), json!(vids.len()));
                p.insert(
                    "has_audio".into(),
                    json!(dash.get("audio").is_some_and(|a| !a.is_null())),
                );
                p.insert("available".into(), Value::Array(available));
                probes.push(Value::Object(p));
            }
            Err(Failure::Cli(e)) => {
                let mut p = Map::new();
                p.insert("channel".into(), json!(ch));
                p.insert("ok".into(), json!(false));
                p.insert("category".into(), json!(e.category));
                p.insert("reason".into(), json!(e.summary));
                probes.push(Value::Object(p));
            }
            Err(other) => return Err(other),
        }
    }

    let pay_flags = play_port::entitlement_of(d.clone()).map_err(Failure::Raw)?;
    let access =
        play_port::access_of(probes.clone(), Some(pay_flags.clone())).map_err(Failure::Raw)?;
    let mut ent = pay_flags.as_object().cloned().unwrap_or_default();
    ent.insert("my_access".into(), access);
    Ok((Value::Object(ent), Value::Array(probes)))
}
