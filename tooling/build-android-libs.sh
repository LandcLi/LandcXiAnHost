#!/usr/bin/env bash
# 把 Rust 核心与最小插件交叉编译成 Android .so，放进 Flutter 的 jniLibs。
#
# 跑法：bash tooling/build-android-libs.sh
#       ABIS="arm64-v8a x86_64" bash tooling/build-android-libs.sh
#
# 产出：host-mobile/app/android/app/src/main/jniLibs/<abi>/
#         libxianhost_core.so   （19 个 xianhost_* 导出）
#         libminimal_plugin.so  （3 个 plugin_* 导出）
#
# 这一步只证明「编得出、符号在、架构对」。**不等于 Android 上能 dlopen** ——
# 那需要真机（D070 推翻条件 1）。
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
ABIS="${ABIS:-arm64-v8a}"
OUT="$REPO/host-mobile/app/android/app/src/main/jniLibs"

if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

NM="${NM:-}"

echo "== 交叉编译（$ABIS） =="
cd "$REPO/rust"
# cargo-ndk 每个 ABI 一个 -t；空格分隔的一串会被当成 cargo 子命令
NDK_ARGS=()
for abi in $ABIS; do NDK_ARGS+=(-t "$abi"); done
cargo ndk "${NDK_ARGS[@]}" -o "$OUT" build --release -p xianhost-core -p minimal-plugin

echo "== 断言导出面（少一个就是坏包） =="
if [ -z "$NM" ]; then
  if [ -n "${ANDROID_NDK_HOME:-}" ]; then
    NM="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/windows-x86_64/bin/llvm-nm.exe"
    [ -x "$NM" ] || NM="${ANDROID_NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-nm"
  fi
fi
if [ ! -x "$NM" ]; then
  echo "找不到 llvm-nm，跳过符号断言（用 NM=... 指定）" >&2
  exit 1
fi

for abi in $ABIS; do
  core="$OUT/$abi/libxianhost_core.so"
  plug="$OUT/$abi/libminimal_plugin.so"
  [ -f "$core" ] || { echo "缺 $core" >&2; exit 1; }
  [ -f "$plug" ] || { echo "缺 $plug" >&2; exit 1; }

  for sym in xianhost_runtime_new xianhost_runtime_free xianhost_load \
             xianhost_invoke xianhost_last_error xianhost_abi xianhost_unload \
             xianhost_set_manifest xianhost_gate xianhost_plugin_id \
             xianhost_install xianhost_list xianhost_uninstall xianhost_cleanup \
             xianhost_consent xianhost_grant xianhost_grants \
             xianhost_uninstall_force xianhost_load_installed; do
    "$NM" -D --defined-only "$core" | grep -q " T $sym$" \
      || { echo "[$abi] 核心缺导出 $sym" >&2; exit 1; }
  done
  for sym in plugin_init_v3 plugin_invoke plugin_dispose; do
    "$NM" -D --defined-only "$plug" | grep -q " T $sym$" \
      || { echo "[$abi] 插件缺导出 $sym" >&2; exit 1; }
  done
  echo "[$abi] 19 个核心导出 + 3 个插件导出齐"
done

echo "完成。注意口径：编得出 ≠ 设备上 dlopen 得了。"
