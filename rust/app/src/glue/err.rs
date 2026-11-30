//! 错误模型：`CliError` / `LABELS` / `HINTS` / `CURL_EXIT` / `BIZ_CODES` / `report`，
//! 以及命令胶水统一的 `Failure`（CliError 或未预期错误）→ 退出码。
//! 另含 v2 契约信封：`ok_line` / `err_line` / `error_code` / `fail_exit_v2`。

use std::io::Write;
use std::process::ExitCode;

use serde_json::{Value, json};

/// v1：`list` / `dl` / `doctor` 的 `--json` 输出照旧。
pub const SCHEMA: &str = "bilibili_cli.v1";
/// v2：`search` / `sub` / `info`（默认输出）的契约信封。
pub const SCHEMA_V2: &str = "bilibili_cli.v2";

pub struct CliError {
    pub category: &'static str,
    pub summary: String,
    pub endpoint: String,
    pub http: i64,
    pub code: Option<i64>,
    pub raw: String,
    pub channel: &'static str,
}

impl CliError {
    pub fn new(category: &'static str, summary: impl Into<String>) -> Self {
        Self {
            category,
            summary: summary.into(),
            endpoint: String::new(),
            http: 0,
            code: None,
            raw: String::new(),
            channel: "",
        }
    }
    pub fn endpoint(mut self, e: impl Into<String>) -> Self {
        self.endpoint = e.into();
        self
    }
    pub fn http(mut self, h: i64) -> Self {
        self.http = h;
        self
    }
    pub fn code(mut self, c: i64) -> Self {
        self.code = Some(c);
        self
    }
    pub fn raw(mut self, r: impl Into<String>) -> Self {
        self.raw = r.into();
        self
    }
    pub fn channel(mut self, c: &'static str) -> Self {
        self.channel = c;
        self
    }
}

// ------------------------------------------------------------------ v2 契约信封

/// 现有五层归因 category → 契约 `error.code`。
/// 已是契约码的 category 原样透传（`not_found` / `no_result` / `no_subtitle` /
/// `invalid_input` / `internal` 为 v2 新增 category）。
pub fn error_code(category: &str) -> &'static str {
    match category {
        "network" | "tls" | "timeout" | "empty" => "network_error",
        "blocked" | "rate_limit" => "blocked",
        "auth" => "auth_required",
        "rights" => "permission_denied",
        "interface" | "server" => "upstream_error",
        "missing" => "missing_dependency",
        "not_found" => "not_found",
        "no_result" => "no_result",
        "no_subtitle" => "no_subtitle",
        "no_page" => "no_page",
        "invalid_target" => "invalid_target",
        "invalid_input" => "invalid_input",
        _ => "internal",
    }
}

/// 每个 `error.code` 的 hint：一句**可执行的下一步**（产品要求，不写“请重试”式空话）。
pub fn error_hint(code: &str) -> &'static str {
    match code {
        "invalid_input" => "核对参数：bcli help <command> 看用法",
        "network_error" => "检查网络 / DNS 后重试；持续失败用 bcli doctor 自检",
        "blocked" => "等几分钟再试，或减少 -n",
        "auth_required" => "先执行 bcli login",
        "permission_denied" => "大会员 / 充电内容需对应权益：换一条视频，或先 bcli login 确认账号",
        "not_found" => "核对 BV 号或链接；先 bcli search <关键词> 搜到再复制 bvid",
        "no_result" => "换个关键词，或 --sort play 看热门",
        "no_subtitle" => "这条没有可用字幕：换一条视频，或用 bcli info 看内容指标",
        "no_page" => "用 --page 1 或 --all 看现有分P；分P 列表用 bcli info",
        "invalid_target" => "核对 BV 号或链接；bcli search <关键词> 可以先搜到 bvid",
        "upstream_error" => "接口可能改版：稍后重试，持续出现请上报",
        "missing_dependency" => "先装缺少的命令（brew install ffmpeg qrencode）",
        _ => "重试一次；持续出现请上报",
    }
}

/// category → 进程退出码（0 成功 / 2 参数 / 3 网络或接口 / 4 无结果或无字幕 /
/// 5 需登录 / 6 缺依赖 / 7 权益不足）。
pub fn exit_code_of(category: &str) -> u8 {
    match error_code(category) {
        "invalid_input" => 2,
        "invalid_target" => 2,
        "no_result" | "no_subtitle" | "no_page" => 4,
        "auth_required" => 5,
        "missing_dependency" => 6,
        "permission_denied" => 7,
        _ => 3,
    }
}

/// 成功行：`{"ok":true,"schema":"bilibili_cli.v2","data":{…}}`（紧凑单行）。
pub fn ok_line(data: Value) -> String {
    serde_json::to_string(&json!({
        "ok": true,
        "schema": SCHEMA_V2,
        "data": data,
    }))
    .unwrap_or_default()
}

/// 失败行：`{"ok":false,"schema":"bilibili_cli.v2","error":{code,message,hint}}`（紧凑单行）。
pub fn err_line(e: &CliError) -> String {
    let code = error_code(e.category);
    serde_json::to_string(&json!({
        "ok": false,
        "schema": SCHEMA_V2,
        "error": {
            "code": code,
            "message": e.summary,
            "hint": error_hint(code),
        },
    }))
    .unwrap_or_default()
}

/// 失败对象：`{code,message,hint}`（`items[].error` 与顶层 `error` 同一形状）。
pub fn err_obj(e: &CliError) -> Value {
    let code = error_code(e.category);
    json!({
        "code": code,
        "message": e.summary,
        "hint": error_hint(code),
    })
}

/// 失败行（按契约码直接拼）：`{"ok":false,…,"error":{code,message,hint}}`。
pub fn err_line_parts(code: &str, message: impl Into<String>) -> String {
    serde_json::to_string(&json!({
        "ok": false,
        "schema": SCHEMA_V2,
        "error": {
            "code": code,
            "message": message.into(),
            "hint": error_hint(code),
        },
    }))
    .unwrap_or_default()
}

/// `Failure` → 失败对象（`Die` 归 `invalid_target`：参数/目标不可解析）。
pub fn error_obj_of(f: &Failure) -> Value {
    match f {
        Failure::Cli(e) => err_obj(e),
        Failure::Die(msg) => json!({
            "code": "invalid_target",
            "message": msg,
        }),
        Failure::Raw(s) => json!({
            "code": "internal",
            "message": format!("未预期错误: {s}"),
            "hint": error_hint("internal"),
        }),
    }
}

/// `Failure` → 失败行（任意 `Failure` 都能装信封）。
pub fn err_line_any(f: &Failure) -> String {
    serde_json::to_string(&json!({
        "ok": false,
        "schema": SCHEMA_V2,
        "error": error_obj_of(f),
    }))
    .unwrap_or_default()
}

/// v2 命令的失败出口：stdout 打 `err_line`，stderr 打人类可读细节，退出码按 category。
/// `Die`（参数错）与 `Raw`（未预期）保留原有的 stderr 文案，不额外加框。
pub fn fail_exit_v2(f: Failure) -> ExitCode {
    match f {
        Failure::Cli(e) => {
            println!("{}", err_line(&e));
            report(&e);
            eprintln!("  下一步：{}", error_hint(error_code(e.category)));
            ExitCode::from(exit_code_of(e.category))
        }
        Failure::Die(msg) => {
            let e = CliError::new("invalid_input", msg.clone());
            println!("{}", err_line(&e));
            eprintln!("错误: {msg}");
            ExitCode::from(2)
        }
        Failure::Raw(s) => {
            let e = CliError::new("internal", format!("未预期错误: {s}"));
            println!("{}", err_line(&e));
            eprintln!("错误: {}", e.summary);
            eprintln!("  下一步：{}", error_hint("internal"));
            ExitCode::from(3)
        }
    }
}

/// `LABELS`（bilibili_cli.py:120）。
pub fn label(category: &str) -> &str {
    match category {
        "network" => "网络 / 域名",
        "tls" => "TLS",
        "timeout" => "超时",
        "empty" => "空响应",
        "blocked" => "风控拦截",
        "auth" => "密钥 / 登录态",
        "interface" => "接口改版",
        "rights" => "账号权益",
        "rate_limit" => "频率限制",
        "server" => "服务端",
        "missing" => "缺少依赖",
        "invalid_input" => "参数",
        "not_found" => "找不到资源",
        "no_result" => "无结果",
        "no_subtitle" => "无字幕",
        "internal" => "内部错误",
        "unknown" => "未知",
        other => other,
    }
}

/// `HINTS`（bilibili_cli.py:94）。
pub fn hint(category: &str) -> &'static str {
    match category {
        "network" => "检查网络 / DNS；key 本身没问题",
        "tls" => "稍后重试，或换网络",
        "timeout" => "稍后重试或降低频率",
        "empty" => "重试一次",
        "blocked" => "降低频率后重试；持续则换通道",
        "auth" => "重新 `bilibili_cli login`；若刚登录仍报此错，说明接口改了鉴权",
        "interface" => "接口可能已改版：多了必填参数或返回结构变了",
        "rights" => "这是账号权益问题，不是程序问题：大会员 / 充电 / 版权内容各自需要对应许可",
        "rate_limit" => "降低频率",
        "server" => "B 站侧问题，稍后再试",
        _ => "",
    }
}

/// `report`（bilibili_cli.py:126）：逐字对齐的 stderr 报错排版。
pub fn report(e: &CliError) {
    let mut err = std::io::stderr().lock();
    let chan = if e.channel.is_empty() {
        String::new()
    } else {
        format!("（通道 {}）", e.channel)
    };
    let _ = writeln!(err, "\n✗ 失败层级：{}{chan}", label(e.category));
    let _ = writeln!(err, "  原因：{}", e.summary);
    if !e.endpoint.is_empty() {
        let _ = writeln!(err, "  接口：{}", e.endpoint);
    }
    let mut meta: Vec<String> = Vec::new();
    if e.http != 0 {
        meta.push(format!("HTTP {}", e.http));
    }
    if let Some(c) = e.code {
        meta.push(format!("业务码 {c}"));
    }
    if !meta.is_empty() {
        let _ = writeln!(err, "  细节：{}", meta.join(" · "));
    }
    if !e.raw.is_empty() {
        let flat: String = collapse_ws(&e.raw);
        let flat: String = flat.chars().take(160).collect();
        let _ = writeln!(err, "  原文：{flat}");
    }
    let h = hint(e.category);
    if !h.is_empty() {
        let _ = writeln!(err, "  建议：{h}");
    }
}

/// Python `re.sub(r"\s+", " ", s)`：折叠空白为单空格，保留首尾（与 split+join 不同）。
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// `CURL_EXIT`（bilibili_cli.py:70）。
pub fn curl_exit(rc: i32) -> Option<(&'static str, &'static str)> {
    Some(match rc {
        6 => ("network", "DNS 解析失败：域名可能已停用或被屏蔽"),
        7 => ("network", "连接失败：域名或端口不可达"),
        28 => ("timeout", "请求超时：网络慢或被限速"),
        35 => ("tls", "TLS 握手失败：证书问题或中间设备干扰"),
        52 => ("empty", "服务端返回空响应"),
        56 => ("network", "接收数据失败：连接被重置（常伴随风控）"),
        60 => ("tls", "证书校验失败"),
        _ => return None,
    })
}

/// `BIZ_CODES`（bilibili_cli.py:80）：业务码 → (分类, 摘要)。
pub fn biz_code(code: i64) -> Option<(&'static str, &'static str)> {
    Some(match code {
        -101 => ("auth", "账号未登录：需要登录后再试"),
        -352 => ("blocked", "风控校验失败"),
        -412 => ("blocked", "请求被风控拦截"),
        -403 => ("auth", "访问权限不足：签名无效，或 appkey/appsec 已失效"),
        -404 => (
            "interface",
            "资源不存在：ID 错误、接口路径变更，或 appkey 无效",
        ),
        -400 => ("interface", "请求参数不被接受：接口参数可能已改版"),
        -10403 => ("rights", "地区或权限限制：需要对应权益"),
        -509 => ("rate_limit", "请求过于频繁"),
        -799 => ("rate_limit", "请求过于频繁"),
        -500 => ("server", "服务端内部错误"),
        -1 => ("server", "应用不存在或服务暂不可用"),
        87007 => ("rights", "充电专属视频：需要给该 UP 主充电"),
        87008 => ("rights", "充电专属视频：当前账号未充电"),
        76150 => ("rights", "稿件不可见：通常是充电专属/会员专享等权限限制"),
        _ => return None,
    })
}

/// 命令胶水的统一错误：CliError 或未预期错误（Python main 的兜底分支）。
pub enum Failure {
    Cli(CliError),
    Raw(String),
    Die(String),
}

impl From<CliError> for Failure {
    fn from(e: CliError) -> Self {
        Failure::Cli(e)
    }
}
impl From<String> for Failure {
    fn from(s: String) -> Self {
        Failure::Raw(s)
    }
}

/// `report` + main 的退出码映射（rights→7 auth→5 missing→6 其余→3）；
/// 未预期错误走 `die("未预期错误: ...", 3)` 语义。
pub fn fail_exit(f: Failure) -> ExitCode {
    match f {
        Failure::Cli(e) => {
            report(&e);
            let code = match e.category {
                "rights" => 7,
                "auth" => 5,
                "missing" => 6,
                _ => 3,
            };
            ExitCode::from(code as u8)
        }
        Failure::Raw(s) => {
            eprintln!("错误: 未预期错误: {s}");
            ExitCode::from(3)
        }
        Failure::Die(msg) => {
            eprintln!("错误: {msg}");
            ExitCode::from(2)
        }
    }
}
