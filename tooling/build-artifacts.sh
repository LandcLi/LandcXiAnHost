#!/usr/bin/env bash
# 一条命令出两种产物（插件包 + 插件自己的应用）—— **不是第二份实现**，只是把「本仓 + LandcNote 这个插件」
# 交给契约仓的通用构建器（D119）。
#
#   bash tooling/build-artifacts.sh [输出目录] [--release]
#
# ## 为什么这个文件还在
#
# `tooling/check-desktop-host.sh` 与 `host-tauri/README.md` 都调这个路径，而且用的是
# 旧的参数约定（第一个位置参数是**输出目录**）。删掉会让它们同时失效；
# 把构建逻辑留在这里，又变成了「同一类规则两个实现」。所以它只做一次转交，
# 外加把参数翻译成通用版约定的那点活。
#
# ## 旧约定 → 新约定
#
#   旧：build-artifacts.sh <输出目录> [--release]
#   新：LandcClientFrame/tooling/build-artifacts.sh <插件目录> --out <输出目录> --host <本仓>
#
# 产物名也变了：插件包从 `landc.note.zip` 变成 `<manifest.id>-<version>.zip`
# （`landc.note-0.1.0.zip`）。版本进文件名不是装饰 —— 旧名字让「装着 0.1.0 还是 0.2.0」
# 只能靠看包内容才知道。
#
# ## 它仍然守着的那个口径
#
# 这条命令只负责把两份产物**做出来**并各自真跑一次（D152：没有第三种形态）；
# 只有一处，在 `tooling/equiv-note-plugin.sh`。混进来会让「构建」和「等价」互相掩护。

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
HOST="$(cd "$HERE/.." && pwd)"
FRAME="${LANDCFRAME:-$HOST/../LandcClientFrame}"
NOTE="${LANDCNOTE_REPO:-$HOST/../LandcNote}"

if [ ! -f "$FRAME/tooling/build-artifacts.sh" ]; then
  echo "找不到契约仓的通用构建器：$FRAME/tooling/build-artifacts.sh" >&2
  echo "  构建规则在 LandcClientFrame（D119「每类规则只允许一个实现」）。" >&2
  echo "  用 LANDCFRAME 指定它的位置。" >&2
  exit 2
fi
if [ ! -d "$NOTE" ]; then
  echo "找不到 LandcNote 仓：$NOTE（可用 LANDCNOTE_REPO 指定）" >&2
  exit 2
fi

OUTPOS=""
PROFILE_ARGS=()
for arg in "$@"; do
  case "$arg" in
    --release) PROFILE_ARGS+=(--release) ;;
    -*) echo "未知参数：$arg（这个转发层只认 [输出目录] [--release]）" >&2; exit 2 ;;
    *) OUTPOS="$arg" ;;
  esac
done

CMD=(bash "$FRAME/tooling/build-artifacts.sh" "$NOTE/rust/note-plugin" --host "$HOST")
[ -n "$OUTPOS" ] && CMD+=(--out "$OUTPOS")
exec "${CMD[@]}" "${PROFILE_ARGS[@]}"
