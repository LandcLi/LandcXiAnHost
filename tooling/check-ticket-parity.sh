#!/usr/bin/env bash
# 票一致性：**同一张票**分别喂给 CLI 与插件，两边对同一个业务动作必须同结论。
#
# 守的是 D104 那条尾巴：`05-protocol-v1.md` 待复核第 4 条至今写着
# 「仍没有自动比对，改一边要看另一边」。三张表（CLI `requirements()` /
# 插件 `manifest.requires` / 宿主 `perm::action_of`）里前两张说的是同一件事，
# 2026-12-09 就因为把任务类方法写成 `note:*`（CLI 是 `task:*`）出过
# 「同一份授权、两条路径两个答案」，而当时只靠人逐条对了一遍。
#
# 为什么**不比表**：CLI 那张是「命令 → Gate（资源集合 × 动作）」、认 5 个资源，
# 插件那张是「方法 → 单个 资源:动作」、只有 2 个，粒度和命名空间都不同。
# 硬要比就得再造一张「方法 ↔ 命令」的映射表 —— 那就是**第四张会漂移的表**。
# 所以这里比**行为**：同一张票 + 同一个业务效果，两条路径必须同结论。
#
# 为什么五组而不是三组：只验「拒绝」时，把 `task:write` 错写成 `note:write`
# 两边都拒，看不出来。要让「写降级成别的资源」和「写降级成读」各自暴露，
# 必须同时有**只读票**的对照（T4 就是抓后者的）。
#
# 用法：
#   bash tooling/check-ticket-parity.sh                       # 五组对照
#   bash tooling/check-ticket-parity.sh --mutate task-resource  # 变异必须让它变红
#
# 依赖：LandcNote 仓库（打包、发票、CLI）。默认按 `../LandcNote` 找，
# 可用 LANDC_NOTE_DIR 覆盖。CI 里跑不了（跨私有仓），是本地门禁的一步。

set -uo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
NOTE="${LANDC_NOTE_DIR:-$REPO/../LandcNote}"
W="${LANDC_TICKET_PARITY_DIR:-$(mktemp -d /tmp/ticket-parity.XXXXXX)}"

PASS=0
FAIL=0
ok()  { PASS=$((PASS + 1)); echo "  ✅ $1"; }
bad() { FAIL=$((FAIL + 1)); echo "  ❌ $1"; [ -n "${2:-}" ] && echo "     $2"; }

# Windows 上产物带 .exe，MSYS 的 `test -x` 会透明匹配 .exe，所以**先试 .exe**。
pick() {
  for c in "$1.exe" "$1"; do [ -f "$c" ] && { printf '%s' "$c"; return 0; }; done
  return 1
}

echo "== 0. 工具与仓库 =="
# 工具链从登记表取，别信 PATH（与 equiv-note-plugin.sh 同一段）。
if [ -f "/z/software/conding/project/.workbuddy/skills/local-toolchain/scripts/toolchain-env.sh" ]; then
  set +u
  # shellcheck disable=SC1091
  source "/z/software/conding/project/.workbuddy/skills/local-toolchain/scripts/toolchain-env.sh" >/dev/null 2>&1
  set -u
fi
[ -d "$NOTE/rust" ] || { echo "找不到 LandcNote：$NOTE（用 LANDC_NOTE_DIR 指定）" >&2; exit 2; }
ISSUE=$(pick "$NOTE/rust/target/debug/ticket-issue") || {
  echo "没有 ticket-issue：先在 LandcNote/rust 里 cargo build -p ticket-issue" >&2; exit 2; }
CLI=$(pick "$NOTE/rust/target/debug/note-cli") || {
  echo "没有 note-cli：先在 LandcNote/rust 里 cargo build -p note-cli" >&2; exit 2; }
HOST=$(pick "$REPO/host-tauri/src-tauri/target/debug/landc-xian-host") || {
  echo "没有 landc-xian-host：先在 host-tauri/src-tauri 里 cargo build" >&2; exit 2; }
ok "三个程序都在（ticket-issue / note-cli / landc-xian-host）"
echo "  现场：$W"

# ---- 1. 签发身份与票 ----
echo "== 1. 发票（同一把私钥，只改 --cap） =="
"$ISSUE" keygen --out "$W/tk.key" > "$W/keygen.out" 2>&1 || { echo "keygen 失败" >&2; exit 2; }
# 第一行是公钥，后面几行是「私钥已写入」的提示 —— 只取第一行。
PUB=$(head -1 "$W/keygen.out")
[ ${#PUB} -eq 64 ] || { echo "公钥取不出（应为 64 个 hex）：$PUB" >&2; exit 2; }
: > "$W/revocations.txt"
issue() { "$ISSUE" issue --key "$W/tk.key" --subject u-1 --cap "$1" --ttl 3600; }
issue "task:read"        > "$W/task_read.ticket"    || exit 2
issue "task:read,write"  > "$W/task_rw.ticket"      || exit 2
issue "note:read"        > "$W/note_read.ticket"    || exit 2
issue "note:read,write"  > "$W/note_rw.ticket"      || exit 2
ok "四张票已签（task:read / task:rw / note:read / note:rw）"

# ---- 2. 装真实插件包 ----
echo "== 2. 打包并安装（用插件自己的打包脚本，不自己拼 zip） =="
ZIP="$W/landc.note.zip"
bash "$NOTE/tooling/pack-plugin.sh" --out "$ZIP" > "$W/pack.log" 2>&1 || {
  echo "打包失败：" >&2; tail -15 "$W/pack.log" >&2; exit 2; }
( cd "$REPO/rust" && cargo build --offline -q --example note_install_probe ) || {
  echo "编 note_install_probe 失败" >&2; exit 2; }
IPROBE=$(pick "$REPO/rust/target/debug/examples/note_install_probe") || exit 2
DATA="$W/data"
"$IPROBE" "$(cygpath -w "$ZIP")" "$(cygpath -w "$DATA")" --keep > "$W/install.jsonl" 2> "$W/install.err" || {
  echo "安装失败：" >&2; tail -10 "$W/install.jsonl" "$W/install.err" >&2; exit 2; }
# 授权：`--e2e-installed` 内部会 decide_consent(true)。票探针只在 Granted 下有意义，
# 不先做这一步，313（未授权）会冒充票的结论。
"$HOST" --e2e-installed landc.note --data-dir "$(cygpath -w "$DATA")" > "$W/form.jsonl" 2> "$W/form.err" || {
  echo "形态探针（含授权）失败：" >&2; tail -10 "$W/form.err" >&2; exit 2; }
[ -f "$DATA/plugins/landc.note/manifest.json" ] || { echo "装完没有 manifest" >&2; exit 2; }
ok "插件已装、已授权（$(wc -c < "$ZIP" | tr -d ' ') B）"

DW=$(cygpath -w "$DATA")
REVW=$(cygpath -w "$W/revocations.txt")
DBW=$(cygpath -w "$W/cli.db")

# ---- 3. 五组对照 ----
echo "== 3. 同一张票，两条路径 =="

# CLI 的结论：0 = 放行；`拒绝：` 在 stderr = 拒绝；其余算「判不了」。
cli_verdict() {
  local rc=$1 err=$2
  if [ "$rc" -eq 0 ]; then printf 'allowed'
  elif grep -q "拒绝：" "$err" 2>/dev/null; then printf 'denied'
  else printf 'error(%s)' "$rc"; fi
}
# 宿主票探针：0 = 放行，1 = 拒绝，2 = 用法/环境（判不了）。
host_verdict() {
  case "$1" in
    0) printf 'allowed' ;;
    1) printf 'denied' ;;
    *) printf 'error(%s)' "$1" ;;
  esac
}

# `$3` 是 CLI 那一段命令字面量，全部写在本文件里、不来自外部输入。
# 用 eval 是为了让「命令 + 参数」跟着 case 走，而不是在五处重复拼 --ticket 三个开关。
pair() {
  local name=$1 ticket=$2 cli_cmd=$3 method=$4 payload=$5
  local ticket_path="$W/$ticket.ticket"

  eval "\"$CLI\" --db \"$DBW\" --ticket \"\$(cat \"$ticket_path\")\" --pubkey \"$PUB\" --revocations \"$REVW\" $cli_cmd" \
    > "$W/$name.cli.out" 2> "$W/$name.cli.err"
  local crc=$?

  "$HOST" --ticket-probe "$method" --plugin landc.note --data-dir "$DW" \
    --json "$payload" --ticket "$(cat "$ticket_path")" --pubkey "$PUB" \
    --revocations "$REVW" > "$W/$name.host.json" 2> "$W/$name.host.err"
  local hrc=$?

  local cv hv
  cv=$(cli_verdict "$crc" "$W/$name.cli.err")
  hv=$(host_verdict "$hrc")

  if [ "$cv" = "error($crc)" ] || [ "$hv" = "error($hrc)" ]; then
    bad "$name 判不了（CLI=$cv HOST=$hv）" "$(tail -2 "$W/$name.host.err" 2>/dev/null | tr '\n' ' ')"
  elif [ "$cv" = "$hv" ]; then
    ok "$name 一致：$cv（CLI/HOST） — $ticket × $method"
  else
    bad "$name **分叉**：CLI=$cv / HOST=$hv" \
        "CLI: $(tail -1 "$W/$name.cli.err" 2>/dev/null) | HOST: $(cat "$W/$name.host.json" 2>/dev/null)"
  fi
}

pair T1 task_read   'task-add "票探针任务"'           note.task.add '{"title":"票探针任务"}'
pair T2 task_rw     'task-add "票探针任务2"'          note.task.add '{"title":"票探针任务2"}'
pair T3 task_rw     'add "笔记不该写得进去"'           note.add      '{"title":"笔记不该写得进去"}'
pair T4 note_read   'add "只读票不该写得进去"'         note.add      '{"title":"只读票不该写得进去"}'
pair T5 note_rw     'add "读写票写得进去"'             note.add      '{"title":"读写票写得进去"}'

# ---- 4. 变异：判据必须抓得住 ----
MUTATE="${1:-}"
MUTANT="${2:-task-resource}"
if [ "$MUTATE" = "--mutate" ]; then
  echo "== 4. 变异（必须分叉） =="
  FAIL_BEFORE_MUTATE=$FAIL
  MF="$DATA/plugins/landc.note/manifest.json"
  cp "$MF" "$W/manifest.bak"
  # 宿主读的是**安装目录**这份 manifest（`get_manifest`），所以不用重新打包。
  case "$MUTANT" in
    # D104 那个错的形状：同一个动作换了个资源。要抓它，T2 必须存在且起作用。
    task-resource)
      echo "  变异 A：note.task.add  注明的资源 task → note（T2 应从「一致放行」变成分叉）"
      python - "$MF" note.task.add "note:write" <<'PY'
import io, json, sys
p, method, want = sys.argv[1], sys.argv[2], sys.argv[3]
d = json.load(io.open(p, encoding="utf-8"))
d["requires"][method] = want
io.open(p, "w", encoding="utf-8", newline="\n").write(json.dumps(d, ensure_ascii=False, indent=2))
PY
      pair M1 task_rw 'task-add "变异探针"' note.task.add '{"title":"变异探针"}'
      ;;
    # 「写降级成读」：这条路只有**只读票**能暴露（T4）。要抓它，T4 必须存在且起作用。
    note-read)
      echo "  变异 B：note.add  的写 → 读（T4 应从「一致拒绝」变成分叉）"
      python - "$MF" note.add "note:read" <<'PY'
import io, json, sys
p, method, want = sys.argv[1], sys.argv[2], sys.argv[3]
d = json.load(io.open(p, encoding="utf-8"))
d["requires"][method] = want
io.open(p, "w", encoding="utf-8", newline="\n").write(json.dumps(d, ensure_ascii=False, indent=2))
PY
      pair M2 note_read 'add "变异探针只读"' note.add '{"title":"变异探针只读"}'
      ;;
    *) echo "  未知变异：$MUTANT（task-resource | note-read）"; exit 2 ;;
  esac

  # 上面那条 ❌ 是**预期的**：变异就该分叉。把它记成「判据有效」而不是「失败」，
  # 否则变异模式下脚本永远 exit 1，等于这条自检没人能接进流程。
  if [ "$FAIL" -gt "$FAIL_BEFORE_MUTATE" ]; then
    echo "  ↑ 上面那条 ❌ 是预期的"
    FAIL=$FAIL_BEFORE_MUTATE
    ok "变异 $MUTANT 被抓到（判据有效）"
  else
    bad "变异 $MUTANT 没被抓住 —— 这个脚本对这类错零覆盖力"
  fi
  cp "$W/manifest.bak" "$MF"   # 还原，别把变异留给下一次
fi

echo
echo "== 结果：$PASS 过 / $FAIL 败 =="
[ "$FAIL" -eq 0 ] || exit 1
