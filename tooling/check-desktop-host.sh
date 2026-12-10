#!/usr/bin/env bash
# 一条命令验「桌面宿主闭环」：Rust 核心测试 + 桌面无头自测（--e2e）。
#
# 跑法：bash tooling/check-desktop-host.sh
#
# 它不建窗口、不弹框、不连网。验的是「桌面那一层真的能装上、授权、跑起来」：
# 安装（zip → 目录）→ 授权闸门拦住未加载 → 同意后加载 → echo/ping →
# host_call 反向链路 + 闸门正反两向 → kv 落盘与读回 → core.* 由核心回答 → 升级变宽权限后旧授权不顶用
# → 依赖保护拒绝卸载 → 强制卸载 → 记录清掉。
#
# 为什么写成无头：`--e2e` 原来挂在 Tauri 的 setup 里，而窗口由 Builder 先建 ——
# 非交互会话里 WebView2 建不出来，进程卡在建窗口那一步，自测一条都走不到
# （实测 90 秒超时、日志只有一行 WebView2 错误）。判据：**自测不能依赖它要测的
# 东西之外的运行时**。
#
# 口径：这不证明界面能用（前端产物没构建），也不证明 Tauri 窗口里能跑。
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"

if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

echo "== 1/8 判定入口唯一性 + Rust 核心全量测试（含 path 沙箱边界） =="
# 宿主里直接调 `perm::check` = 那一处绕过了票，而且**静默**（没报错、没日志，
# 只有带票的调用方拿到全权）。D095 就是这么过来的：交界写在测试文件里，
# 生产只调 check，三条判据全绿。检查器自己也有 `--selftest`（注回旧写法必须红）。
python "$REPO/tooling/check-single-gate.py" --selftest
python "$REPO/tooling/check-single-gate.py"

# **必须先 build，不能只 test。** `cargo test` 只构建测试跑得到的 artifacts，
# 而 `minimal-plugin` 是 `crate-type = ["cdylib"]` —— 它不属于任何 test target
# 的依赖，所以 `cargo test --workspace` **不会产出** minimal_plugin.dll。
# install.rs 与第 4 步的 e2e 都拿它当夹具，于是干净机器上必红：
#   读不到夹具 ".../target/debug/minimal_plugin.dll"（先 cargo build）
# 本机之所以一直绿，是 target/ 里留着上一次 build 的旧 dll —— 正是 D058
# 「旧二进制替新源码作证」的同一形状，2026-12-08 被 CI 的干净 runner 抓出来。
(cd "$REPO/rust" && cargo build --workspace && cargo test --workspace)

# **必须先构建。** 这一段原来是「找到 exe 就直接跑」，于是改完源码跑脚本，
# 跑的是上一次留下的二进制，输出照样 26/26 全绿 —— 与 D058「变异后仍在测
# 变异体」是同一个错误：验证动作和被测对象不是同一份。构建失败就结束，
# 不给「旧二进制替新源码作证」留口子；也不提供 --no-build 这种开关。
echo "== 2/8 前端产物 + 桌面壳单测（弹框文案这类纯函数） =="
# 为什么要先建前端：`tauri::generate_context!()` 在**编译期**读 tauri.conf.json 的
# frontendDist（`../dist`），目录不存在就直接
#   error: The `frontendDist` configuration is set to "../dist" but this path doesn't exist
# 而 dist/ 是 .gitignore 的构建产物 ⇒ 干净 checkout（含 CI）上没有它，
# `cargo test` 与 `cargo build` 都断在这里。本机一直绿是因为工作区恰好留着一份
# —— 与 cdylib 夹具同一个坑（2026-12-08 CI 第五层）。
#
# 两个细节：
# - 用 `npm` 不用 `pnpm`：本机根本没有 pnpm，tauri.conf 的 beforeBuildCommand
#   原先却写 `pnpm build`（已一并改成 `npm run build`）。lock 文件已入库锁版本。
# - 旧产物先挪进 target/ 再建：本机 Z: 盘的空目录删除会被安全策略 fail-closed
#   拒绝，而 vite 的 emptyOutDir 正好要去删 dist 里的文件。CI 上 dist 不存在，
#   这步不触发；target/ 本来就是 gitignore + cargo clean 会带走的。
if [ -d "$REPO/host-tauri/dist" ]; then
  mkdir -p "$REPO/target/dist-prev"
  mv "$REPO/host-tauri/dist" "$REPO/target/dist-prev/dist-$(date +%s)"
fi
(cd "$REPO/host-tauri" && npm install --no-audit --no-fund && npm run build)

# 壳里那些「要 AppHandle 才能跑」的逻辑一律抽成纯函数再测（uninstall_prompt 是第一个）。
# 这一步曾经不存在：`cargo test --workspace` 只覆盖 rust/ 下的 crate，
# host-tauri/src-tauri 是独立 crate（不在 workspace 里），它的单测没人跑 ——
# 写了等于没写。
(cd "$REPO/host-tauri/src-tauri" && cargo test)

echo "== 3/8 构建桌面二进制 =="
(cd "$REPO/host-tauri/src-tauri" && cargo build)

echo "== 4/8 桌面无头自测：50 条断言 =="
# 夹具二进制由 e2e 自己从 rust/target/debug 取（XIANHOST_FIXTURE_DLL 可覆盖），
# 不依赖仓库里的 plugins/ —— 那个目录在 24e4928 里被删掉了（宿主仓库不承载插件源码）。
BIN="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host.exe"
[ -x "$BIN" ] || BIN="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host"
if [ ! -x "$BIN" ]; then
  echo "刚构建完却找不到二进制：$BIN" >&2
  exit 1
fi
echo "被测二进制：$BIN（$(ls -l --time-style=+%Y-%m-%dT%H:%M "$BIN" | awk '{print $6, $5" B"}')）"
# e2e 默认按相对路径找夹具，所以从 src-tauri 目录跑
# 输出先收进变量再打印：**不用临时文件** —— 这台机器的安全删除钩子会拒绝
# `rm` 带盘符的临时路径（`SAFE_DELETE_INVALID_PATH`），trap 清理会变成噪声。
OUT="$(cd "$REPO/host-tauri/src-tauri" && "$BIN" --e2e 2>&1)"
RC=$?
printf '%s\n' "$OUT"
[ "$RC" -eq 0 ] || exit "$RC"

# **断言数要与脚本里写的一致。** 这条防的是「加了 5 条断言，README 和脚本里
# 还写着 41」—— 历史上这里就出过 12/12 对上 0/45 的事：数字没人对，就没人
# 发现那套断言压根没跑。改断言数时下面这行必须一起改，忘了就红。
EXPECT="50/50"
GOT="$(printf '%s' "$OUT" | grep -oE '[0-9]+/[0-9]+ 通过' | tail -1)"
if [ "$GOT" != "$EXPECT 通过" ]; then
  echo "断言数与预期不一致：实际 \"$GOT\"，脚本里写的是 \"$EXPECT\"" >&2
  echo "—— 加/删了断言就把它改掉，并且顺手核对 host-tauri/README.md 里的数字。" >&2
  exit 1
fi

echo "== 5/8 窗口级验证（真窗口 + DevTools 读 DOM，可选） =="
# 前面四步都是**无头**的：`--e2e` 不建窗，所以「界面上真的画出来了」不在其中。
# 这一步补那一半：起真窗口 → 走用户的路（详情 → 同意 → 切面板 tab）→ 读 DOM。
#
# 默认不跑，两个原因：它要一个**能渲染的桌面**（CI 的会话里 WebView2 建不出来），
# 而且要往真实的 `%APPDATA%\landc.xian.host` 里装插件（有备份与还原）。
# 本机验证时：LANDC_WINDOW_VERIFY=1 bash tooling/check-desktop-host.sh
if [ "${LANDC_WINDOW_VERIFY:-0}" = "1" ]; then
  if ! command -v node >/dev/null 2>&1; then
    echo "设了 LANDC_WINDOW_VERIFY=1，但找不到 node" >&2
    exit 1
  fi
  node "$REPO/tooling/window-verify.mjs"
  # 窗口级的判定在它自己里面（24 条断言 + 两个变异）；这里只看退出码。
  echo "窗口级验证通过。它验的是「面板真的画在窗口里」，仍不含移动端。"
else
  echo "跳过（未设 LANDC_WINDOW_VERIFY=1）：这一步需要能渲染的桌面。"
fi

echo "== 6/8 三种产物：一条命令出三份 + 同一组判据比四种入口（可选） =="
# 这步要 LandcNote 仓在同一层目录（跨仓），所以默认不跑。
# 本机验证时：LANDC_ARTIFACTS=1 bash tooling/check-desktop-host.sh
if [ "${LANDC_ARTIFACTS:-0}" = "1" ]; then
  if [ ! -d "$REPO/../LandcNote" ]; then
    echo "设了 LANDC_ARTIFACTS=1，但找不到 $REPO/../LandcNote" >&2
    exit 1
  fi
  bash "$REPO/tooling/build-artifacts.sh" "${TMPDIR:-/tmp}/landc-artifacts" || exit 1
  bash "$REPO/tooling/equiv-note-plugin.sh" || exit 1
else
  echo "跳过（未设 LANDC_ARTIFACTS=1）：这步要 LandcNote 仓在同一层目录。"
fi

echo "== 7/8 身份解析：真 ed25519 / @文件 / 撤销表（兄弟仓在就跑） =="
# 要 `LandcNote` 的 `ticket-issue`（签发在控制平面，宿主不自己造第二把钥匙），
# 跨仓所以默认「兄弟仓在就跑、不在就跳过」。关掉：LANDC_IDENTITY=0。
if [ "${LANDC_IDENTITY:-1}" = "0" ]; then
  echo "跳过（LANDC_IDENTITY=0）"
elif [ ! -d "$REPO/../LandcNote" ]; then
  echo "跳过（找不到 $REPO/../LandcNote）"
else
  bash "$REPO/tooling/check-identity-cli.sh" || exit 1
fi

echo "== 8/8 票一致性：同一张票，CLI 与插件同结论（兄弟仓在就跑） =="
# 守 D104 的尾巴：三张表（CLI `requirements()` / 插件 `manifest.requires` /
# 宿主 `action_of`）此前只靠人逐条对，`05-protocol-v1.md` 待复核第 4 条写着
# 「仍没有自动比对」。这一步**不比表，比行为**：同一张票喂两条路径，结论必须一样。
# 两种变异（把写换成别的资源 / 换成读）各自必须让它分叉，否则判据无效。
# 关掉：LANDC_TICKET_PARITY=0。
if [ "${LANDC_TICKET_PARITY:-1}" = "0" ]; then
  echo "跳过（LANDC_TICKET_PARITY=0）"
elif [ ! -d "$REPO/../LandcNote" ]; then
  echo "跳过（找不到 $REPO/../LandcNote）"
else
  bash "$REPO/tooling/check-ticket-parity.sh" || exit 1
fi

echo
echo "全部通过。注意口径：无头自测 ≠ 界面可用（窗口那一半见第 5 步）；"
echo "三种产物的**行为**等价见第 6 步（默认跳过，要 LANDC_ARTIFACTS=1）；"
echo "身份解析见第 7 步（兄弟仓在就跑）；票在两条路径上的口径见第 8 步。"
