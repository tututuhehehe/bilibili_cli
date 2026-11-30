//! `sub` 命令：字幕导出（1..N 条视频，逐条串行）。
//!
//! 语义（契约）：
//! - 位置参数 1..N 条视频；`--page N` 取该分P，`--all` 遍历 `pages[]`，默认第 1 个分P；
//! - 输出恒为数组：`{"ok":true,"schema":"bilibili_cli.v2","data":{"count","failed","items":[..]}}`；
//! - 单条无字幕 → `ok:false` + `code:"no_subtitle"` + 退出码 4；
//! - 多条部分失败 → `ok:true` + 失败项进 `items[].error` + `data.failed` + 退出码 0；
//! - 全部失败 → `ok:false` + 退出码 4；
//! - 无 cookie → `code:"auth_required"` + 退出码 5；
//! - 风控（403/412/429/HTML）→ 立即停整个命令 + `code:"blocked"` + 退出码 3。
//!
//! 同一 `bvid@cid` 在一次命令内只拉一次 `player/v2`（多语言 / 多格式复用同一份字幕表）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::ArgMatches;
use parse::port as parse_port;
use serde_json::{Map, Value, json};

use crate::glue::creds::load_creds;
use crate::glue::err::{CliError, Failure, fail_exit, hint as category_hint};
use crate::glue::http::{FetchSpec, fetch_json, view};
use crate::glue::subtitle::{
    SubFile, export, has_subtitle_url, lang_of, no_subtitle, session_dir, subtitle_table,
    with_lang,
};

pub fn run(matches: &ArgMatches) -> ExitCode {
    match cmd_sub(matches) {
        Ok(code) => ExitCode::from(code),
        Err(f) => fail_exit(f),
    }
}

// ------------------------------------------------------------------ 契约信封
//
// MERGE-HOOK: 下面三个函数是基座（agent A，`feat/contract`）的最小本版：
// `glue::err::ok_line` / `glue::err::err_line`。合并时整体替换为基座实现。

const SCHEMA_V2: &str = "bilibili_cli.v2";

fn ok_line(data: Value) -> Value {
    let mut o = Map::new();
    o.insert("ok".into(), json!(true));
    o.insert("schema".into(), json!(SCHEMA_V2));
    o.insert("data".into(), data);
    Value::Object(o)
}

fn err_line(f: &Failure) -> Value {
    let mut o = Map::new();
    o.insert("ok".into(), json!(false));
    o.insert("schema".into(), json!(SCHEMA_V2));
    o.insert("error".into(), error_obj(f));
    Value::Object(o)
}

/// `Failure` → `{"code","message"[,"hint"]}`（`items[].error` 与顶层 `error` 同一形状）。
fn error_obj(f: &Failure) -> Value {
    let (code, message) = match f {
        Failure::Cli(e) => (code_of(e.category), e.summary.clone()),
        Failure::Raw(s) => ("unknown".to_string(), s.clone()),
        Failure::Die(s) => ("invalid_target".to_string(), s.clone()),
    };
    let mut o = Map::new();
    o.insert("code".into(), json!(code));
    o.insert("message".into(), json!(message));
    if let Some(h) = hint_for(&code) {
        o.insert("hint".into(), json!(h));
    }
    Value::Object(o)
}

/// 分类 → 契约错误码（`auth` 在字幕语境里的机器可读名是 `auth_required`）。
fn code_of(category: &str) -> String {
    match category {
        "auth" => "auth_required".to_string(),
        other => other.to_string(),
    }
}

fn hint_for(code: &str) -> Option<&'static str> {
    match code {
        "auth_required" => Some("先执行 bcli login"),
        "blocked" => Some("等几分钟再试，或减少一次提交的视频数"),
        "no_subtitle" | "no_page" | "invalid_target" => None,
        other => Some(category_hint(other)).filter(|h| !h.is_empty()),
    }
}

fn print_line(v: &Value) {
    println!("{}", serde_json::to_string(v).unwrap_or_default());
}

// ------------------------------------------------------------------ 参数

fn many(m: &ArgMatches, id: &str) -> Vec<String> {
    match m.try_get_raw(id) {
        Ok(Some(vals)) => vals.map(|s| s.to_string_lossy().into_owned()).collect(),
        _ => Vec::new(),
    }
}

fn one(m: &ArgMatches, id: &str) -> Option<String> {
    m.try_get_raw(id)
        .ok()
        .flatten()
        .and_then(|mut vals| vals.next().map(|s| s.to_string_lossy().into_owned()))
}

fn flag(m: &ArgMatches, id: &str) -> bool {
    m.try_get_one::<bool>(id)
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false)
}

/// 位置参数可能在基座里叫 `cmd` / `target` / `args`（clap 定义由 agent A 决定）。
fn targets_of(m: &ArgMatches) -> Vec<String> {
    for id in ["cmd", "target", "targets", "args"] {
        let v = many(m, id);
        if !v.is_empty() {
            return v;
        }
    }
    Vec::new()
}

fn prepare_dir(out: Option<String>) -> Result<PathBuf, Failure> {
    let dir = out.map(PathBuf::from).unwrap_or_else(session_dir);
    std::fs::create_dir_all(&dir).map_err(|e| Failure::Raw(format!("创建输出目录失败：{e}")))?;
    Ok(dir)
}

// ------------------------------------------------------------------ 分P

#[derive(Clone, Copy, Debug, PartialEq)]
struct PageSel {
    page: i64,
    cid: i64,
}

fn resolve(t: &Value) -> Result<(String, Vec<PageSel>, i64), Failure> {
    let bvid = t
        .get("bvid")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let d = if bvid.is_empty() {
        let aid = t.get("aid").and_then(|x| x.as_i64()).unwrap_or(0);
        if aid <= 0 {
            return Err(Failure::Die("sub 需要视频链接或 BV 号".into()));
        }
        let j = fetch_json(
            &format!("https://api.bilibili.com/x/web-interface/view?aid={aid}"),
            &FetchSpec::new(),
        )?;
        j.get("data").cloned().unwrap_or_else(|| json!({}))
    } else {
        view(&bvid)?
    };
    let bvid = if bvid.is_empty() {
        d.get("bvid").and_then(|x| x.as_str()).unwrap_or("").to_string()
    } else {
        bvid
    };
    if bvid.is_empty() {
        return Err(Failure::Die("无法从 aid 解析出 BV 号".into()));
    }
    let main_cid = d.get("cid").and_then(|x| x.as_i64()).unwrap_or(0);
    let pages: Vec<PageSel> = d
        .get("pages")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| PageSel {
            page: p.get("page").and_then(|x| x.as_i64()).unwrap_or(1),
            cid: p.get("cid").and_then(|x| x.as_i64()).unwrap_or(0),
        })
        .filter(|p| p.cid > 0)
        .collect();
    Ok((bvid, pages, main_cid))
}

/// 要导出的分P；`Err(n)` = 该视频没有第 n 个分P。
fn wanted_pages(
    page: Option<i64>,
    all: bool,
    pages: &[PageSel],
    main_cid: i64,
) -> Result<Vec<PageSel>, i64> {
    let fallback = [PageSel {
        page: 1,
        cid: main_cid,
    }];
    if all {
        return Ok(if pages.is_empty() {
            fallback.to_vec()
        } else {
            pages.to_vec()
        });
    }
    match page {
        Some(n) => match pages.iter().find(|p| p.page == n) {
            Some(p) => Ok(vec![*p]),
            None if pages.is_empty() && n == 1 && main_cid > 0 => Ok(fallback.to_vec()),
            None => Err(n),
        },
        None => Ok(match pages.first() {
            Some(p) => vec![*p],
            None => fallback.to_vec(),
        }),
    }
}

// ------------------------------------------------------------------ 语言选择

fn entry_lan(e: &Value) -> &str {
    e.get("lan").and_then(|x| x.as_str()).unwrap_or("")
}

fn is_chinese(lan: &str) -> bool {
    let l = lan.to_ascii_lowercase();
    l == "zh-cn" || l.starts_with("zh") || l.ends_with("-zh")
}

fn lang_matches(e: &Value, want: &str) -> bool {
    let l = entry_lan(e).to_ascii_lowercase();
    let w = want.to_ascii_lowercase();
    l == w || l.strip_prefix("ai-").is_some_and(|s| s == w)
}

/// 从字幕表里挑条目：`all` 全要；指定语言按码匹配；默认中文优先（zh-CN → 任意 zh → 第一条）。
fn pick_entries<'a>(entries: &'a [Value], want: Option<&str>) -> Vec<(usize, &'a Value)> {
    let usable: Vec<(usize, &Value)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| has_subtitle_url(e))
        .collect();
    match want {
        Some(l) if l.eq_ignore_ascii_case("all") => usable,
        Some(l) => usable
            .into_iter()
            .filter(|(_, e)| lang_matches(e, l))
            .collect(),
        None => {
            if let Some(hit) = usable
                .iter()
                .find(|(_, e)| entry_lan(e).eq_ignore_ascii_case("zh-CN"))
            {
                return vec![*hit];
            }
            if let Some(hit) = usable.iter().find(|(_, e)| is_chinese(entry_lan(e))) {
                return vec![*hit];
            }
            usable.into_iter().take(1).collect()
        }
    }
}

// ------------------------------------------------------------------ 退出码

fn exit_code_for(codes: &[String]) -> u8 {
    if codes.is_empty() {
        return 0;
    }
    if codes
        .iter()
        .all(|c| matches!(c.as_str(), "no_subtitle" | "no_page"))
    {
        return 4;
    }
    if codes.iter().any(|c| c == "auth_required") {
        return 5;
    }
    if codes.iter().all(|c| c == "invalid_target") {
        return 2;
    }
    3
}

// ------------------------------------------------------------------ 主流程

fn cmd_sub(m: &ArgMatches) -> Result<u8, Failure> {
    let targets = targets_of(m);
    let text = flag(m, "text");
    let format = one(m, "format").unwrap_or_else(|| "srt".to_string());
    if !matches!(format.as_str(), "srt" | "txt" | "json") {
        return Err(Failure::Die(format!(
            "--format 只能是 srt / txt / json（收到 {format}）"
        )));
    }
    if targets.is_empty() {
        return Err(Failure::Die("sub 需要至少 1 个视频链接或 BV 号".into()));
    }
    let page_arg = one(m, "page").and_then(|s| s.trim().parse::<i64>().ok());
    let all = flag(m, "all");
    let lang = one(m, "lang").filter(|s| !s.trim().is_empty());
    let dir = prepare_dir(one(m, "out").or_else(|| one(m, "dir")))?;

    let creds = load_creds();
    let cookie = sign::port::cookie_header(creds.clone()).map_err(Failure::Raw)?;
    if cookie.trim().is_empty() {
        let f = Failure::Cli(CliError::new(
            "auth",
            "字幕接口需要登录态：当前没有 cookie",
        ));
        print_line(&err_line(&f));
        return Ok(5);
    }

    let single = targets.len() == 1;
    let mut items: Vec<Value> = Vec::new();
    let mut tables: HashMap<String, Vec<Value>> = HashMap::new();

    for raw in &targets {
        let t = match parse_port::parse_target(raw.clone()) {
            Ok(t) => t,
            Err(msg) => {
                if single {
                    return Err(Failure::Die(msg));
                }
                items.push(err_item(raw, &Failure::Die(msg)));
                continue;
            }
        };
        if t.get("type").and_then(|x| x.as_str()) != Some("video") {
            let msg = "sub 需要视频链接或 BV 号（列投稿请用 list）";
            if single {
                return Err(Failure::Die(msg.into()));
            }
            items.push(err_item(raw, &Failure::Die(msg.into())));
            continue;
        }
        let (bvid, pages, main_cid) = match resolve(&t) {
            Ok(v) => v,
            Err(f) => {
                if let Some(exit) = absorb(&f, raw, &mut items) {
                    print_line(&err_line(&f));
                    return Ok(exit);
                }
                continue;
            }
        };
        let wanted = match wanted_pages(page_arg, all, &pages, main_cid) {
            Ok(v) => v,
            Err(n) => {
                let f = Failure::Cli(CliError::new(
                    "no_page",
                    format!("该视频没有第 {n} 个分P"),
                ));
                if let Some(exit) = absorb(&f, &bvid, &mut items) {
                    print_line(&err_line(&f));
                    return Ok(exit);
                }
                continue;
            }
        };

        'pages: for pg in &wanted {
            let table = match table_for(&bvid, pg.cid, &creds, &mut tables) {
                Ok(t) => t,
                Err(f) => {
                    if let Some(exit) = absorb(&f, &bvid, &mut items) {
                        print_line(&err_line(&f));
                        return Ok(exit);
                    }
                    continue 'pages;
                }
            };
            let picked = pick_entries(&table, lang.as_deref());
            if picked.is_empty() {
                let f = no_subtitle();
                if let Some(exit) = absorb(&f, &bvid, &mut items) {
                    print_line(&err_line(&f));
                    return Ok(exit);
                }
                continue 'pages;
            }
            for (idx, entry) in picked {
                let annotated = with_lang(entry, &lang_of(entry, idx));
                match export(&bvid, pg.cid, pg.page, &annotated, &format, &dir) {
                    Ok(sf) => items.push(sub_item(&sf)),
                    Err(f) => {
                        if let Some(exit) = absorb(&f, &bvid, &mut items) {
                            print_line(&err_line(&f));
                            return Ok(exit);
                        }
                    }
                }
            }
        }
    }

    finish(items, text)
}

/// 吸收一次失败：风控类 → 返回中止码（停整个命令，不重试）；其余 → 记为一条失败项。
fn absorb(f: &Failure, bvid: &str, items: &mut Vec<Value>) -> Option<u8> {
    if code_of(category_of(f)) == "blocked" {
        return Some(3);
    }
    items.push(err_item(bvid, f));
    None
}

fn category_of(f: &Failure) -> &str {
    match f {
        Failure::Cli(e) => e.category,
        Failure::Raw(_) => "unknown",
        Failure::Die(_) => "invalid_target",
    }
}

fn table_for(
    bvid: &str,
    cid: i64,
    creds: &Value,
    cache: &mut HashMap<String, Vec<Value>>,
) -> Result<Vec<Value>, Failure> {
    let key = format!("{bvid}@{cid}");
    if let Some(t) = cache.get(&key) {
        return Ok(t.clone());
    }
    let t = subtitle_table(bvid, cid, creds)?;
    cache.insert(key, t.clone());
    Ok(t)
}

fn err_item(bvid: &str, f: &Failure) -> Value {
    let mut o = Map::new();
    o.insert("bvid".into(), json!(bvid));
    o.insert("error".into(), error_obj(f));
    Value::Object(o)
}

fn sub_item(f: &SubFile) -> Value {
    let mut o = Map::new();
    o.insert("bvid".into(), json!(f.bvid));
    o.insert("cid".into(), json!(f.cid));
    o.insert("page".into(), json!(f.page));
    o.insert("lang".into(), json!(f.lang));
    o.insert("format".into(), json!(f.format));
    o.insert("path".into(), json!(f.path));
    o.insert("bytes".into(), json!(f.bytes));
    Value::Object(o)
}

fn finish(items: Vec<Value>, text: bool) -> Result<u8, Failure> {
    let count = items.len() as i64;
    let codes: Vec<String> = items
        .iter()
        .filter_map(|i| {
            i.pointer("/error/code")
                .and_then(|x| x.as_str())
                .map(str::to_string)
        })
        .collect();
    let failed = codes.len() as i64;
    let success = count - failed;
    let exit = if success > 0 {
        0
    } else {
        exit_code_for(&codes)
    };
    if text {
        for it in &items {
            match it.get("error") {
                Some(e) => println!(
                    "✗ {} {}",
                    it.get("bvid").and_then(|x| x.as_str()).unwrap_or(""),
                    e.get("message").and_then(|x| x.as_str()).unwrap_or("")
                ),
                None => println!(
                    "✓ {}",
                    it.get("path").and_then(|x| x.as_str()).unwrap_or("")
                ),
            }
        }
        return Ok(exit);
    }
    let data = json!({"count": count, "failed": failed, "items": items});
    if success > 0 {
        print_line(&ok_line(data));
    } else {
        let err = items
            .first()
            .and_then(|i| i.get("error").cloned())
            .unwrap_or_else(|| json!({"code": "unknown", "message": "字幕导出失败"}));
        let mut o = Map::new();
        o.insert("ok".into(), json!(false));
        o.insert("schema".into(), json!(SCHEMA_V2));
        o.insert("error".into(), err);
        o.insert("data".into(), data);
        print_line(&Value::Object(o));
    }
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Arg, ArgAction, Command};

    /// 本地最小 clap 面：只为本文件的行为提供 `ArgMatches`（真实定义在基座 `cli.rs`）。
    fn matches(argv: &[&str]) -> ArgMatches {
        Command::new("sub")
            .arg(Arg::new("cmd").required(true).num_args(1..))
            .arg(Arg::new("page").long("page"))
            .arg(Arg::new("all").long("all").action(ArgAction::SetTrue))
            .arg(Arg::new("lang").long("lang"))
            .arg(Arg::new("format").long("format"))
            .arg(Arg::new("out").short('o').long("out"))
            .arg(Arg::new("text").long("text").action(ArgAction::SetTrue))
            .try_get_matches_from(std::iter::once("sub").chain(argv.iter().copied()))
            .unwrap()
    }

    fn entry(lan: &str, url: &str) -> Value {
        json!({"lan": lan, "lan_doc": lan, "subtitle_url": url})
    }

    #[test]
    fn bad_format_is_exit_2() {
        let m = matches(&["BV1xx", "--format", "zzz"]);
        assert_eq!(run(&m), ExitCode::from(2));
    }

    #[test]
    fn default_picks_chinese_first() {
        let table = vec![
            entry("en-US", "//a/en.json"),
            entry("zh-CN", "//a/zh.json"),
            entry("ai-zh", "//a/ai.json"),
        ];
        let picked = pick_entries(&table, None);
        assert_eq!(picked.len(), 1);
        assert_eq!(entry_lan(picked[0].1), "zh-CN");
        assert_eq!(picked[0].0, 1);
    }

    #[test]
    fn default_falls_back_to_first_usable() {
        let table = vec![entry("", ""), entry("en-US", "//a/en.json")];
        let picked = pick_entries(&table, None);
        assert_eq!(picked.len(), 1);
        assert_eq!(entry_lan(picked[0].1), "en-US");
    }

    #[test]
    fn all_and_explicit_lang_selection() {
        let table = vec![entry("zh-CN", "//a/zh.json"), entry("en-US", "//a/en.json")];
        assert_eq!(pick_entries(&table, Some("all")).len(), 2);
        assert_eq!(pick_entries(&table, Some("en-us")).len(), 1);
        let ai = vec![entry("ai-zh", "//a/ai.json")];
        assert_eq!(pick_entries(&ai, Some("zh")).len(), 1, "ai-zh 视作 zh");
        assert!(pick_entries(&table, Some("ja")).is_empty());
    }

    #[test]
    fn entries_without_url_are_skipped() {
        let table = vec![entry("zh-CN", ""), entry("zh-TW", "//a/tw.json")];
        let picked = pick_entries(&table, None);
        assert_eq!(picked.len(), 1);
        assert_eq!(entry_lan(picked[0].1), "zh-TW");
    }

    #[test]
    fn exit_codes_are_semantic() {
        assert_eq!(exit_code_for(&[]), 0);
        assert_eq!(exit_code_for(&["no_subtitle".to_string()]), 4);
        assert_eq!(exit_code_for(&["no_page".to_string()]), 4);
        assert_eq!(exit_code_for(&["auth_required".to_string()]), 5);
        assert_eq!(exit_code_for(&["invalid_target".to_string()]), 2);
        assert_eq!(exit_code_for(&["network".to_string()]), 3);
        assert_eq!(exit_code_for(&["blocked".to_string()]), 3);
    }

    #[test]
    fn error_shapes_match_contract() {
        let no_sub = error_obj(&no_subtitle());
        assert_eq!(no_sub["code"], json!("no_subtitle"));
        assert_eq!(no_sub["message"], json!("该视频没有可用字幕"));
        assert!(no_sub.get("hint").is_none());

        let auth = error_obj(&Failure::Cli(CliError::new("auth", "需要登录")));
        assert_eq!(auth["code"], json!("auth_required"));
        assert_eq!(auth["hint"], json!("先执行 bcli login"));

        let blocked = error_obj(&Failure::Cli(CliError::new("blocked", "HTTP 412")));
        assert_eq!(blocked["code"], json!("blocked"));
        assert_eq!(
            blocked["hint"],
            json!("等几分钟再试，或减少一次提交的视频数")
        );
    }

    #[test]
    fn item_error_is_bvid_plus_error() {
        let it = err_item("BV1yy", &no_subtitle());
        assert_eq!(it["bvid"], json!("BV1yy"));
        assert_eq!(it["error"]["code"], json!("no_subtitle"));
        assert_eq!(it["error"]["message"], json!("该视频没有可用字幕"));
    }

    #[test]
    fn blocked_aborts_whole_command() {
        let f = Failure::Cli(CliError::new("blocked", "HTTP 412"));
        let mut items: Vec<Value> = Vec::new();
        assert_eq!(absorb(&f, "BV1xx", &mut items), Some(3));
        assert!(items.is_empty(), "风控失败不进 items，整命令中止");
    }

    #[test]
    fn non_blocked_becomes_item_and_continues() {
        let f = Failure::Cli(CliError::new("network", "连接失败"));
        let mut items: Vec<Value> = Vec::new();
        assert_eq!(absorb(&f, "BV1xx", &mut items), None);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["error"]["code"], json!("network"));
    }

    #[test]
    fn out_dir_is_created() {
        let base = std::env::temp_dir().join(format!("bcli-sub-out-{}", std::process::id()));
        let target = base.join("nested/dir");
        let dir = prepare_dir(Some(target.to_string_lossy().into_owned()))
            .ok()
            .unwrap();
        assert!(dir.is_dir());
        assert_eq!(dir, target);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn wanted_pages_page_all_default() {
        let pages = [
            PageSel { page: 1, cid: 11 },
            PageSel { page: 2, cid: 22 },
        ];
        assert_eq!(wanted_pages(None, false, &pages, 11).ok().unwrap()[0].cid, 11);
        assert_eq!(wanted_pages(None, true, &pages, 11).ok().unwrap().len(), 2);
        assert_eq!(wanted_pages(Some(2), false, &pages, 11).ok().unwrap()[0].cid, 22);
        assert_eq!(wanted_pages(Some(9), false, &pages, 11), Err(9));
        // 单P 视频：pages 缺失时 --page 1 退主 cid
        assert_eq!(wanted_pages(Some(1), false, &[], 33).ok().unwrap()[0].cid, 33);
    }
}
