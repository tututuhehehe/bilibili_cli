use std::ffi::OsString;

use clap::{Arg, ArgAction, Command, value_parser};

/// The command `units::dispatch` gets when argv names no subcommand.
pub const ROOT: &str = "bilibili_cli";

/// clap 侧 int 校验 = Python `int()`（借 parse 单元 pystr：Nd 数字、数字间下划线）。
/// frontspec 接受面与 clap 接受面由此保持一致（否则 Pass 后 clap 拒绝 → 内部失配）。
fn py_int_cli(s: &str) -> Result<i64, String> {
    parse::pystr::py_int(s)
}

fn rest() -> Arg {
    Arg::new("args")
        .num_args(0..)
        .trailing_var_arg(true)
        .allow_hyphen_values(true)
        .value_parser(value_parser!(OsString))
}

/// Routes argv to a command. Anything this parser rejects runs the original, so it never
/// has to match every way the original accepts its arguments.
pub fn command() -> Command {
    Command::new(ROOT)
        .disable_help_flag(true)
        .disable_version_flag(true)
        .disable_help_subcommand(true)
        .args_conflicts_with_subcommands(true)
        .infer_long_args(true)
        .arg(rest())
        .subcommand(Command::new("help").disable_help_flag(true).arg(rest()))
        .subcommand(
            Command::new("search")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(
                    Arg::new("keyword")
                        .required(true)
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("limit")
                        .short('n')
                        .long("limit")
                        .default_value("10")
                        .allow_hyphen_values(true)
                        .value_parser(py_int_cli),
                )
                .arg(
                    Arg::new("sort")
                        .long("sort")
                        .default_value("totalrank")
                        .value_parser(["totalrank", "play", "new", "dm", "stow"]),
                )
                .arg(Arg::new("users").long("users").action(ArgAction::SetTrue))
                // --full 与 --desc 是同一个开关（同一个 id）。
                // 保留 id="desc"（既有实现已在读它），--full 为可见别名：
                // units 侧一律读 matches.get_flag("desc")，两个旗标都生效。
                .arg(
                    Arg::new("desc")
                        .long("desc")
                        .alias("full")
                        .action(ArgAction::SetTrue),
                )
                .arg(
                    Arg::new("cursor")
                        .long("cursor")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("no_fill")
                        .long("no-fill")
                        .action(ArgAction::SetTrue),
                )
                .arg(Arg::new("text").long("text").action(ArgAction::SetTrue))
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)),
        )
        .subcommand(
            Command::new("sub")
                .disable_help_flag(true)
                .infer_long_args(true)
                // 位置参数 1..N：BV 号 / 视频链接，可给多个（units/sub.rs 读 get_many("cmd")）
                .arg(
                    Arg::new("cmd")
                        .required(true)
                        .num_args(1..)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("page")
                        .long("page")
                        .default_value("1")
                        .allow_hyphen_values(true)
                        .value_parser(py_int_cli),
                )
                .arg(Arg::new("all").long("all").action(ArgAction::SetTrue))
                .arg(
                    Arg::new("lang")
                        .long("lang")
                        .default_value("all")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("format")
                        .long("format")
                        .default_value("srt")
                        .value_parser(["srt", "txt", "json"]),
                )
                .arg(
                    Arg::new("out")
                        .short('o')
                        .long("out")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(Arg::new("text").long("text").action(ArgAction::SetTrue))
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)),
        )
        .subcommand(
            Command::new("list")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(
                    Arg::new("target")
                        .required(true)
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("limit")
                        .short('n')
                        .long("limit")
                        .default_value("20")
                        .allow_hyphen_values(true)
                        .value_parser(py_int_cli),
                )
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue))
                .arg(Arg::new("rights").long("rights").action(ArgAction::SetTrue)),
        )
        .subcommand(
            Command::new("info")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(
                    Arg::new("target")
                        .required(true)
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                // 默认就是 v2 JSON；--json 保留为无作用别名，--text 走人类可读输出。
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue))
                .arg(Arg::new("text").long("text").action(ArgAction::SetTrue)),
        )
        // ---- MERGE-HOOK：正式定义归 agent A（feat/contract）。若 A 已注册 sub，整体丢弃本提交。----
        .subcommand(
            Command::new("sub")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(
                    Arg::new("cmd")
                        .required(true)
                        .num_args(1..)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("page")
                        .long("page")
                        .num_args(1)
                        .value_parser(py_int_cli),
                )
                .arg(Arg::new("all").long("all").action(ArgAction::SetTrue))
                .arg(
                    Arg::new("lang")
                        .long("lang")
                        .num_args(1)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("format")
                        .long("format")
                        .default_value("srt")
                        .value_parser(["srt", "txt", "json"]),
                )
                .arg(
                    Arg::new("out")
                        .short('o')
                        .long("out")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(Arg::new("text").long("text").action(ArgAction::SetTrue)),
        )
        .subcommand(
            Command::new("doctor")
                .disable_help_flag(true)
                .infer_long_args(true),
        )
        .subcommand(
            Command::new("login")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(Arg::new("tv").long("tv").action(ArgAction::SetTrue)),
        )
        .subcommand(
            Command::new("dl")
                .disable_help_flag(true)
                .infer_long_args(true)
                .arg(
                    Arg::new("target")
                        .required(true)
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(Arg::new("audio").long("audio").action(ArgAction::SetTrue))
                .arg(Arg::new("cover").long("cover").action(ArgAction::SetTrue))
                .arg(
                    Arg::new("quality")
                        .long("quality")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(
                    Arg::new("codec")
                        .long("codec")
                        .default_value("avc")
                        .value_parser(["avc", "hevc", "av1"]),
                )
                .arg(
                    Arg::new("parallel")
                        .long("parallel")
                        .default_value("4")
                        .allow_hyphen_values(true)
                        .value_parser(py_int_cli),
                )
                .arg(
                    Arg::new("out")
                        .short('o')
                        .long("out")
                        .num_args(1)
                        .allow_hyphen_values(true)
                        .value_parser(value_parser!(OsString)),
                )
                .arg(Arg::new("subs").long("subs").action(ArgAction::SetTrue))
                .arg(
                    Arg::new("keep_parts")
                        .long("keep-parts")
                        .action(ArgAction::SetTrue),
                )
                .arg(Arg::new("json").long("json").action(ArgAction::SetTrue)),
        )
}
