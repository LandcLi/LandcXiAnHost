#!/usr/bin/env bash
# 验「带票启动」这条**真实**路径：真 ed25519 签名、`@文件`、撤销表。
#
# 跑法：bash tooling/check-identity-cli.sh
#
# 为什么需要它：`--ticket` 的判据此前只有单元测试，用的是**玩具验签器**
# （`signature == b"toy-signature"`）。真实路径上的三件事 —— hex 公钥解析、
# `@文件` 间接值、撤销表挂载 —— 只有在带票启动时才走到，而带票启动会开窗口，
# 非交互会话里建不出来。于是那三条长期没有证据。
#
# `landc-xian-host --check-identity` 把**同一段** `caller_from_args` 放到不开窗口的
# 地方跑，这个脚本负责断言结果。签发器借用 `LandcNote` 的 `ticket-issue`
# （签发在控制平面、验签在数据平面，这里不自己造第二把钥匙）。
#
# 口径：这验的是「身份解析」这一段。`authorize` 里票怎么收窄能力由
# `host-core` 的 tests 与 `host-tauri` 的 ticket_tests 验（那两条走真的
# `HostApi::call` / `mgr.invoke`）。两边合起来才是完整的一条链。
set -uo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
NOTE="${LANDCNOTE_REPO:-$REPO/../LandcNote}"

if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

PASS=0
FAIL=0
ok()   { PASS=$((PASS + 1)); echo "  ✅ $1"; }
bad()  { FAIL=$((FAIL + 1)); echo "  ❌ $1"; [ -n "${2:-}" ] && echo "     $2"; }

W="$(mktemp -d -t xianhost-identity-XXXXXX)"
# `/bin/rm` 而不是 `rm`：这个环境里 `rm` 是 safe-delete 包装（函数），它看到
# `C://...//Temp/xxx` 这种混合写法会 fail-closed 拒绝，临时目录就永远留着。
# 这里删的是**自己刚建的临时目录**，不经过回收站是对的。
trap '/bin/rm -rf "$W" 2>/dev/null || true' EXIT

echo "== 1/4 准备签发器与宿主 =="
ISS="${TICKET_ISSUE:-}"
if [ -z "$ISS" ]; then
  if [ ! -d "$NOTE" ]; then
    echo "找不到 $NOTE（用 LANDCNOTE_REPO 指定）。签发器不在本仓库：签发属于控制平面。" >&2
    exit 2
  fi
  ISS="$NOTE/rust/target/debug/ticket-issue"
  [ -x "$ISS" ] || ISS="$ISS.exe"
  if [ ! -x "$ISS" ]; then
    ( cd "$NOTE/rust" && cargo build --offline -q -p ticket-issue ) || {
      echo "编 ticket-issue 失败" >&2; exit 2; }
    ISS="$NOTE/rust/target/debug/ticket-issue"
    [ -x "$ISS" ] || ISS="$ISS.exe"
  fi
fi
HOST="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host"
[ -x "$HOST" ] || HOST="$HOST.exe"
if [ ! -x "$HOST" ]; then
  ( cd "$REPO/host-tauri/src-tauri" && cargo build --offline -q ) || {
    echo "编宿主失败" >&2; exit 2; }
  HOST="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host"
  [ -x "$HOST" ] || HOST="$HOST.exe"
fi

"$ISS" keygen --out "$W/key.txt" > "$W/pub.hex" 2>"$W/keygen.err" || {
  echo "keygen 失败" >&2; cat "$W/keygen.err" >&2; exit 2; }
PUB="$(tr -d '[:space:]' < "$W/pub.hex")"
# 一把**别人**的公钥：合法的 32 字节点（用签发器自己再生成一把，避免手搓字节）
"$ISS" keygen --out "$W/other.key" > "$W/other.hex" 2>/dev/null
OTHERPUB="$(tr -d '[:space:]' < "$W/other.hex")"

"$ISS" issue --key "$W/key.txt" --subject u-1 --cap "note:read" --ttl 3600 \
  --nonce n-good > "$W/good.tkt" || { echo "iss 坏票失败" >&2; exit 2; }
"$ISS" issue --key "$W/key.txt" --subject agent-1 --on-behalf-of u-9 \
  --cap "note:read,write" --ttl 3600 --nonce n-rev > "$W/rev.tkt" || exit 2
echo "  公钥 ${PUB:0:12}…  票 $(wc -c < "$W/good.tkt" | tr -d ' ') B"

# 断言小工具：把 JSON 里的字段读出来
jget() { python -c 'import json,sys;d=json.load(sys.stdin);print(eval("d"+sys.argv[1]))' "$1"; }

echo "== 2/4 正常票 / 不带票 =="
OUT="$("$HOST" --check-identity --ticket "@$W/good.tkt" --pubkey "$PUB" 2>/dev/null)"; RC=$?
[ $RC -eq 0 ] && ok "带真票启动：退出码 0" || bad "带真票启动退出码 $RC" "$OUT"
[ "$(printf '%s' "$OUT" | jget "['identity']")" = "ticket" ] \
  && ok "身份是 ticket（不是 system —— 那会是一次静默的全权）" \
  || bad "identity 不对" "$OUT"
[ "$(printf '%s' "$OUT" | jget "['subject']")" = "u-1" ] && ok "subject = u-1" || bad "subject 不对" "$OUT"
[ "$(printf '%s' "$OUT" | jget "['capabilities'][0]")" = "note:read" ] \
  && ok "能力 = note:read" || bad "能力不对" "$OUT"
[ "$(printf '%s' "$OUT" | jget "['revoked']")" = "None" ] \
  && ok "没给撤销表时 revoked = null（不是 False —— 「没查」和「没撤销」要区分）" \
  || bad "revoked 应当是 null" "$OUT"

OUT="$("$HOST" --check-identity 2>/dev/null)"; RC=$?
[ $RC -eq 0 ] && [ "$(printf '%s' "$OUT" | jget "['identity']")" = "system" ] \
  && ok "不带 --ticket 是本地系统身份（D017）" || bad "无票时身份不对" "$OUT"

# 归属与调用者是两个字段：agent 代表用户干活时 owner 是用户
OUT="$("$HOST" --check-identity --ticket "@$W/rev.tkt" --pubkey "$PUB" 2>/dev/null)"
[ "$(printf '%s' "$OUT" | jget "['subject']")" = "agent-1" ] \
  && [ "$(printf '%s' "$OUT" | jget "['owner']")" = "u-9" ] \
  && ok "subject=agent-1 但 owner=u-9（on_behalf_of 优先）" \
  || bad "归属/调用者搞混了" "$OUT"

echo "== 3/4 坏票与坏配置 =="
OUT="$("$HOST" --check-identity --ticket "@$W/good.tkt" --pubkey "$OTHERPUB" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && ok "换一把公钥 → 退出码非 0" || bad "错公钥竟然通过" "$OUT"
printf '%s' "$OUT" | grep -q "签名验证失败" \
  && ok "错公钥的拒因是「签名验证失败」" || bad "拒因没点名签名" "$OUT"

OUT="$("$HOST" --check-identity --ticket "abc.def" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && printf '%s' "$OUT" | grep -q "pubkey" \
  && ok "带票不给公钥 → 报缺 --pubkey" || bad "缺公钥没被拦住" "$OUT"

OUT="$("$HOST" --check-identity --ticket "@$W/missing.tkt" --pubkey "$PUB" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && ok "@文件 不存在 → 退出码非 0" || bad "读不到文件却通过" "$OUT"

# 改一个字节：payload 变了，签名就对不上（这条挡的是「验签被跳过」）
sed 's/^\(.\{20\}\)./\1X/' "$W/good.tkt" > "$W/bad.tkt"
OUT="$("$HOST" --check-identity --ticket "@$W/bad.tkt" --pubkey "$PUB" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && ok "票被改一个字节 → 验签失败" || bad "被改的票竟然通过" "$OUT"

echo "== 4/4 撤销表：真文件、变了立刻生效 =="
printf '# 撤销表\nn-rev\n' > "$W/revoked.txt"
OUT="$("$HOST" --check-identity --ticket "@$W/rev.tkt" --pubkey "$PUB" --revocations "$W/revoked.txt" 2>/dev/null)"
[ "$(printf '%s' "$OUT" | jget "['revoked']")" = "True" ] \
  && ok "表里有它的 nonce → revoked=true" || bad "撤销没生效" "$OUT"

printf '# 撤销表\nsomeone-else\n' > "$W/not-revoked.txt"
OUT="$("$HOST" --check-identity --ticket "@$W/rev.tkt" --pubkey "$PUB" --revocations "$W/not-revoked.txt" 2>/dev/null)"
[ "$(printf '%s' "$OUT" | jget "['revoked']")" = "False" ] \
  && ok "表里没有它 → revoked=false（正对照：否则「查不动」和「没撤销」看不出区别）" \
  || bad "正对照失败" "$OUT"

OUT="$("$HOST" --check-identity --ticket "@$W/rev.tkt" --pubkey "$PUB" --revocations "$W/nope.txt" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && printf '%s' "$OUT" | grep -q "撤销表" \
  && ok "撤销表路径写错 → 启动即失败且点名「撤销表」（fail-closed，不是「没撤销」）" \
  || bad "读不到撤销表却继续" "$OUT"

# `--revocations` 的值是**路径**，不套 `@文件` —— 套了会把文件名当内容读，
# 报「文件名、目录名或卷标语法不正确」，而那个症状与撤销毫无关系（踩过）。
OUT="$("$HOST" --check-identity --ticket "@$W/rev.tkt" --pubkey "$PUB" --revocations "@$W/revoked.txt" 2>/dev/null)"; RC=$?
[ $RC -ne 0 ] && printf '%s' "$OUT" | grep -q "卷标语法\|撤销表" \
  && ok "--revocations 写成 @文件 会明确失败（不静默当成路径）" \
  || bad "--revocations @文件 被当成了路径内容" "$OUT"

echo
echo "------------------------------"
echo "通过 $PASS 项，失败 $FAIL 项"
[ $FAIL -eq 0 ] || exit 1
echo "口径：这验「身份解析」（真 ed25519 / @文件 / 撤销表）。票怎么收窄能力由"
echo "      host-core tests 与 host-tauri ticket_tests 验（走真的 call/invoke）。"
