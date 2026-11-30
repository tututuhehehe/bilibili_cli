//! 输出通道分工：**JSON 只走 stdout，人类进度行走 stderr**。
//!
//! 默认（JSON 模式）下命令往 stdout 只打一行契约信封；过程中的人话（"→ [app] 音频"、
//! "✓ 合并完成"）改走 stderr。`--text` 恢复旧行为：人话回 stdout，不打信封。
//!
//! 用 thread_local 而不是满链路传 bool：进度行散在 `glue/download.rs` 的深层调用里，
//! 传参会把签名污染一大片。同一进程内先 `set_text()` 再执行命令，语义等价。

use std::cell::Cell;

thread_local! {
    // None = 还没判定（沿用人类输出，兼容未接线的旧路径）。
    static TEXT: Cell<Option<bool>> = const { Cell::new(None) };
}

/// 设定本轮命令的输出模式（每个命令入口调一次）。
pub fn set_text(v: bool) {
    TEXT.with(|c| c.set(Some(v)));
}

/// 当前是否人类可读模式。
pub fn text_mode() -> bool {
    TEXT.with(|c| c.get()).unwrap_or(true)
}

/// 过程性人话：`--text` 打 stdout，JSON 模式打 stderr。
pub fn say(msg: impl std::fmt::Display) {
    if text_mode() {
        println!("{msg}");
    } else {
        eprintln!("{msg}");
    }
}

/// 同 `say`，但永远走 stderr（警告 / 降级提示，不属于交付物）。
pub fn warn(msg: impl std::fmt::Display) {
    eprintln!("{msg}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}
