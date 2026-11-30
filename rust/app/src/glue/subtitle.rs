//! 字幕胶水：`subtitle_table`（`x/player/v2` 取字幕表）+ `export`（srt/txt/json 落盘）。
//!
//! 风控纪律（硬约束，实测钉死）：
//! - `x/player/v2` 是全站最敏感接口：**恒串行**，请求间 300~800ms 抖动，并发上限 1；
//! - 403 / 412 / 429 / HTML 拦截页 → 立即 `blocked` 失败，**不重试**（调用方据此停整个命令）；
//! - 仅网络类错误最多 2 次重试，间隔递增（800ms → 1600ms）；
//! - 字幕 JSON 下载用浏览器 UA + Referer `https://www.bilibili.com/video/<bvid>`。

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::curl::{CurlSpec, UA_WEB, curl};
use super::err::{CliError, Failure};
use super::http::{FetchSpec, fetch_json};

/// 一次成功导出的产物。
pub struct SubFile {
    pub bvid: String,
    pub cid: i64,
    pub page: i64,
    pub lang: String,
    pub format: String,
    pub path: String,
    pub bytes: i64,
}

/// 字幕接口最小间隔（毫秒）与抖动上限：`300 + [0, 500)` → 300~800ms。
const GAP_MS: u64 = 300;
const JITTER_MS: u64 = 500;
/// 网络类错误的最大重试次数（不含首次）；风控类永不重试。
const MAX_RETRIES: u32 = 2;

pub fn video_url(bvid: &str) -> String {
    format!("https://www.bilibili.com/video/{bvid}")
}

/// 每次调用新建的默认输出目录：`temp_dir/bcli-sub-<unix秒>-<pid>/`。
pub fn session_dir() -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("bcli-sub-{secs}-{}", std::process::id()))
}

/// 串行闸门：跨调用共享最近一次请求时刻，睡足 300~800ms 再放行。
/// 互斥锁跨越 sleep ⇒ 并发上限恒为 1（`sub` 多条目 / `--all` 分P 全串行）。
fn polite_gate() {
    static GATE: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = GATE.lock().unwrap_or_else(|p| p.into_inner());
    let gap = Duration::from_millis(GAP_MS + jitter_ms());
    if let Some(prev) = *last {
        let elapsed = prev.elapsed();
        if elapsed < gap {
            sleep(gap - elapsed);
        }
    }
    *last = Some(Instant::now());
}

fn jitter_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()) % JITTER_MS)
        .unwrap_or(0)
}

/// 空 `subtitle_url` 的串行重取次数上限（见 `needs_retry`）：与网络类重试同预算。
const EMPTY_URL_RETRY: usize = 2;

/// 仅网络类错误（连接 / TLS / 超时 / 空响应 / 5xx）可重试；风控与参数类一律不重试。
fn retryable(f: &Failure) -> bool {
    matches!(
        f,
        Failure::Cli(e)
            if matches!(e.category, "network" | "tls" | "timeout" | "empty" | "server")
    )
}

fn retrying<T>(mut f: impl FnMut() -> Result<T, Failure>) -> Result<T, Failure> {
    let mut attempt: u32 = 0;
    loop {
        let e = match f() {
            Ok(v) => return Ok(v),
            Err(e) => e,
        };
        if attempt >= MAX_RETRIES || !retryable(&e) {
            return Err(e);
        }
        attempt += 1;
        sleep(Duration::from_millis(800 * u64::from(attempt)));
    }
}

fn blocked(summary: impl Into<String>) -> Failure {
    CliError::new("blocked", summary).into()
}

/// 「该视频没有可用字幕」——命令层据此给 `code:"no_subtitle"` + 退出码 4。
pub fn no_subtitle() -> Failure {
    CliError::new("no_subtitle", "该视频没有可用字幕").into()
}

/// 取字幕表：`data.subtitle.subtitles[]`（空数组 = 该视频无字幕）。
///
/// 同一 `(bvid, cid)` 在一次命令内只应请求一次——缓存责任在调用方
/// （`units/sub.rs` 按 `bvid@cid` 复用同一份表）。
///
/// 实测：同一视频约 1/4 次请求会返回「有条目但 `subtitle_url` 为空」（B 站签名瞬时抖动）。
/// 这属于瞬时空响应而非风控，串行再取（≤2 次，仍走 300~800ms 闸门，并发恒 1）；
/// 真的没有字幕时 B 站返回空数组、字幕被锁时 `is_lock=true` 且长期无 url —— 这两种都不重取。
pub fn subtitle_table(bvid: &str, cid: i64, creds: &Value) -> Result<Vec<Value>, Failure> {
    let cookie = sign::port::cookie_header(creds.clone()).map_err(Failure::Raw)?;
    let referer = video_url(bvid);
    let url = format!("https://api.bilibili.com/x/player/v2?bvid={bvid}&cid={cid}");
    let spec = FetchSpec::new()
        .ua(UA_WEB)
        .referer(Some(&referer))
        .cookie(&cookie);
    let mut extra = 0usize;
    loop {
        let j = retrying(|| {
            polite_gate();
            fetch_json(&url, &spec)
        })?;
        let subs = subtitles_of(&j);
        if !needs_retry(&subs) || extra >= EMPTY_URL_RETRY {
            return Ok(subs);
        }
        extra += 1;
    }
}

/// 表非空、一条可用 url 都没有、且不是「字幕被锁」→ 视为瞬时空响应，值得串行重取。
fn needs_retry(entries: &[Value]) -> bool {
    if entries.is_empty() || entries.iter().any(has_subtitle_url) {
        return false;
    }
    !entries
        .iter()
        .all(|e| e.get("is_lock").and_then(|x| x.as_bool()).unwrap_or(false))
}

fn subtitles_of(j: &Value) -> Vec<Value> {
    j.pointer("/data/subtitle/subtitles")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
}

/// 字幕条目的语言码；缺失用 `subN`（N = 该条目在表里的下标）。
pub fn lang_of(entry: &Value, idx: usize) -> String {
    let lang = entry
        .get("lan")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if lang.is_empty() {
        format!("sub{idx}")
    } else {
        lang
    }
}

/// `subtitle_url` 补全协议；空 ⇒ None（该条目无字幕）。
pub fn subtitle_url(entry: &Value) -> Option<String> {
    let url = entry
        .get("subtitle_url")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if url.is_empty() {
        return None;
    }
    if url.starts_with("//") {
        return Some(format!("https:{url}"));
    }
    Some(url)
}

pub fn entry_lan(entry: &Value) -> &str {
    entry.get("lan").and_then(|x| x.as_str()).unwrap_or("")
}

pub fn has_subtitle_url(entry: &Value) -> bool {
    subtitle_url(entry).is_some()
}

/// 给缺 `lan` 的条目补上 `subN`：导出文件名与 `items[].lang` 都靠它稳定命名。
pub fn with_lang(entry: &Value, lang: &str) -> Value {
    let mut e = entry.clone();
    if entry_lan(entry).trim().is_empty()
        && let Some(o) = e.as_object_mut()
    {
        o.insert("lan".into(), serde_json::json!(lang));
    }
    e
}

/// 导出单条字幕（`lang` 取自条目；缺 `lan` 时退 `sub0`，调用方可用 `with_lang` 指定）。
pub fn export(
    bvid: &str,
    cid: i64,
    page: i64,
    entry: &Value,
    format: &str,
    dir: &Path,
) -> Result<SubFile, Failure> {
    let lang = lang_of(entry, 0);
    let Some(url) = subtitle_url(entry) else {
        return Err(no_subtitle());
    };
    let raw = retrying(|| fetch_subtitle_body(&url, &video_url(bvid)))?;
    let data: Value = serde_json::from_str(&raw).map_err(|_| {
        CliError::new("interface", "字幕 JSON 解析失败：结构可能已改版")
            .raw(raw.chars().take(160).collect::<String>())
    })?;
    let (ext, body) = match format {
        "json" => ("json", raw),
        "txt" => ("txt", render_txt(&data)?),
        "srt" => ("srt", render_srt(&data)?),
        other => {
            return Err(Failure::Die(format!(
                "--format 只能是 srt / txt / json（收到 {other}）"
            )));
        }
    };
    let name = file_name(bvid, page, &lang, ext);
    std::fs::create_dir_all(dir).map_err(|e| Failure::Raw(format!("{e}")))?;
    let path = dir.join(&name);
    std::fs::write(&path, body.as_bytes()).map_err(|e| Failure::Raw(format!("{e}")))?;
    Ok(SubFile {
        bvid: bvid.to_string(),
        cid,
        page,
        lang,
        format: ext.to_string(),
        path: path.to_string_lossy().into_owned(),
        bytes: body.len() as i64,
    })
}

/// 文件名：`<bvid>.p<page>.<lang>.<ext>`（语言码过滤掉路径分隔符等危险字符）。
pub fn file_name(bvid: &str, page: i64, lang: &str, ext: &str) -> String {
    let safe: String = lang
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() {
        "sub0".to_string()
    } else {
        safe
    };
    format!("{bvid}.p{page}.{safe}.{ext}")
}

fn fetch_subtitle_body(url: &str, referer: &str) -> Result<String, Failure> {
    let (body, http) = curl(url, &CurlSpec::new().referer(Some(referer)))?;
    if http == 403 || http == 412 || http == 429 || body.trim_start().starts_with('<') {
        return Err(blocked(format!(
            "字幕 JSON 返回 HTTP {http}，拿到的是拦截页"
        )));
    }
    if http >= 400 {
        return Err(
            CliError::new("network", format!("字幕 JSON 下载返回 HTTP {http}"))
                .http(http)
                .into(),
        );
    }
    Ok(body)
}

/// `srt`：时间轴 `HH:MM:SS,mmm --> HH:MM:SS,mmm` + 序号（沿用原 `_save_subs` 排版）。
pub fn render_srt(data: &Value) -> Result<String, Failure> {
    let segs = data
        .get("body")
        .and_then(|x| x.as_array())
        .ok_or_else(structured_err)?;
    let mut lines: Vec<String> = Vec::new();
    for (idx, seg) in segs.iter().enumerate() {
        let start = seg.get("from").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let end = seg.get("to").and_then(|x| x.as_f64()).unwrap_or(0.0);
        let content = seg.get("content").and_then(|x| x.as_str()).unwrap_or("");
        lines.push((idx + 1).to_string());
        lines.push(format!("{} --> {}", srt_ts(start), srt_ts(end)));
        lines.push(content.to_string());
        lines.push(String::new());
    }
    Ok(lines.join("\n"))
}

/// `txt`：只输出 `content`，每段一行，无序号无时间轴。
pub fn render_txt(data: &Value) -> Result<String, Failure> {
    let segs = data
        .get("body")
        .and_then(|x| x.as_array())
        .ok_or_else(structured_err)?;
    let mut out = String::new();
    for seg in segs {
        let content = seg.get("content").and_then(|x| x.as_str()).unwrap_or("");
        out.push_str(content);
        out.push('\n');
    }
    Ok(out)
}

fn structured_err() -> Failure {
    CliError::new("interface", "字幕 JSON 缺少 body：结构可能已改版").into()
}

pub fn srt_ts(x: f64) -> String {
    // int(x // 3600), int(x % 3600 // 60), x % 60（Python floor 语义）
    let h = x.div_euclid(3600.0) as i64;
    let m = x.rem_euclid(3600.0).div_euclid(60.0) as i64;
    let sec = x.rem_euclid(3600.0).rem_euclid(60.0);
    format!("{h:02}:{m:02}:{sec:06.3}").replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn srt_matches_legacy_layout() {
        let data = json!({"body": [
            {"from": 1.5, "to": 2.75, "content": "第一行"},
            {"from": 3661.0, "to": 3662.5, "content": "第二行"},
        ]});
        let srt = render_srt(&data).ok().unwrap();
        assert_eq!(
            srt,
            "1\n00:00:01,500 --> 00:00:02,750\n第一行\n\n\
             2\n01:01:01,000 --> 01:01:02,500\n第二行\n"
        );
    }

    #[test]
    fn txt_is_content_only_one_line_each() {
        let data = json!({"body": [
            {"from": 0.0, "to": 1.0, "content": "甲"},
            {"from": 1.0, "to": 2.0, "content": "乙"},
        ]});
        assert_eq!(render_txt(&data).ok().unwrap(), "甲\n乙\n");
    }

    #[test]
    fn missing_body_is_interface_error() {
        let e = render_srt(&json!({"whatever": 1})).err().unwrap();
        assert!(matches!(e, Failure::Cli(ref c) if c.category == "interface"));
    }

    #[test]
    fn url_without_scheme_gets_https() {
        assert_eq!(
            subtitle_url(&json!({"subtitle_url": "//aisubtitle.hdslb.com/x.json"})).unwrap(),
            "https://aisubtitle.hdslb.com/x.json"
        );
        assert!(subtitle_url(&json!({"subtitle_url": ""})).is_none());
        assert!(!has_subtitle_url(&json!({})));
    }

    #[test]
    fn dangling_entries_retry_but_locked_or_empty_do_not() {
        // 有条目、无 url、未锁 → 瞬时抖动，重取
        assert!(needs_retry(&[json!({"lan": "ai-zh", "subtitle_url": ""})]));
        // 有可用 url → 不需要
        assert!(!needs_retry(&[
            json!({"lan": "zh-CN", "subtitle_url": "//x/y.json"})
        ]));
        // 真无字幕（空表）→ 不需要
        assert!(!needs_retry(&[]));
        // 字幕被锁（长期无 url）→ 不需要，省一次请求
        assert!(!needs_retry(&[
            json!({"lan": "zh-CN", "subtitle_url": "", "is_lock": true})
        ]));
    }

    #[test]
    fn lang_falls_back_to_sub_n() {
        assert_eq!(lang_of(&json!({"lan": "zh-CN"}), 3), "zh-CN");
        assert_eq!(lang_of(&json!({"lan": ""}), 3), "sub3");
        assert_eq!(lang_of(&json!({}), 0), "sub0");
    }

    #[test]
    fn file_name_is_bvid_p_page_lang_ext() {
        assert_eq!(file_name("BV1xx", 2, "zh-CN", "srt"), "BV1xx.p2.zh-CN.srt");
        // 语言码里的路径分隔符被替换，文件名不会跑出目录
        assert_eq!(file_name("BV1xx", 1, "../x", "txt"), "BV1xx.p1..._x.txt");
    }

    #[test]
    fn session_dir_is_fresh_per_call_shape() {
        let d = session_dir();
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("bcli-sub-"), "{name}");
        assert!(name.ends_with(&std::process::id().to_string()), "{name}");
    }

    #[test]
    fn export_without_url_is_no_subtitle() {
        let dir = std::env::temp_dir().join("bcli-sub-unit-empty");
        let e = export("BV1xx", 1, 1, &json!({"lan": "zh-CN"}), "srt", &dir)
            .err()
            .unwrap();
        assert!(matches!(e, Failure::Cli(ref c) if c.category == "no_subtitle"));
    }
}
