#!/usr/bin/env python3
"""宿主只许从**一个**入口判权限：`perm::Caller::authorize` / `gate_plugin_invoke`。

为什么需要这个检查器：`host_core::perm::check` 是能力那**一半**。谁在宿主里直接调它，
那一处的调用就绕过了票 —— 而绕过是**静默**的：没有报错、没有日志，
只有「带票的调用方拿到了全权」。D095 那次就是这么过来的（交界写在测试文件里，
生产只调 check，三条判据全绿）。

跑法：
    python tooling/check-single-gate.py            # 扫仓库
    python tooling/check-single-gate.py --selftest # 先验检查器自己会不会红

`--selftest` 是必须的：一个只会输出「没找到问题」的检查器，
和没有检查器看起来一模一样（D052 的教训：基线绿证明不了检查器有效）。
"""

import os
import re
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# 宿主侧（会被编译进产物的）目录。测试与文档不在此列：
# 测试里用 `perm::check` 是**对的**（它验的就是能力那一半）。
HOST_DIRS = [
    os.path.join(ROOT, "host-tauri", "src-tauri", "src"),
    os.path.join(ROOT, "rust", "host-mobile-core", "src"),
]

# 直接调「能力闸门」的写法。允许带 `host_core::` 前缀，也要拦住
# `use host_core::perm; perm::check(...)` 这种缩写。
FORBIDDEN = re.compile(r"\bperm::check\s*\(")

# 必须出现的入口（各自至少一处，说明闸门真的接上了）
REQUIRED = [
    ("host-tauri", re.compile(r"\.authorize\s*\(")),
    ("host-tauri", re.compile(r"gate_plugin_invoke\s*\(")),
]

# 这些行是**说明**而不是调用：注释里提到 check 是正常的。
def is_comment(line: str) -> bool:
    s = line.strip()
    return s.startswith("//") or s.startswith("///") or s.startswith("*")


def scan(paths):
    """返回 [(file, line_no, text)]。"""
    hits = []
    for base in paths:
        for dirpath, _dirs, files in os.walk(base):
            for name in files:
                if not name.endswith(".rs"):
                    continue
                full = os.path.join(dirpath, name)
                try:
                    text = open(full, encoding="utf-8").read()
                except OSError:
                    continue
                for i, line in enumerate(text.splitlines(), 1):
                    if is_comment(line):
                        continue
                    if FORBIDDEN.search(line):
                        hits.append((full, i, line.strip()))
    return hits


def rel(p: str) -> str:
    return os.path.relpath(p, ROOT).replace("\\", "/")


def run():
    hits = scan(HOST_DIRS)
    if hits:
        print("宿主里有绕过票的调用（直接调能力闸门 perm::check）：", file=sys.stderr)
        for f, n, line in hits:
            print(f"  {rel(f)}:{n}  {line}", file=sys.stderr)
        print(
            "\n改成 `Caller::authorize`（host_call）或 `gate_plugin_invoke`（业务方法）。"
            "\n直接调 check 不会报错，只会让带票的调用方拿到全权。",
            file=sys.stderr,
        )
        return 1

    # 入口存在性：少了任何一处，上面的「没有违规」就变得没有意义
    # （比如整个文件被换掉、闸门被删 —— 那时「没人调 check」是因为没人判定）。
    for name, pat in REQUIRED:
        base = (
            os.path.join(ROOT, "host-tauri", "src-tauri", "src")
            if name == "host-tauri"
            else os.path.join(ROOT, "rust", "host-mobile-core", "src")
        )
        found = False
        for dirpath, _dirs, files in os.walk(base):
            for f in files:
                if f.endswith(".rs") and pat.search(
                    open(os.path.join(dirpath, f), encoding="utf-8").read()
                ):
                    found = True
        if not found:
            print(f"[{name}] 找不到闸门入口 {pat.pattern}", file=sys.stderr)
            return 1

    print("宿主侧只有一处判定入口（Caller::authorize / gate_plugin_invoke）。")
    return 0


def selftest():
    """变异：把历史错误注回去，检查器必须红；正写法必须绿。"""
    bad = "fn f() { let _ = host_core::perm::check(&p, \"fs.write\", &v); }\n"
    good = "fn f() { let _ = caller.authorize(&p, \"fs.write\", &v); }\n"
    with tempfile.TemporaryDirectory() as d:
        pbad = os.path.join(d, "bad.rs")
        pgood = os.path.join(d, "good.rs")
        open(pbad, "w", encoding="utf-8").write(bad)
        open(pgood, "w", encoding="utf-8").write(good)

        hit_bad = scan([d])
        if len(hit_bad) != 1:
            print(f"自检失败：注回 `perm::check` 之后应当报 1 处，实际 {len(hit_bad)} 处", file=sys.stderr)
            return 1

        os.remove(pbad)
        hit_good = scan([d])
        if hit_good:
            print(f"自检失败：正写法被误报 {len(hit_good)} 处", file=sys.stderr)
            return 1

    print("自检通过：注回旧写法会红，正写法不误报。")
    return 0


if __name__ == "__main__":
    if "--selftest" in sys.argv[1:]:
        sys.exit(selftest())
    sys.exit(run())
