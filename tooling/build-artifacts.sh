#!/usr/bin/env bash
# 一条命令出三种产物（阶跃 4 出口条件二的字面要求）。
#
#   bash tooling/build-artifacts.sh [输出目录]
#
# 产物：
#   ① landc.note.zip                  插件包（宿主 dlopen 的 dll + manifest + 面板页）
#   ② landc-xian-host-embedded(.exe)  独立桌面程序（宿主 + 这一个插件，代码链接在 exe 里）
#   ③ landc-note-standalone(.exe)     独立程序 + 模块导出（rlib 编进普通 exe，
#                                      既走 C ABI 也走 Rust API）
#
# 为什么这条命令在**宿主**仓：② 需要一个宿主，「宿主 + 一个插件」这个组合的
# 归属只能是宿主仓。插件仓不该知道宿主怎么构建 —— 反过来也一样。
#
# 它只做构建，不做断言。三种产物**行为等价**的判据在
# `tooling/equiv-note-plugin.sh`（三种形态各交一份步骤流，喂同一个文件）。

set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NOTE="${LANDCNOTE_REPO:-$ROOT/../LandcNote}"
OUT="${1:-$ROOT/out/artifacts}"

if [ ! -d "$NOTE" ]; then
  echo "找不到 LandcNote 仓：$NOTE（可用 LANDCNOTE_REPO 指定）" >&2
  exit 2
fi

# 工具链：cargo 不保证在 PATH 里（本机约定见 local-toolchain skill）
if ! command -v cargo >/dev/null 2>&1; then
  ENV_SH="$ROOT/../.workbuddy/skills/local-toolchain/scripts/toolchain-env.sh"
  [ -f "$ENV_SH" ] && . "$ENV_SH"
fi
command -v cargo >/dev/null 2>&1 || { echo "找不到 cargo" >&2; exit 2; }

mkdir -p "$OUT"
say() { printf '  %s\n' "$*"; }

# 选真实存在的那个路径。别用 `[ -x foo ] || FOO=foo.exe`：MSYS 的 test 会透明地
# 把 `foo` 匹配到 `foo.exe`，于是变量里留下的是**没有扩展名**的路径，
# 而清单/输出里就少个 .exe（文件在盘上叫 foo.exe，文档说它叫 foo）。
pick() {
  # **先试 .exe**：MSYS 的 `-f foo` 会透明地匹配到 `foo.exe`，先试无扩展名那条
  # 就永远拿到不存在的名字，而清单里就会写一个盘上不存在的文件名。
  if [ -f "$1.exe" ]; then printf '%s' "$1.exe"
  elif [ -f "$1" ]; then printf '%s' "$1"
  else printf '%s' "$1"; fi
}

echo "== ① 插件 zip =="
ZIP="$OUT/landc.note.zip"
bash "$NOTE/tooling/pack-plugin.sh" --out "$ZIP" || { echo "打包失败" >&2; exit 1; }
say "${ZIP##*/}  $(wc -c < "$ZIP" | tr -d ' ') B"

echo "== ② 独立桌面程序（宿主 + 插件，编译期内嵌） =="
( cd "$ROOT/host-tauri/src-tauri" && cargo build --offline --features embed-note ) || {
  echo "编 embed-note 版宿主失败" >&2; exit 1; }
HOSTBIN="$(pick "$ROOT/host-tauri/src-tauri/target/debug/landc-xian-host")"
[ -f "$HOSTBIN" ] || { echo "编完却找不到宿主产物：$HOSTBIN" >&2; exit 1; }
HOSTOUT="$OUT/${HOSTBIN##*/}"
cp "$HOSTBIN" "$HOSTOUT" || { echo "拷宿主失败" >&2; exit 1; }
say "${HOSTOUT##*/}  $(wc -c < "$HOSTOUT" | tr -d ' ') B"

echo "== ③ 独立程序 + 模块导出 =="
( cd "$NOTE/rust" && cargo build --offline -q -p note-plugin --example standalone ) || {
  echo "编 standalone 失败" >&2; exit 1; }
SABIN="$(pick "$NOTE/rust/target/debug/examples/standalone")"
[ -f "$SABIN" ] || { echo "编完却找不到独立程序：$SABIN" >&2; exit 1; }
SAOUT="$OUT/${SABIN##*/}"
cp "$SABIN" "$SAOUT" || { echo "拷独立程序失败" >&2; exit 1; }
say "${SAOUT##*/}  $(wc -c < "$SAOUT" | tr -d ' ') B"

# 清单一并落盘：拿到目录的人应当能知道这三份**分别是什么**，
# 而不是从文件名猜（`.exe` 有两份，含义完全不同）。
cat > "$OUT/ARTIFACTS.md" <<EOF
# 三种产物（$(date -u +%Y-%m-%dT%H:%M:%SZ)）

| 文件 | 是什么 | 怎么验 |
|---|---|---|
| \`landc.note.zip\` | 插件包：宿主 \`dlopen\` 的二进制 + manifest + 面板页 | 装进宿主（\`--e2e-installed\`） |
| \`${HOSTOUT##*/}\` | 独立桌面程序：宿主 + 这一个插件，插件代码**链接在 exe 里**（磁盘上不需要 dll） | \`--e2e-embedded\` |
| \`${SAOUT##*/}\` | 独立程序 + 模块导出：\`rlib\` 编进普通 exe，可走 C ABI 也可 \`use note_plugin::api::NoteApi\` | 直接运行，输出步骤流 |

三份**行为**等价的判据只有一处：\`LandcXiAnHost/tooling/equiv-note-plugin.sh\`。
本脚本只负责把三份产物做出来。
EOF
say "ARTIFACTS.md"

echo
echo "产物在：$OUT"
