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

# --- 先定位 flutter，再从它推 FLUTTER_ROOT，最后用**它自带的 dart** -----------
# 顺序不能反。这一步原来直接看 FLUTTER_ROOT：CI 上只传了 `FLUTTER=flutter`，
# 于是 FLUTTER_ROOT 为空、DART 回落到 PATH 里的 `dart`——而 windows runner 预装
# 了一份新版 Dart。后果在 2026-12-08 现形：`dart test` 的 reporter 换了格式
# （`🎉 41 tests passed.`），脚本的断言数正则抓不到数字，41 条**全过却 exit 1**，
# 而且用的根本不是本机那版（可复现性也没了）。
FLUTTER="${FLUTTER:-}"
if [ -z "$FLUTTER" ] && [ -n "${FLUTTER_ROOT:-}" ]; then
  if [ -x "$FLUTTER_ROOT/bin/flutter.bat" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter.bat"
  elif [ -x "$FLUTTER_ROOT/bin/flutter" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter"
  fi
fi
if [ -z "$FLUTTER" ]; then
  FLUTTER="$(command -v flutter || true)"
fi
# 裸名（PATH 里的 `flutter`）先解析成真实路径，否则算不出根目录。
if [ -n "$FLUTTER" ] && [ ! -e "$FLUTTER" ]; then
  FLUTTER="$(command -v "$FLUTTER" || true)"
fi
# Windows 上优先用同目录的 .bat：`command -v flutter` 常返回无扩展名的 sh 版，
# 它在部分 git bash 里会走错分支（本机脚本一直用 flutter.bat）。
if [ -n "$FLUTTER" ] && [ -f "$FLUTTER.bat" ]; then
  FLUTTER="$FLUTTER.bat"
fi
# FLUTTER_ROOT 没设就从 flutter 的位置推：<root>/bin/flutter[.bat] → <root>
if [ -z "${FLUTTER_ROOT:-}" ] && [ -n "$FLUTTER" ]; then
  FLUTTER_ROOT="$(cd "$(dirname "$FLUTTER")/.." 2>/dev/null && pwd)" || FLUTTER_ROOT=""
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

echo "== 1/4 Rust 核心：编译 + 闭环测试（真 cdylib） =="
(cd "$REPO/rust" && cargo build && cargo test)

echo "== 2/4 Dart 依赖 =="
(cd "$REPO/host-mobile/runtime" && "$DART" pub get)

# 断言数要与脚本里写的一致（理由同 check-desktop-host.sh：没人对数字，
# 就没人发现那套断言压根没跑）。加/删断言时把 EXPECT_DART 一起改。
#
# **两种输出格式都要认**：旧 reporter 给 `+41: All tests passed!`，新 reporter
# 给 `🎉 41 tests passed.`。只认一种的代价是「41 条全过却 exit 1」——
# 2026-12-08 CI 上真的发生了，而且报错只说「实际 」，看不出是格式问题。
# **函数必须永远返回 0。** `set -o pipefail` 下，若第一个 grep 没命中（换了
# reporter 格式），整条 pipeline 返回 1 → 函数返回 1 → 而
# `GOT="$(count_tests ...)"` 这个**赋值语句**在 `set -e` 下会当场静默退出。
# 2026-12-08 CI 上「41 tests passed + exit 1 + 一行报错都没有」就是它：
# 下面那个 fallback 分支永远走不到，因为函数在第一步就炸了。
# 把「抓不到」交给调用方判断，函数只负责给出可能为空的字符串。
count_tests() {
  { printf '%s' "$1" | grep -oE '\+[0-9]+: All tests passed' | grep -oE '[0-9]+' | tail -1; } || true
}

# 实际在用的 dart 版本必须打出来：这次故障的第一个盲点就是「没人知道
# 用的是哪一版 dart」，而输出格式、语言版本都跟着它变。
echo "dart: $("$DART" --version 2>&1 | head -1)"

echo "== 3/4 Dart 当宿主：41 条断言 =="
# 权限闸门 / 安装 / 生命周期 / 用户授权 / 撤销即停实例 / 依赖保护 /
# 重启重开 / 数据目录 / 卸载正在跑的那个 / 升级正在跑的那个 / fs 与 kv 落在核心里 /
# core.* 由核心回答 / 回复形状归一（信封）
# 同 check-desktop-host.sh：输出收进变量，不落临时文件（安全删除钩子会拒绝 rm）
#
# `set +e` 包住赋值是必须的：`set -e` 下 `OUT="$(...)"` 一旦失败，脚本**当场退出**，
# 后面的 `RC=$?` 永远读到 0，而且失败输出一行都不会打印 —— CI 里只剩一个 exit code。
set +e
OUT="$(cd "$REPO/host-mobile/runtime" && "$DART" test 2>&1)"
RC=$?
set -e
printf '%s\n' "$OUT"
[ "$RC" -eq 0 ] || exit "$RC"
EXPECT_DART=41
GOT_DART="$(count_tests "$OUT")"
if [ -z "$GOT_DART" ]; then
  # 新 reporter 的收尾：`🎉 41 tests passed.`
  GOT_DART="$({ printf '%s' "$OUT" | grep -oE '[0-9]+ tests passed' | grep -oE '[0-9]+' | tail -1; } || true)"
fi
if [ "$GOT_DART" != "$EXPECT_DART" ]; then
  echo "Dart 断言数与预期不一致：实际 '${GOT_DART}'，脚本里写的是 $EXPECT_DART" >&2
  echo "（抓不到数字通常是 dart test 的输出格式变了：看上面的 dart 版本与下面五行输出）" >&2
  printf '%s\n' "$OUT" | tail -5 >&2
  exit 1
fi

echo "== 4/4 Flutter 壳：18 条（壳流程 + demoHostCall） =="
# 这一步原来不存在：壳里的纯函数测试（host_call 不许对没实现的方法回成功）
# 只有人手跑 `flutter test` 才会跑到。写了不跑等于没写。
if [ -z "$FLUTTER" ]; then
  echo "找不到 flutter（设 FLUTTER 或 FLUTTER_ROOT）：壳测试无法运行" >&2
  exit 1
fi
set +e
OUT2="$(cd "$REPO/host-mobile/app" && "$FLUTTER" test 2>&1)"
RC2=$?
set -e
printf '%s\n' "$OUT2"
[ "$RC2" -eq 0 ] || exit "$RC2"
EXPECT_FLUTTER=18
GOT_FLUTTER="$(count_tests "$OUT2")"
if [ -z "$GOT_FLUTTER" ]; then
  GOT_FLUTTER="$({ printf '%s' "$OUT2" | grep -oE '[0-9]+ tests passed' | grep -oE '[0-9]+' | tail -1; } || true)"
fi
if [ "$GOT_FLUTTER" != "$EXPECT_FLUTTER" ]; then
  echo "Flutter 断言数与预期不一致：实际 '${GOT_FLUTTER}'，脚本里写的是 $EXPECT_FLUTTER" >&2
  printf '%s\n' "$OUT2" | tail -5 >&2
  exit 1
fi

echo "全部通过。注意口径：这是 Windows 上的 Dart VM / Flutter 测试，不是 Android 设备。"
