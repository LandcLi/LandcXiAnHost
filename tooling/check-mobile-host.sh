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

# Flutter 只在「跑壳的 widget 测试」那一步需要 —— 显式找，找不到就明确报错，
# 而不是静默跳过（跳过等于「那几条测试从没跑过」，正是这一步想杜绝的事）。
FLUTTER="${FLUTTER:-}"
if [ -z "$FLUTTER" ] && [ -n "${FLUTTER_ROOT:-}" ]; then
  if [ -x "$FLUTTER_ROOT/bin/flutter.bat" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter.bat"
  elif [ -x "$FLUTTER_ROOT/bin/flutter" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter"
  fi
fi

echo "== 1/4 Rust 核心：编译 + 闭环测试（真 cdylib） =="
(cd "$REPO/rust" && cargo build && cargo test)

echo "== 2/4 Dart 依赖 =="
(cd "$REPO/host-mobile/runtime" && "$DART" pub get)

echo "== 3/4 Dart 当宿主：41 条断言 =="
# 权限闸门 / 安装 / 生命周期 / 用户授权 / 撤销即停实例 / 依赖保护 /
# 重启重开 / 数据目录 / 卸载正在跑的那个 / 升级正在跑的那个 / fs 与 kv 落在核心里 /
# core.* 由核心回答 / 回复形状归一（信封）
# 同 check-desktop-host.sh：输出收进变量，不落临时文件（安全删除钩子会拒绝 rm）
OUT="$(cd "$REPO/host-mobile/runtime" && "$DART" test 2>&1)"
RC=$?
printf '%s\n' "$OUT"
[ "$RC" -eq 0 ] || exit "$RC"
# 断言数要与脚本里写的一致（理由同 check-desktop-host.sh：没人对数字，
# 就没人发现那套断言压根没跑）。加/删断言时把 EXPECT_DART 一起改。
EXPECT_DART=41
GOT_DART="$(printf '%s' "$OUT" | grep -oE '\+[0-9]+: All tests passed' | grep -oE '[0-9]+' | tail -1)"
if [ "$GOT_DART" != "$EXPECT_DART" ]; then
  echo "Dart 断言数与预期不一致：实际 $GOT_DART，脚本里写的是 $EXPECT_DART" >&2
  exit 1
fi

echo "== 4/4 Flutter 壳：demoHostCall 的 5 条 =="
# 这一步原来不存在：壳里的纯函数测试（host_call 不许对没实现的方法回成功）
# 只有人手跑 `flutter test` 才会跑到。写了不跑等于没写。
if [ -z "$FLUTTER" ]; then
  echo "找不到 flutter（设 FLUTTER 或 FLUTTER_ROOT）：壳测试无法运行" >&2
  exit 1
fi
OUT2="$(cd "$REPO/host-mobile/app" && "$FLUTTER" test 2>&1)"
RC2=$?
printf '%s\n' "$OUT2"
[ "$RC2" -eq 0 ] || exit "$RC2"
EXPECT_FLUTTER=5
GOT_FLUTTER="$(printf '%s' "$OUT2" | grep -oE '\+[0-9]+: All tests passed' | grep -oE '[0-9]+' | tail -1)"
if [ "$GOT_FLUTTER" != "$EXPECT_FLUTTER" ]; then
  echo "Flutter 断言数与预期不一致：实际 $GOT_FLUTTER，脚本里写的是 $EXPECT_FLUTTER" >&2
  exit 1
fi

echo "全部通过。注意口径：这是 Windows 上的 Dart VM / Flutter 测试，不是 Android 设备。"
