//! gRPC 编排：`grpc_call` / `grpc_view` / `grpc_search`
//! （bilibili_cli.py:1217 / 1331 / 1352），走系统 curl，proto 单元负责编解码。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread::sleep;
use std::time::Duration;

use proto::{pb, port};
use serde_json::{Map, Value, json};

use super::err::{CliError, Failure};

pub const GRPC_HOST: &str = "https://grpc.biliapi.net";
pub const SVC_SEARCH: &str = "/bilibili.polymer.app.search.v1.Search/SearchAll";
pub const SVC_SEARCH_TYPE: &str = "/bilibili.polymer.app.search.v1.Search/SearchByType";
pub const SVC_VIEW: &str = "/bilibili.app.view.v1.View/View";
pub const UA_GRPC: &str = "grpc-java-okhttp/1.0";
pub const SEARCH_TYPE_USER: i64 = 2;

fn bytes_of(v: &Value) -> Result<Vec<u8>, String> {
    let arr = v
        .get("$bytes")
        .and_then(|b| b.as_array())
        .ok_or_else(|| format!("proto encode 返回了非 $bytes 标记：{v}"))?;
    arr.iter()
        .map(|x| {
            x.as_i64()
                .map(|n| n as u8)
                .ok_or_else(|| format!("$bytes 内非数值元素：{x}"))
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(
                // 字节级取值：str 按字节偏移切多字节字符会 panic，这里先 from_utf8
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                16,
            )
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn temp_paths(tag: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir();
    (
        dir.join(format!("{tag}.req")),
        dir.join(format!("{tag}.out")),
    )
}

/// 离线夹具目录（`BCLI_FIXTURE_DIR`，指向 `rust/fixtures/…`）。
/// 设了就完全不联网：回归基线与 `--full`/补数的确定性由此保证。
/// 相对路径先按当前目录、再按仓库根解析（app-cases 里写 `rust/fixtures/search`，
/// 跑起来 cwd 是沙箱，所以实际靠二进制位置反推的仓库根命上）。
pub fn fixture_dir() -> Option<PathBuf> {
    let raw = std::env::var_os("BCLI_FIXTURE_DIR")?;
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        return Some(p);
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        // bcli → <profile> → target → app → rust → <repo>
        roots.extend(exe.ancestors().nth(4).map(PathBuf::from));
        roots.extend(exe.ancestors().nth(5).map(PathBuf::from));
    }
    roots.push(PathBuf::from("."));
    for root in roots {
        let cand = root.join(&p);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    Some(p)
}

/// 夹具传输：每类请求按进程内序号读 `<dir>/<tag>_<n>.resp.bin`，缺号回落到 `<tag>_1`。
/// 返回 `None` = 不在夹具模式（走网络）；`Some(Err)` = 夹具模式但文件缺失（不回落网络）。
fn fixture_resp(path: &str) -> Option<Result<Vec<u8>, Failure>> {
    let dir = fixture_dir()?;
    let tag = match path {
        SVC_SEARCH => "searchall",
        SVC_SEARCH_TYPE => "searchbytype",
        SVC_VIEW => "view",
        _ => return Some(Err(FixtureMissing::err(path, "没有该服务的夹具"))),
    };
    static SEQ: OnceLock<Mutex<HashMap<&'static str, u64>>> = OnceLock::new();
    let n = {
        let m = SEQ.get_or_init(|| Mutex::new(HashMap::new()));
        let mut g = match m.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let e = g.entry(tag).or_insert(0);
        *e += 1;
        *e
    };
    let mut missing = format!("{tag}_{n}.resp.bin");
    for name in [format!("{tag}_{n}.resp.bin"), format!("{tag}_1.resp.bin")] {
        let p = dir.join(&name);
        if let Ok(bytes) = fs::read(&p) {
            return Some(Ok(bytes));
        }
        missing = name;
    }
    Some(Err(FixtureMissing::err(
        path,
        &format!("夹具缺失：{}", dir.join(missing).display()),
    )))
}

/// 夹具缺失时用一个明确语气的错误收尾，不静默回落到网络（基线必须可重复）。
struct FixtureMissing;

impl FixtureMissing {
    fn err(path: &str, msg: &str) -> Failure {
        CliError::new("missing", msg.to_string())
            .endpoint(path)
            .channel("app")
            .into()
    }
}

/// `grpc_call`（bilibili_cli.py:1217）：unary 请求，返回去帧后的 message 字节。
pub fn grpc_call(path: &str, payload: &[u8], timeout: u64) -> Result<Vec<u8>, Failure> {
    if let Some(r) = fixture_resp(path) {
        return r;
    }
    let frame = {
        let mut f = Vec::with_capacity(payload.len() + 5);
        f.push(0u8);
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend_from_slice(payload);
        f
    };
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tag = format!("bcli_grpc_{}_{n}", std::process::id());
    let (req_path, out_path) = temp_paths(&tag);
    fs::write(&req_path, &frame).map_err(|e| Failure::Raw(format!("{e}")))?;

    let out = Command::new("curl")
        .args([
            "-sS",
            "--http2",
            "--max-time",
            &timeout.to_string(),
            "-X",
            "POST",
            "--data-binary",
            &format!("@{}", req_path.display()),
            "-H",
            "Content-Type: application/grpc",
            "-H",
            "TE: trailers",
            "-H",
            &format!("User-Agent: {UA_GRPC}"),
            "-D",
            "-",
            "-o",
            &format!("{}", out_path.display()),
        ])
        .arg(GRPC_HOST.to_string() + path)
        .output()
        .map_err(|e| {
            let _ = fs::remove_file(&req_path);
            let _ = fs::remove_file(&out_path);
            Failure::Raw(format!("curl 启动失败：{e}"))
        })?;
    let _ = fs::remove_file(&req_path);
    let body = fs::read(&out_path).unwrap_or_default();
    let _ = fs::remove_file(&out_path);

    let rc = out.status.code().unwrap_or(-1);
    if rc != 0 {
        let (cat, msg) = match super::err::curl_exit(rc) {
            Some((c, m)) => (c, m.to_string()),
            None => ("network", format!("curl 退出码 {rc}")),
        };
        return Err(CliError::new(cat, format!("gRPC 请求失败：{msg}"))
            .endpoint(path)
            .channel("app")
            .into());
    }

    let head = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut status = String::new();
    let mut message = String::new();
    for line in head.lines() {
        let low = line.to_ascii_lowercase();
        if low.starts_with("grpc-status:") {
            status = line
                .split_once(':')
                .map(|(_, v)| v.trim())
                .unwrap_or("")
                .into();
        } else if low.starts_with("grpc-message:") {
            let raw = line.split_once(':').map(|(_, v)| v.trim()).unwrap_or("");
            message = percent_decode(raw);
        }
    }
    if !status.is_empty() && status != "0" {
        let code: i64 = status.parse().map_err(|_| {
            Failure::Raw(format!("ValueError: invalid literal for int(): {status:?}"))
        })?;
        let cat = match code {
            3 | 12 => "interface",
            8 => "rate_limit",
            13 | 14 => "server",
            _ => "unknown",
        };
        return Err(CliError::new(
            cat,
            format!(
                "gRPC {code}：{}",
                if message.is_empty() {
                    "无说明".into()
                } else {
                    message
                }
            ),
        )
        .endpoint(path)
        .code(code)
        .channel("app")
        .into());
    }

    if body.len() < 5 {
        return Err(CliError::new("empty", "gRPC 返回空响应")
            .endpoint(path)
            .channel("app")
            .into());
    }
    let flag = body[0];
    let ln = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
    let data = body[5..(5 + ln).min(body.len())].to_vec();
    if flag != 0 {
        return Err(CliError::new("unknown", "gRPC 返回了压缩帧")
            .endpoint(path)
            .channel("app")
            .into());
    }
    Ok(data)
}

/// `grpc_view`（bilibili_cli.py:1331）：详情卡（简介 + 完整统计）。
pub fn grpc_view(bvid: &str) -> Result<Value, Failure> {
    let req = bytes_of(&port::_ps(2, bvid.to_string()).map_err(Failure::Raw)?)?;
    let top = pb::pread(&rpc_retry(SVC_VIEW, &req)?).map_err(Failure::Raw)?;
    let arc = pb::pmsg(&top, 1).map_err(Failure::Raw)?;
    let stat = pb::pmsg(&arc, 23).map_err(Failure::Raw)?;
    let mut stats = Map::new();
    stats.insert("play".into(), pb::int_value(pb::pint(&stat, 2, 0)));
    stats.insert("danmaku".into(), pb::int_value(pb::pint(&stat, 3, 0)));
    stats.insert("reply".into(), pb::int_value(pb::pint(&stat, 4, 0)));
    stats.insert("favorite".into(), pb::int_value(pb::pint(&stat, 5, 0)));
    stats.insert("coin".into(), pb::int_value(pb::pint(&stat, 6, 0)));
    stats.insert("share".into(), pb::int_value(pb::pint(&stat, 7, 0)));
    stats.insert("like".into(), pb::int_value(pb::pint(&stat, 10, 0)));
    let mut out = Map::new();
    out.insert(
        "desc".into(),
        json!(pb::ptext(&arc, 10, "").map_err(Failure::Raw)?),
    );
    out.insert("duration_sec".into(), pb::int_value(pb::pint(&arc, 16, 0)));
    out.insert("pubdate".into(), pb::int_value(pb::pint(&arc, 8, 0)));
    out.insert("stats".into(), Value::Object(stats));
    Ok(Value::Object(out))
}

// ── 搜索：匿名 gRPC 分页 + 风控纪律 ────────────────────────────────────────
//
// 纪律（硬约束）：
// ① 只走匿名 gRPC `SearchAll`/`SearchByType`（已验证无风控），不回落到
//    web `x/web-interface/search/type`（412 / gaia）。
// ② 所有循环请求串行，并发上限 1，请求间 250~600ms 抖动。
// ③ 每请求最多 2 次重试，仅网络类；403/412/429/HTML 拦截页 → 立即停，归 `blocked`。

/// 一页搜索结果：`items` 是原始视频/UP 卡，`next` 是服务端分页游标。
pub struct SearchPage {
    pub items: Vec<Value>,
    pub next: String,
}

/// 一次搜索的输入（`cursor` 为空 = 从第一页开始）。
pub struct SearchOpts<'a> {
    pub keyword: &'a str,
    pub sort: &'a str,
    pub users: bool,
    pub cursor: Option<&'a str>,
}

/// 每页条数（服务端固定 20；与 `--limit` 无关）。
const PER_PAGE: i64 = 20;
/// 单次调用最多翻页数（20 × 5 = 100，正好覆盖 `-n` 上限）。
const MAX_PAGES: usize = 5;
/// 每请求最多重试次数（仅网络类）。
const MAX_RETRY: usize = 2;

/// 无依赖的 xorshift：抖动只需“像随机的间隔”，不需要密码学强度。
fn rand_below(n: u64) -> u64 {
    static SEED: OnceLock<Mutex<u64>> = OnceLock::new();
    let m = SEED.get_or_init(|| {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Mutex::new(t | 1)
    });
    let mut g = match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let mut x = *g;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *g = x;
    x % n.max(1)
}

/// 循环请求之间的抖动：250~600ms（串行；并发上限 1）。
pub fn jitter_sleep() {
    sleep(Duration::from_millis(250 + rand_below(351)));
}

fn is_network(cat: &str) -> bool {
    matches!(cat, "network" | "tls" | "timeout" | "empty")
}

/// 403/412/429 / HTML 拦截页 / gaia 校验 → 立即停（不重试）。
fn blocked_hint(cat: &str, summary: &str) -> bool {
    if matches!(cat, "blocked" | "rate_limit") {
        return true;
    }
    let low = summary.to_ascii_lowercase();
    ["403", "412", "429", "<html", "captcha", "gaia"]
        .iter()
        .any(|m| low.contains(m))
}

/// 该失败是否属于风控拦截（调用方据此决定“立即停”）。
pub fn is_blocked_failure(f: &Failure) -> bool {
    matches!(f, Failure::Cli(e) if e.category == "blocked")
}

/// 单次 unary 请求 + 风控纪律（重试 / 立即停）。
fn rpc_retry(path: &str, payload: &[u8]) -> Result<Vec<u8>, Failure> {
    let mut last: Option<Failure> = None;
    for attempt in 0..=MAX_RETRY {
        if attempt > 0 {
            jitter_sleep();
        }
        match grpc_call(path, payload, 20) {
            Ok(body) => {
                let head =
                    String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
                if head.contains("<html") || head.contains("captcha") {
                    return Err(CliError::new("blocked", "返回的是网页拦截页而不是 gRPC 帧")
                        .endpoint(path)
                        .channel("app")
                        .into());
                }
                return Ok(body);
            }
            Err(Failure::Cli(e)) => {
                if blocked_hint(e.category, &e.summary) {
                    return Err(CliError::new("blocked", e.summary)
                        .endpoint(path)
                        .channel("app")
                        .into());
                }
                let net = is_network(e.category);
                let err = Failure::Cli(e);
                if net && attempt < MAX_RETRY {
                    last = Some(err);
                    continue;
                }
                return Err(err);
            }
            Err(other) => return Err(other),
        }
    }
    Err(last.unwrap_or_else(|| Failure::Raw("gRPC 重试耗尽".into())))
}

/// 取一页（`cursor` 为空 = 第一页）。
pub fn search_page(o: &SearchOpts<'_>, cursor: &str) -> Result<SearchPage, Failure> {
    let mut pag = bytes_of(&port::_pi(1, PER_PAGE).map_err(Failure::Raw)?)?;
    if !cursor.is_empty() {
        pag.extend_from_slice(&bytes_of(
            &port::_ps(2, cursor.to_string()).map_err(Failure::Raw)?,
        )?);
    }
    let fields = if o.users {
        let mut req = bytes_of(&port::_pi(1, SEARCH_TYPE_USER).map_err(Failure::Raw)?)?;
        req.extend_from_slice(&bytes_of(
            &port::_ps(2, o.keyword.to_string()).map_err(Failure::Raw)?,
        )?);
        req.extend_from_slice(&bytes_of(
            &port::_pm(7, json!({ "$bytes": pag })).map_err(Failure::Raw)?,
        )?);
        pb::pread(&rpc_retry(SVC_SEARCH_TYPE, &req)?).map_err(Failure::Raw)?
    } else {
        let order = sort_app(o.sort);
        let mut req = bytes_of(&port::_ps(1, o.keyword.to_string()).map_err(Failure::Raw)?)?;
        req.extend_from_slice(&bytes_of(&port::_pi(2, order).map_err(Failure::Raw)?)?);
        req.extend_from_slice(&bytes_of(
            &port::_pm(10, json!({ "$bytes": pag })).map_err(Failure::Raw)?,
        )?);
        pb::pread(&rpc_retry(SVC_SEARCH, &req)?).map_err(Failure::Raw)?
    };
    let (cards, pag_field) = if o.users {
        (pb::prep(&fields, 6), 7)
    } else {
        (pb::prep(&fields, 4), 11)
    };

    let mut items: Vec<Value> = Vec::new();
    for raw in &cards {
        let item_bytes = bytes_of(raw).map_err(Failure::Raw)?;
        let item = pb::pread(&item_bytes).map_err(Failure::Raw)?;
        let item_val = pb::fields_to_value(&item);
        let one = if o.users {
            port::_user_from_item(item_val).map_err(Failure::Raw)?
        } else {
            port::_video_from_item(item_val).map_err(Failure::Raw)?
        };
        if one.is_null() {
            continue;
        }
        items.push(one);
    }
    let next = pb::ptext(&pb::pmsg(&fields, pag_field).map_err(Failure::Raw)?, 1, "")
        .map_err(Failure::Raw)?;
    Ok(SearchPage { items, next })
}

/// 串行翻页到 `want` 条；`o.cursor` 给定则从该游标续页（不做总条数累加）。
///
/// 游标粒度是**页**（服务端每页 20 条），不是条：`-n 3` 只出 3 条，但 `next`
/// 指向的是第 21 条起的那一页（`-n` 小于一页时中间那 17 条不会被 `--cursor` 接上）。
/// 这是服务端 pagination 只给“下一页游标”决定的；要逐条续读就按 20 的倍数取。
pub fn search_collect(o: &SearchOpts<'_>, want: usize) -> Result<SearchPage, Failure> {
    let mut out: Vec<Value> = Vec::new();
    let mut cursor = o.cursor.unwrap_or_default().to_string();
    let mut pages = 0;
    let mut next = cursor.clone();
    while out.len() < want && pages < MAX_PAGES {
        pages += 1;
        let page = search_page(o, &cursor)?;
        let got = page.items.len();
        out.extend(page.items);
        next = page.next;
        if next.is_empty() || got == 0 {
            break;
        }
        cursor = next.clone();
        if out.len() < want {
            sleep(Duration::from_millis(300));
        }
    }
    out.truncate(want);
    Ok(SearchPage { items: out, next })
}

/// `grpc_search`（bilibili_cli.py:1352）：兼容旧调用面（`doctor` / `--desc` 文本）。
pub fn grpc_search(
    keyword: &str,
    want: usize,
    sort: &str,
    users: bool,
    with_desc: bool,
) -> Result<Vec<Value>, Failure> {
    let opts = SearchOpts {
        keyword,
        sort,
        users,
        cursor: None,
    };
    let mut out = search_collect(&opts, want)?.items;
    if with_desc && !users {
        let mut calls = 0usize;
        for one in out.iter_mut() {
            let bvid = one
                .get("bvid")
                .and_then(|b| b.as_str())
                .unwrap_or("")
                .to_string();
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
                        obj.insert(
                            "stats".into(),
                            d.get("stats").cloned().unwrap_or(json!(null)),
                        );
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
                Err(f) => {
                    if is_blocked_failure(&f) {
                        return Err(f);
                    }
                    if let Some(obj) = one.as_object_mut() {
                        obj.insert("desc".into(), json!(""));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// `SORT_APP`（bilibili_cli.py:1117）。
fn sort_app(sort: &str) -> i64 {
    match sort {
        "totalrank" | "default" => 0,
        "play" | "click" => 1,
        "new" | "pubdate" => 2,
        "dm" | "danmaku" => 3,
        "stow" | "favorite" => 4,
        _ => 0,
    }
}
