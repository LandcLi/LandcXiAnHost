#!/usr/bin/env bash
# 一条命令验「桌面宿主闭环」：Rust 核心测试 + 桌面无头自测（--e2e）。
#
# 跑法：bash tooling/check-desktop-host.sh
#
# 它不建窗口、不弹框、不连网。验的是「桌面那一层真的能装上、授权、跑起来」：
# 安装（zip → 目录）→ 授权闸门拦住未加载 → 同意后加载 → echo/ping →
# host_call 反向链路 + 闸门正反两向 → 依赖保护拒绝卸载 → 强制卸载 → 记录清掉。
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

echo "== 1/2 Rust 核心：全量测试（含 path 沙箱边界） =="
(cd "$REPO/rust" && cargo test --workspace)

echo "== 2/2 桌面无头自测：26 条断言 =="
# 夹具二进制由 e2e 自己从 rust/target/debug 取（XIANHOST_FIXTURE_DLL 可覆盖），
# 不依赖仓库里的 plugins/ —— 那个目录在 24e4928 里被删掉了（宿主仓库不承载插件源码）。
BIN="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host.exe"
[ -x "$BIN" ] || BIN="$REPO/host-tauri/src-tauri/target/debug/landc-xian-host"
if [ ! -x "$BIN" ]; then
  echo "先构建一次：cd host-tauri/src-tauri && cargo build" >&2
  exit 1
fi
# e2e 默认按相对路径找夹具，所以从 src-tauri 目录跑
(cd "$REPO/host-tauri/src-tauri" && "$BIN" --e2e)

echo "全部通过。注意口径：无头自测 ≠ 界面可用，也 ≠ 窗口里能跑。"
