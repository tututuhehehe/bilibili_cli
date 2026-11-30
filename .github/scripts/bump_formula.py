#!/usr/bin/env python3
"""把 Homebrew 公式里的版本 / url / sha256 改到指定 tag。

用法：bump_formula.py <Formula/bcli.rb> <tag> <源码sha256> <资产sha256>

只改三处（各自成对）：源码 tarball 的 tag 与 sha256、预编译资产的 tag 与 sha256。
改不成就退出非 0——宁可让流水线红，也不要静默发一个指向旧版本的公式。
"""

from __future__ import annotations

import pathlib
import re
import sys

SRC_SHA = re.compile(
    r'(url "https://github\.com/[^"]+/archive/refs/tags/[^"]+"\n\s*sha256 ")[0-9a-f]{64}(")'
)
ASSET_SHA = re.compile(
    r'(/releases/download/[^"]+/bcli-[^"]+\.tar\.gz"\n\s*sha256 ")[0-9a-f]{64}(")'
)


def main() -> int:
    if len(sys.argv) != 5:
        print(__doc__, file=sys.stderr)
        return 2
    path, tag, src_sha, asset_sha = sys.argv[1:]
    p = pathlib.Path(path)
    s = p.read_text()

    before = s
    s = re.sub(r"(archive/refs/tags/)v[^/]+(\.tar\.gz\")", rf"\g<1>{tag}\g<2>", s)
    s = SRC_SHA.sub(rf"\g<1>{src_sha}\g<2>", s)
    s = re.sub(r"(/releases/download/)v[^/]+(/bcli-[^\"]+\.tar\.gz\")", rf"\g<1>{tag}\g<2>", s)
    s = ASSET_SHA.sub(rf"\g<1>{asset_sha}\g<2>", s)

    # 硬校验：三样都必须真的落到文本里，否则说明公式结构变了
    for needle, label in ((tag, "tag"), (src_sha, "源码 sha256"), (asset_sha, "资产 sha256")):
        if needle not in s:
            print(f"公式里没写进 {label}（{needle[:12]}…），结构可能已改", file=sys.stderr)
            return 1
    # 改写后再扫一遍：任何一个残留的非目标 tag 都说明有分支没被覆盖（Intel/Linux 等）
    for stale in re.findall(r"archive/refs/tags/(v[^/\"]+?)\.tar\.gz", s):
        if stale != tag:
            print(f"公式里还有旧 tag：{stale}", file=sys.stderr)
            return 1

    if s != before:
        p.write_text(s)
        print(f"公式已更新到 {tag}")
    else:
        print(f"公式已经是 {tag}，无需改动")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
