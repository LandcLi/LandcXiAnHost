#!/usr/bin/env python3
"""三种产物共用的**那一组**断言。

出处：`02-roadmap.md` 阶跃 4 出口条件二最后一条 ——
「三种产物的行为用**同一组断言**验证，不是三套」。

这份文件就是那句话的落地形式：谁想证明自己那种产物真的等价，就得交出
「JSONL 步骤流 + CLI 事后读数」这两样东西，然后跑这里。不许各自发明一套判据，
因为各写一套的结果一定是「各测各的、都绿」，而等价关系从来没被量过。

用法：
    check-form-parity.py <步骤流.jsonl> <CLI事后.json> <形态名>

判据（每一步都必须对，缺一步就是红 —— 不是「少测一条」）：
    1. 它看得见 CLI 先前写的两条（同一个库，不是各写各的）
    2. 它列出的标题里有那两条
    3. 它自己写两条后总数是 4
    4. CLI 之后读得到 4 条（双向可见，不是单向灌数据）
    5. 未知方法被拒

退出码：0 全过；1 有红；2 输入缺失/形状不对（当作失败，不要当成「没数据可测」）。
"""

import json
import pathlib
import sys

# 形态无关：CLI 先写这两条，任何形态都必须看得见
CLI_TITLES = {"内存条", "寄存器"}
REQUIRED_STEPS = ("count.before", "count.after", "list", "unknown")


def load_steps(path: pathlib.Path) -> dict:
    steps = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            d = json.loads(line)
            steps[d["step"]] = d
    return steps


def main() -> int:
    if len(sys.argv) < 4:
        print("用法: check-form-parity.py <jsonl> <cli-after.json> <形态名>", file=sys.stderr)
        return 2
    jsonl = pathlib.Path(sys.argv[1])
    after_path = pathlib.Path(sys.argv[2])
    label = sys.argv[3]

    if not jsonl.exists() or not after_path.exists():
        print(f"  ❌ {label}：输入缺失（{jsonl.name} / {after_path.name}）", file=sys.stderr)
        return 2
    try:
        steps = load_steps(jsonl)
        after = json.loads(after_path.read_text(encoding="utf-8"))
    except (json.JSONDecodeError, KeyError) as e:
        print(f"  ❌ {label}：输出不是合法的步骤流（{e}）", file=sys.stderr)
        return 2

    missing = [s for s in REQUIRED_STEPS if s not in steps]
    if missing:
        # 「少了几步」不能算过：缺的步骤正是判据本身
        print(f"  ❌ {label}：缺步骤 {missing}", file=sys.stderr)
        return 1

    def safe(getter, default=None):
        try:
            return getter()
        except (KeyError, TypeError):
            return default

    checks = [
        (
            f"{label}看得见 CLI 写的两条（同一个库）",
            2,
            safe(lambda: steps["count.before"]["data"]["documents"]),
        ),
        (
            f"{label}列出的标题里有 CLI 写的那两条",
            True,
            CLI_TITLES
            <= {i.get("title") for i in safe(lambda: steps["list"]["data"]["items"], [])},
        ),
        (
            f"{label}自己写两条后总数是 4",
            4,
            safe(lambda: steps["count.after"]["data"]["documents"]),
        ),
        (
            f"CLI 之后读得到 4 条（{label}写的也算）",
            4,
            safe(lambda: after["data"]["documents"]),
        ),
        (
            f"未知方法在{label}里也被拒（不是静默成功）",
            True,
            steps["unknown"].get("ok") is False
            and safe(lambda: steps["unknown"]["error"]["code"]) == "NO_METHOD",
        ),
    ]

    bad = 0
    for name, expected, got in checks:
        if expected == got:
            print(f"  ✅ {name}")
        else:
            bad += 1
            print(f"  ❌ {name}\n     期望: {expected!r}\n     实际: {got!r}")
    print(f"  -- {label}：{len(checks) - bad}/{len(checks)} 条通过")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
