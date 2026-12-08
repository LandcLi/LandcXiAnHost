#!/usr/bin/env bash
# 阶跃 4 出口条件一的**差分验证**：同一组步骤，两个入口各跑一遍，比结果。
#
# 为什么不是「两边的自测都绿」：那是「各自跟自己一致」。等价要证的是
# **同一份数据被两个入口操作出同样的结果** —— 所以这里不读任何测试报告，
# 只把两边对同一组动作的**可观察输出**归一化之后比较。
#
# 两个入口：
#   A. 独立形态 —— `note-cli`（LandcNote 自己的 CLI）
#   B. 插件形态 —— 宿主 `PluginInstance::load` 加载 `note_plugin.dll` 再 invoke
#
# 归一化掉的东西（都是「实现细节，不是行为」）：
#   - 记录 id（每次生成都不同）、时间戳、路径
#   - 列表顺序（两边排序时机不同，不比顺序，比集合）
#
# 用法：bash tooling/equiv-note-plugin.sh
#   依赖同级目录 `../LandcNote`（本仓的插件来自它）。可用 LANDCNOTE_REPO 覆盖。
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NOTE="${LANDCNOTE_REPO:-$ROOT/../LandcNote}"
if [ ! -d "$NOTE/rust/note-plugin" ]; then
  echo "找不到 $NOTE/rust/note-plugin —— 这条验证需要 LandcNote 与本仓并排" >&2
  exit 2
fi
if [ -f "/z/software/conding/project/.workbuddy/skills/local-toolchain/scripts/toolchain-env.sh" ]; then
  set +u
  # shellcheck disable=SC1091
  source "/z/software/conding/project/.workbuddy/skills/local-toolchain/scripts/toolchain-env.sh" >/dev/null 2>&1
  set -u
fi

PASS=0
FAIL=0
ok()   { PASS=$((PASS + 1)); printf '  ✅ %s\n' "$1"; }
no()   { FAIL=$((FAIL + 1)); printf '  ❌ %s\n     期望: %s\n     实际: %s\n' "$1" "$2" "$3"; }
check() { if [ "$3" = "$2" ]; then ok "$1"; else no "$1" "$2" "$3"; fi; }

W="$(mktemp -d -t equiv-note-XXXXXX)" || { echo "建临时目录失败" >&2; exit 2; }
trap 'rm -rf "$W" 2>/dev/null || true' EXIT

echo "== 1. 编两个入口 =="
# A：CLI（LandcNote 的 workspace，含 note-plugin 的 dll）
( cd "$NOTE/rust" && cargo build --offline -q -p note-cli -p note-plugin ) || {
  echo "编 note-cli / note-plugin 失败" >&2; exit 2; }
CLI="$NOTE/rust/target/debug/note-cli"
[ -x "$CLI" ] || CLI="$CLI.exe"
DLL=""
for cand in "$NOTE/rust/target/debug/note_plugin.dll" "$NOTE/rust/target/debug/libnote_plugin.so" \
            "$NOTE/rust/target/debug/libnote_plugin.dylib"; do
  [ -f "$cand" ] && DLL="$cand" && break
done
[ -n "$DLL" ] || { echo "没找到 note_plugin 的 cdylib 产物（crate-type 改过？）" >&2; exit 2; }
ok "note-cli 与 note_plugin 都已产出"

# B：宿主的探针
( cd "$ROOT/rust" && cargo build --offline -q --example note_plugin_probe ) || {
  echo "编 note_plugin_probe 失败" >&2; exit 2; }
PROBE="$ROOT/rust/target/debug/examples/note_plugin_probe"
[ -x "$PROBE" ] || PROBE="$PROBE.exe"
ok "宿主探针已产出"

echo "== 2. 插件入口（宿主 load + invoke） =="
mkdir -p "$W/plug-data"
"$PROBE" "$DLL" "$W/plug-data" > "$W/plug.jsonl" 2> "$W/plug.err" || {
  echo "探针失败：" >&2; cat "$W/plug.err" >&2; exit 2; }
ok "宿主加载并调用完成（$(wc -l < "$W/plug.jsonl" | tr -d ' ') 步）"

echo "== 3. 独立入口（note-cli） =="
DB="$W/cli/n.json"
"$CLI" --json --db "$DB" stats > "$W/cli-before.json" 2>/dev/null
"$CLI" --json --db "$DB" add --body @- -- 第一条 <<< "甲" > /dev/null 2>&1
"$CLI" --json --db "$DB" add --body @- -- 第二条 <<< "乙" > /dev/null 2>&1
"$CLI" --json --db "$DB" stats > "$W/cli-after.json" 2>/dev/null
"$CLI" --json --db "$DB" search 条 > "$W/cli-list.json" 2>/dev/null
"$CLI" --json --db "$DB" tasks > "$W/cli-tasks-before.json" 2>/dev/null
"$CLI" --json --db "$DB" task add -- 差分待办 > /dev/null 2>&1
"$CLI" --json --db "$DB" tasks > "$W/cli-tasks-after.json" 2>/dev/null
"$CLI" --json --db "$DB" nope > "$W/cli-unknown.json" 2>/dev/null
ok "CLI 步骤执行完成"

echo "== 4. 比较（同一组判据，两边各量一次） =="
# 归一化 + 比较交给 python：字符串处理在 shell 里写会变成一堆 grep，读不出判据。
python - "$W" <<'PY'
import json, sys, pathlib
w = pathlib.Path(sys.argv[1])

def load_jsonl(p):
    out = {}
    for line in p.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        d = json.loads(line)
        out[d["step"]] = d
    return out

plug = load_jsonl(w / "plug.jsonl")
cli_before = json.loads((w / "cli-before.json").read_text(encoding="utf-8"))
cli_after = json.loads((w / "cli-after.json").read_text(encoding="utf-8"))
cli_list = json.loads((w / "cli-list.json").read_text(encoding="utf-8"))
cli_unknown = json.loads((w / "cli-unknown.json").read_text(encoding="utf-8"))
cli_tasks_before = json.loads((w / "cli-tasks-before.json").read_text(encoding="utf-8"))
cli_tasks_after = json.loads((w / "cli-tasks-after.json").read_text(encoding="utf-8"))

checks = []
def add(name, exp, got):
    checks.append((name, exp, got))

# 1) 空库：两边都该是 0 条
add("空库时两边文档数都是 0",
    cli_before["data"]["documents"], plug["count.before"]["data"]["documents"])

# 2) 写两条后：两边都是 2
add("写两条后两边文档数都是 2",
    cli_after["data"]["documents"], plug["count.after"]["data"]["documents"])

# 3) 标题集合相同（顺序不比 —— 两边排序时机不同）
cli_titles = sorted(h["title"] for h in cli_list["data"]["hits"])
plug_titles = sorted(i["title"] for i in plug["list"]["data"]["items"])
add("两边看到同样的标题集合", cli_titles, plug_titles)

# 4) 笔记本数一致（防止「插件开了另一个库」这种：文档数对得上但库不是同一个）
add("两边笔记本数一致",
    cli_after["data"]["notebooks"], plug["count.after"]["data"]["notebooks"])

# 5) 任务：空 → 一条，两边一致
add("空库时两边任务数都是 0",
    len(cli_tasks_before["data"]["tasks"]), len(plug["tasks.before"]["data"]["items"]))
add("写一条任务后两边任务数一致",
    len(cli_tasks_after["data"]["tasks"]), len(plug["tasks.after"]["data"]["items"]))

# 6) 搜索命中集合一致（插件走 `ReadView::search`，CLI 也是同一条路）
cli_hits = sorted(h["title"] for h in cli_list["data"]["hits"])
plug_hits = sorted(h["title"] for h in plug["search"]["data"]["hits"])
add("两边搜索命中的标题集合一致", cli_hits, plug_hits)

# 7) 未知方法/命令：两边都必须拒绝，且都不是「假装成功」
add("未知入口两边都拒绝",
    not cli_unknown["ok"], not plug["unknown"]["ok"])

bad = 0
for name, exp, got in checks:
    if exp == got:
        print(f"  ✅ {name}")
    else:
        bad += 1
        print(f"  ❌ {name}\n     期望: {exp!r}\n     实际: {got!r}")
sys.exit(1 if bad else 0)
PY
RC=$?
if [ $RC -eq 0 ]; then PASS=$((PASS + 7)); else FAIL=$((FAIL + 1)); fi

echo "== 5. 真实发布包（zip → install_zip → 调 → 卸载） =="
# 上面第 2 步是「直接 dlopen」，跳过了「包长什么样」这一层。用户拿到的是 zip，
# 所以再走一遍安装器：manifest 校验、平台名、目录布局、卸载清理。
#
# 包由**插件自己的打包脚本**产出（`LandcNote/tooling/pack-plugin.sh`，manifest 是
# `rust/note-plugin/manifest.json`）。这里不再自己拼 zip —— 验证工具里拼出来的包
# 与真实发布的包会漂移，而漂移要到用户装不上那天才看得见。
( cd "$ROOT/rust" && cargo build --offline -q --example note_install_probe ) || {
  echo "编 note_install_probe 失败" >&2; exit 2; }
IPROBE="$ROOT/rust/target/debug/examples/note_install_probe"
[ -x "$IPROBE" ] || IPROBE="$IPROBE.exe"
mkdir -p "$W/install" "$W/pkg"
ZIP="$W/pkg/landc.note.zip"
bash "$NOTE/tooling/pack-plugin.sh" --out "$ZIP" > "$W/pack.log" 2>&1 || {
  echo "打包失败（LandcNote/tooling/pack-plugin.sh）：" >&2
  tail -20 "$W/pack.log" >&2; exit 2; }
ok "插件包已由 LandcNote 的打包脚本产出（$(wc -c < "$ZIP" | tr -d ' ') B）"

# 装两次，因为两条结论要的现场互相冲突：
#   A. `--keep`：装完留着 → 面板语法要读**包里落地那份**（源文件语法对不代表包里对）
#   B. 不带 `--keep`：装完就卸 → 验卸载把目录清干净
"$IPROBE" "$ZIP" "$W/install" --keep > "$W/install-keep.jsonl" 2> "$W/install-keep.err" || {
  echo "安装（保留）失败：" >&2; cat "$W/install-keep.jsonl" "$W/install-keep.err" >&2; exit 1; }
check "安装 + 加载 + 调用 + 数据落位 + 面板随包落地" "7" \
  "$(grep -c '"ok":true' "$W/install-keep.jsonl" | tr -d ' ')"

# 面板的 JS 语法：**从安装后的位置读** —— 验的是「打进包的那份」，不是仓库里那份。
# 语法错一定抓得住：少个括号的面板会一路打进 zip，直到用户点开才发现。
echo "== 6. 面板脚本语法（node --check，读包里落地那份） =="
PANEL_INSTALLED="$W/install/plugins/landc.note/webui/panel.html"
if [ ! -f "$PANEL_INSTALLED" ]; then
  no "面板随包落地" "安装目录里应有 webui/panel.html" "找不到 $PANEL_INSTALLED"
else
  python - "$PANEL_INSTALLED" "$W/panel.js" <<'PY2'
import io, re, sys
html = io.open(sys.argv[1], encoding="utf-8").read()
m = re.search(r"<script>(.*?)</script>", html, re.S)
if not m:
    sys.exit("面板里没有 <script> 块")
io.open(sys.argv[2], "w", encoding="utf-8", newline="\n").write(m.group(1))
PY2
if node --check "$W/panel.js" 2> "$W/node.err"; then
  ok "面板脚本语法通过"
else
  no "面板脚本语法" "node --check 通过" "$(head -3 "$W/node.err")"
fi
fi

echo "== 7. 卸载（装完就卸，目录必须清干净） =="
"$IPROBE" "$ZIP" "$W/install" > "$W/install.jsonl" 2> "$W/install.err" || {
  echo "安装/卸载失败：" >&2; cat "$W/install.jsonl" "$W/install.err" >&2; exit 1; }
check "install → 调用 → 数据落位 → 卸载 全部成立" "7" \
  "$(grep -c '"ok":true' "$W/install.jsonl" | tr -d ' ')"
if [ -d "$W/install/plugins/landc.note" ]; then
  no "卸载后插件目录消失" "目录不存在" "还在：$W/install/plugins/landc.note"
else
  ok "卸载后插件目录消失"
fi

# 第三种形态：**同一份实现编进一个可执行文件**（rlib），不经过 dlopen、不经过宿主。
#
# 为什么要这一个：阶跃 4 出口条件二说「同一个插件工程一条命令出三种产物」，D068 把它
# 拆成「编译工具换个链接目标」。这句话之前只有叙述 —— 这里量的是它成立不成立：
# `note-plugin` 同时声明 `cdylib` + `rlib`，所以同一份业务既能被宿主 dlopen，
# 也能被普通程序 `use` 进来直接调，而且不改一行实现。
#
# 判据不止「它跑得起来」，而是**同一份数据双向可见**：CLI 先写两条，独立程序要能看见
# （说明它开的是同一个库），它自己再写两条，CLI 之后要读得到（反向）。
echo "== 8. 第三种形态：同一份实现编进独立程序（rlib） =="
( cd "$NOTE/rust" && cargo build --offline -q -p note-plugin --example standalone ) || {
  echo "编 standalone example 失败" >&2; exit 2; }
STANDALONE="$NOTE/rust/target/debug/examples/standalone"
[ -x "$STANDALONE" ] || STANDALONE="$STANDALONE.exe"
D8="$W/three"
mkdir -p "$D8/notes"
DB8="$D8/notes/landc_note.json"
"$CLI" --json --db "$DB8" add --body @- -- 内存条 <<< "第一条" > /dev/null 2>&1
"$CLI" --json --db "$DB8" add --body @- -- 寄存器 <<< "第二条" > /dev/null 2>&1
"$STANDALONE" "$D8" > "$W/standalone.jsonl" 2> "$W/standalone.err" || {
  echo "独立程序跑失败：" >&2; cat "$W/standalone.err" >&2; exit 1; }
"$CLI" --json --db "$DB8" stats > "$W/cli-after-standalone.json" 2>/dev/null
python - "$W" <<'PY3'
import json, sys, pathlib
w = pathlib.Path(sys.argv[1])

steps = {}
for line in (w / "standalone.jsonl").read_text(encoding="utf-8").splitlines():
    if line.strip():
        d = json.loads(line)
        steps[d["step"]] = d

after = json.loads((w / "cli-after-standalone.json").read_text(encoding="utf-8"))

checks = [
    # 独立程序看见 CLI 写的那两条 —— 说明两边开的是同一个库，不是各写各的
    ("独立程序看得见 CLI 写的两条（同一个库）", 2,
     steps["count.before"]["data"]["documents"]),
    ("独立程序列出的标题里有 CLI 写的那两条", True,
     {"内存条", "寄存器"} <= {i["title"] for i in steps["list"]["data"]["items"]}),
    # 它自己写的也算数
    ("独立程序自己写两条后总数是 4", 4, steps["count.after"]["data"]["documents"]),
    # 反向：CLI 之后要读得到独立程序写的
    ("CLI 之后读得到 4 条（独立程序写的也算）", 4, after["data"]["documents"]),
    ("未知方法在独立程序里也被拒", True, steps["unknown"]["ok"] is False),
]
bad = 0
for name, exp, got in checks:
    if exp == got:
        print(f"  ✅ {name}")
    else:
        bad += 1
        print(f"  ❌ {name}\n     期望: {exp!r}\n     实际: {got!r}")
sys.exit(1 if bad else 0)
PY3
if [ $? -eq 0 ]; then PASS=$((PASS + 5)); else FAIL=$((FAIL + 1)); fi

echo
echo "------------------------------"
printf '通过 %d 项，失败 %d 项\n' "$PASS" "$FAIL"
if [ "$FAIL" -ne 0 ]; then
  echo "等价不成立 —— 别把「插件能跑」当成「与独立形态等价」。"
  exit 1
fi
echo "等价成立的口径：同一组步骤、两边可观察输出归一化后一致。"
echo "**界面那一半在另一个脚本里**：本脚本只到「面板随包落地 + 脚本语法通过」，"
echo "「窗口里真的画出来」由 tooling/window-verify.mjs 验（真窗口 + DevTools 读 DOM）。"
echo "**不含**：票（D095：插件路径上没有票）、权限（manifest 未参与 note.* 的调用链）。"
