#!/usr/bin/env bash
# 一条命令验「移动宿主闭环」：Rust 核心 + C ABI 门面 + Dart 宿主。
#
# 跑法：bash tooling/check-mobile-host.sh
#
# 它不碰 Gradle、不连设备。验的是 D070/D073 留下的那个问题：
#   Flutter 宿主的 Dart 侧能不能把 ABI v3 跑通（含 host_call 反向调用），
#   以及权限闸门是不是在 handler 之前就把不该放的拦住了。
# Android 上的 dlopen 仍是未验项 —— 别把这个脚本的绿当成「移动端能跑」。
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"

# 工具链：本地约定从 Z:\software\conding\tools 取；没 source 就靠 PATH。
if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  # 工具链脚本会用 $1，在 set -u 下会炸；source 前后临时关掉
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

DART="${DART:-}"
if [ -z "$DART" ]; then
  if [ -n "${FLUTTER_ROOT:-}" ] && [ -x "$FLUTTER_ROOT/bin/cache/dart-sdk/bin/dart.exe" ]; then
    DART="$FLUTTER_ROOT/bin/cache/dart-sdk/bin/dart.exe"
  elif [ -n "${FLUTTER_ROOT:-}" ] && [ -x "$FLUTTER_ROOT/bin/cache/dart-sdk/bin/dart" ]; then
    DART="$FLUTTER_ROOT/bin/cache/dart-sdk/bin/dart"
  else
    DART="dart"
  fi
fi

echo "== 1/3 Rust 核心：编译 + 闭环测试（真 cdylib） =="
(cd "$REPO/rust" && cargo build && cargo test)

echo "== 2/3 Dart 依赖 =="
(cd "$REPO/host-mobile/runtime" && "$DART" pub get)

echo "== 3/3 Dart 当宿主：32 条断言（权限闸门 + 安装 + 生命周期 + 用户授权 + 撤销即停实例 + 依赖保护 + 重启重开 + 数据目录） =="
(cd "$REPO/host-mobile/runtime" && "$DART" test)

echo "全部通过。注意口径：这是 Windows 上的 Dart VM，不是 Android 设备。"
