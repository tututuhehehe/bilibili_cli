#!/usr/bin/env bash
# bilibili_cli 交付前 gate —— 一条命令跑完 fmt / clippy / 单测 / replay 离线基线。
#
#   ./scripts/gate.sh               全量 gate（需要本机有 rust-anything）
#   ./scripts/gate.sh --no-replay   跳过 replay 步（留给以后 CI 用）
#
# 退出码：0 = 全绿；1 = 有检查红了；2 = 本机缺 rust-anything，gate 不完整（非红非绿）
set -euo pipefail

# 无论从哪里调用都回到仓库根：优先问 git，不在仓库里就用脚本自己的位置。
REPO_ROOT=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [ -z "$REPO_ROOT" ]; then
  REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
fi
cd "$REPO_ROOT"

usage() {
  sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'
}

REPLAY=1
for arg in "$@"; do
  case "$arg" in
    --no-replay) REPLAY=0 ;;
    -h|--help) usage; exit 0 ;;
    *)
      printf 'gate.sh: 未知参数 %s\n' "$arg" >&2
      usage >&2
      exit 2
      ;;
  esac
done

TOTAL=5
IDX=0

TMPD=$(mktemp -d "${TMPDIR:-/tmp}/bcli-gate.XXXXXX")
trap 'rm -rf "$TMPD"' EXIT INT TERM

# 每个 crate 的最少通过数 —— 数字只许涨不许跌，加/删测试就同步改这里。
# 数的是 cargo test 输出里所有 `test result: ok. N passed` 的 N 之和（Doc-tests 段落的 0 不计）。
#   app=29    （另有 2 个 #[ignore]，跑不到，不计入）
#   proto=12  （7 个单测 + 5 个集成测试）
#   sign=5
#   parse=0 / play=0：这两个 crate 目前没有任何单测
expected_passed() {
  case "$1" in
    app) echo 29 ;;
    proto) echo 12 ;;
    sign) echo 5 ;;
    parse) echo 0 ;;
    play) echo 0 ;;
    *) echo 0 ;;
  esac
}

# 从 cargo test 输出里加总通过数；`Doc-tests` 之后的段落一律不数。
count_passed() {
  awk '
    /^ *Doc-tests / { skip = 1 }
    /^ *test result: ok\. / {
      if (!skip) {
        for (i = 1; i <= NF; i++) if ($i == "passed;") sum += $(i - 1)
      }
    }
    END { printf "%d\n", sum + 0 }
  ' "$1"
}

step() {
  IDX=$((IDX + 1))
  printf '[%d/%d] %-6s …' "$IDX" "$TOTAL" "$1"
}

ok() {
  printf ' OK'
  if [ -n "${1:-}" ]; then printf '  (%s)' "$1"; fi
  printf '\n'
}

die() {
  # 用法：die <一句话原因> [附注...]；调用前调用方已经把明细打到 stderr
  printf ' FAIL\n'
  printf 'gate.sh: %s\n' "$@" >&2
  exit 1
}

# ---------------------------------------------------------------------------
# 0. 环境检查：replay 依赖本机的 rust-anything，缺了不算红，但 gate 不完整。
# ---------------------------------------------------------------------------
if [ "$REPLAY" -eq 1 ] && ! command -v rust-anything >/dev/null 2>&1; then
  printf 'gate.sh: 本机缺 rust-anything，gate 不完整（replay 的 174 条离线基线靠它跑）\n' >&2
  printf 'gate.sh: 装上 rust-anything 后重跑；只想跑其余四步可加 --no-replay\n' >&2
  exit 2
fi

# ---------------------------------------------------------------------------
# 1. lock 漂移：必须在 replay 之前。replay 步会构建二进制，构建会顺手把过期的
#    Cargo.lock 修好——放后面就永远绿。而 release.yml 用的是 --locked，漂移只会在
#    发版时才炸出来。
# ---------------------------------------------------------------------------
step lock
if ! (cd rust/app && cargo metadata --locked --format-version 1 >/dev/null) >"$TMPD/lock.log" 2>&1; then
  printf ' FAIL\n'
  tail -20 "$TMPD/lock.log" >&2
  printf 'gate.sh: Cargo.lock 与 Cargo.toml 不一致（可能改了依赖或版本号没落到 lock）→ 先在 rust/app 跑 cargo build 并提交 Cargo.lock\n' >&2
  exit 1
fi
ok ''

# ---------------------------------------------------------------------------
# 2. 格式
# ---------------------------------------------------------------------------
step fmt
if ! (cd rust/app && cargo fmt --check) >"$TMPD/fmt.log" 2>&1; then
  printf ' FAIL\n'
  cat "$TMPD/fmt.log" >&2
  printf 'gate.sh: 有未格式化的代码 → 在 rust/app 跑 cargo fmt 后重跑 gate\n' >&2
  exit 1
fi
ok ''

# ---------------------------------------------------------------------------
# 3. lint（-D warnings：有 warning 就是红）
# ---------------------------------------------------------------------------
step clippy
if ! (cd rust/app && cargo clippy --all-targets --release -- -D warnings) >"$TMPD/clippy.log" 2>&1; then
  printf ' FAIL\n'
  tail -60 "$TMPD/clippy.log" >&2
  printf 'gate.sh: clippy 未过（warning 也算红），完整输出见上行\n' >&2
  exit 1
fi
ok ''

# ---------------------------------------------------------------------------
# 4. 五个 crate 的单测：cargo test 空跑也会 ok，所以逐 crate 比通过数
# ---------------------------------------------------------------------------
step test
COUNTS=""
for c in app proto parse play sign; do
  if ! (cd "rust/$c" && cargo test --quiet) >"$TMPD/test-$c.log" 2>&1; then
    printf ' FAIL\n'
    printf 'gate.sh: crate=%s 的 cargo test 有失败，输出末 30 行：\n' "$c" >&2
    tail -30 "$TMPD/test-$c.log" >&2
    exit 1
  fi
  actual=$(count_passed "$TMPD/test-$c.log")
  expected=$(expected_passed "$c")
  if [ "$actual" -lt "$expected" ]; then
    printf ' FAIL\n'
    printf 'gate.sh: crate=%s 期望>=%s 实际=%s\n' "$c" "$expected" "$actual" >&2
    printf 'gate.sh: 测试数只许涨不许跌 —— 是不是删了测试、或者漏跑了测试文件\n' >&2
    exit 1
  fi
  COUNTS="$COUNTS$c=$actual "
done
ok "${COUNTS% }"
printf '       parse/play 无单测，仅由 replay 覆盖\n'

# ---------------------------------------------------------------------------
# 5. replay：174 条离线基线，CI 里不跑（依赖 rust-anything）
# ---------------------------------------------------------------------------
step replay
if [ "$REPLAY" -eq 0 ]; then
  printf ' SKIP\n'
  printf '       跳过 replay（--no-replay）：本次只跑了 1-4 步\n'
else
  # replay 只负责“跑”被测二进制，不会自己编译；先构建出来。
  # 这里刻意带 --locked：lock 漂移必须在第 1 步暴露，不许在这个构建里被顺手修好。
  if ! (cd rust/app && cargo build --release --locked) >"$TMPD/build.log" 2>&1; then
    printf ' FAIL\n'
    tail -30 "$TMPD/build.log" >&2
    printf 'gate.sh: release 构建失败，replay 没有可跑的二进制\n' >&2
    exit 1
  fi
  if ! rust-anything app replay . --build rust/app/target/release/bcli >"$TMPD/replay.log" 2>&1; then
    printf ' FAIL\n'
    tail -20 "$TMPD/replay.log" >&2
    printf 'gate.sh: replay 有基线不符，原始输出见上行与 rust/app-cases/replay-report.md\n' >&2
    exit 1
  fi

  CASES_LINE=$(grep -E '[0-9]+/[0-9]+ cases passed' "$TMPD/replay.log" | tail -1 || true)
  FALLBACK_LINE=$(grep -E 'Fallback rate: *[0-9.]+%' "$TMPD/replay.log" | tail -1 || true)

  if [ -z "$CASES_LINE" ]; then
    printf ' FAIL\n'
    tail -20 "$TMPD/replay.log" >&2
    printf 'gate.sh: replay 输出里没有 cases passed 行，无法判定\n' >&2
    exit 1
  fi

  # 取 `174/174` 这种 token 再拆开（sed 的贪婪匹配会把 174 啃成 4，所以用 awk）
  NUMS=$(printf '%s\n' "$CASES_LINE" | awk '
    { for (i = 1; i <= NF; i++)
        if ($i ~ /^[0-9][0-9]*\/[0-9][0-9]*$/) { split($i, a, "/"); print a[1], a[2]; exit }
    }')
  if [ -z "$NUMS" ]; then
    printf ' FAIL\n'
    printf 'gate.sh: %s\n' "$CASES_LINE" >&2
    printf 'gate.sh: cases passed 行里拆不出 passed/total，无法判定\n' >&2
    exit 1
  fi
  PASSED=${NUMS% *}
  TOTAL_CASES=${NUMS#* }
  case "$CASES_LINE" in
    *failed*)
      printf ' FAIL\n'
      printf 'gate.sh: %s\n' "$CASES_LINE" >&2
      printf 'gate.sh: replay 有 failed case，报告见 rust/app-cases/replay-report.md\n' >&2
      exit 1
      ;;
  esac
  if [ "$PASSED" != "$TOTAL_CASES" ] || [ "$TOTAL_CASES" -lt 174 ]; then
    printf ' FAIL\n'
    printf 'gate.sh: %s\n' "$CASES_LINE" >&2
    printf 'gate.sh: 要求 passed == total 且 total >= 174（当前样本数）, 实得 passed=%s total=%s\n' "$PASSED" "$TOTAL_CASES" >&2
    printf 'gate.sh: 基线只许增不许减；报告见 rust/app-cases/replay-report.md\n' >&2
    exit 1
  fi
  if [ -z "$FALLBACK_LINE" ] || ! printf '%s\n' "$FALLBACK_LINE" | grep -q 'Fallback rate: *0\.0%'; then
    printf ' FAIL\n'
    printf 'gate.sh: %s\n' "${FALLBACK_LINE:-（输出里没有 Fallback rate 行）}" >&2
    printf 'gate.sh: fallback 必须为 0.0%%（离线夹具模式不许回落网络）\n' >&2
    exit 1
  fi
  ok "$CASES_LINE, $FALLBACK_LINE"
fi

# ---------------------------------------------------------------------------
# 汇总
# ---------------------------------------------------------------------------
printf '\ngate 全绿（%d 步）\n' "$TOTAL"
printf '  lock    OK   Cargo.lock 与 Cargo.toml 一致\n'
printf '  fmt     OK   cargo fmt --check 无 diff\n'
printf '  clippy  OK   -D warnings 无输出\n'
printf '  test    OK   %s\n' "${COUNTS% }"
if [ "$REPLAY" -eq 1 ]; then
  printf '  replay  OK   %s\n' "$CASES_LINE"
else
  printf '  replay  SKIP --no-replay\n'
fi
