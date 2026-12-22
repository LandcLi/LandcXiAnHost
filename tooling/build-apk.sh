#!/usr/bin/env bash
# 一条命令出 APK：交叉编译 .so → Flutter 打包 → 断言包里真有货。
#
# 跑法：bash tooling/build-apk.sh
#       ABIS=arm64-v8a bash tooling/build-apk.sh     # 只出真机包（更快更小）
#       LOCAL_DISK_DIR='C:\xh-build' bash tooling/build-apk.sh
#
# 两个坑，这个脚本各用一段代码对付：
#
# 1. **网络盘上第二次构建必挂**（D060）。Gradle 9 把「task 隐式依赖」升级成错误，
#    而 Flutter 对 `\\?\UNC\` 路径生成的 depfile 会塌成盘根，Gradle 就以为
#    `:app:compileFlutterBuildDebug` 的输出是整个 Z:。解法不是改 gradle 配置，
#    是**复制到本地盘构建**，出包后删副本。
# 2. **出包成功不等于包里有货**（D061）。所以最后一步直接读 APK 的 zip 目录断言。
# 3. **壳的 UI 依赖兄弟仓 `LandcClientFrame/dart`**（D163，path 依赖）。复制到本地盘
#    时不能只拷本仓，否则 `../../../LandcClientFrame/dart` 在副本里解析不到 ——
#    副本按 `WORK/LandcXiAnHost` + `WORK/LandcClientFrame` 保持同级布局。
#
# 口径：这一步仍不能证明设备上 dlopen 成功 —— 那需要真机。
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
ABIS="${ABIS:-arm64-v8a x86_64}"
LOCAL_DISK_DIR="${LOCAL_DISK_DIR:-C:\\xianhost-build}"

if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

FLUTTER="${FLUTTER:-}"
if [ -z "$FLUTTER" ]; then
  if [ -n "${FLUTTER_ROOT:-}" ] && [ -x "$FLUTTER_ROOT/bin/flutter.bat" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter.bat"
  elif [ -n "${FLUTTER_ROOT:-}" ] && [ -x "$FLUTTER_ROOT/bin/flutter" ]; then
    FLUTTER="$FLUTTER_ROOT/bin/flutter"
  else
    FLUTTER="flutter"
  fi
fi

echo "== 1/3 交叉编译 =="
ABIS="$ABIS" LANDC_TOOLCHAIN_ENV="${LANDC_TOOLCHAIN_ENV:-}" bash "$REPO/tooling/build-android-libs.sh"

# ---------- 网络盘闸门 ----------
WIN_PWD="$(pwd -W 2>/dev/null || pwd)"
DRIVE="$(printf '%s' "$WIN_PWD" | cut -c1-3)"   # 形如 "Z:/"
ON_NETWORK=0
if net use 2>/dev/null | awk -v d="$(printf '%s' "$DRIVE" | tr -d '/')" \
    '{for (i=1;i<=NF;i++) if ($i==d && substr($(i+1),1,2)=="\\\\") f=1} END{exit(f?0:1)}'; then
  ON_NETWORK=1
fi

APK_REL="host-mobile/app/build/app/outputs/flutter-apk/app-debug.apk"

if [ "$ON_NETWORK" -eq 1 ]; then
  WORK="$LOCAL_DISK_DIR"
  # C:\xianhost-build → /c/xianhost-build
  WORK_U="$(printf '%s' "$WORK" | sed 's|\\|/|g; s|^\([A-Za-z]\):|/\L\1|')"
  SRC_W="$(cygpath -w "$REPO" 2>/dev/null || printf '%s' "$REPO" | sed 's|/|\\|g')"
  APP_WIN="$(printf '%s\\%s' "$WORK" 'LandcXiAnHost')"
  APP_U="$WORK_U/LandcXiAnHost"
  FRAME_WIN="$(printf '%s\\%s' "$WORK" 'LandcClientFrame')"
  SIBLING="$(dirname "$REPO")/LandcClientFrame"
  if [ ! -f "$SIBLING/dart/pubspec.yaml" ]; then
    echo "缺兄弟仓 $SIBLING（landc_kit_ui 的 path 依赖，D163）：先 clone LandcClientFrame 到本仓同级目录" >&2
    exit 1
  fi
  SIB_DART_W="$(cygpath -w "$SIBLING/dart" 2>/dev/null || printf '%s\\dart' "$(printf '%s' "$SIBLING" | sed 's|/|\\|g')")"

  cleanup() {
    # 构建成功/失败/被 Ctrl-C 都要删副本：否则 C 盘会被 5 GB 级的构建产物吃掉。
    cd "$WIN_PWD" 2>/dev/null || cd / 2>/dev/null || true
    [ -d "$WORK_U" ] || return 0
    # 刚构建完时 Gradle daemon 可能还攥着 .gradle 里的文件，多等几轮
    for _ in 1 2 3 4 5; do
      [ -d "$WORK_U" ] || break
      rm -rf "$WORK_U" 2>/dev/null || true
      [ -d "$WORK_U" ] && sleep 2
    done
    if [ -d "$WORK_U" ]; then
      powershell.exe -NoProfile -Command \
        "Remove-Item -LiteralPath '$(printf '%s' "$WORK" | sed "s/'/''/g")' -Recurse -Force -ErrorAction SilentlyContinue" \
        >/dev/null 2>&1 || true
    fi
    [ -d "$WORK_U" ] && echo "[警告] 临时构建目录没删净（有文件被占用？）：$WORK" >&2
  }
  trap cleanup EXIT INT TERM

  echo "== 2/3 打包（网络盘 → 复制到 $WORK 构建） =="
  rm -rf "$WORK_U" 2>/dev/null || true
  # MSYS2_ARG_CONV_EXCL：Git Bash 会把 `/E` 当路径转成 `E:/`，robocopy 报「无效参数 #3」
  MSYS2_ARG_CONV_EXCL='*' robocopy "$SRC_W" "$APP_WIN" /E /XD build .git .dart_tool \
    /NFL /NDL /NJH /NJS /NP >/dev/null || {
    rc=$?
    # robocopy: 0=无变化 1=有复制 2=多余项 3=1+2，都算成功
    [ "$rc" -le 3 ] || { echo "robocopy 失败 rc=$rc" >&2; exit 1; }
  }
  # 兄弟仓只需 dart/（landc_kit_ui 只依赖 flutter sdk）：与 LandcXiAnHost 同级放
  MSYS2_ARG_CONV_EXCL='*' robocopy "$SIB_DART_W" "$FRAME_WIN\\dart" /E \
    /NFL /NDL /NJH /NJS /NP >/dev/null || {
    rc=$?
    [ "$rc" -le 3 ] || { echo "robocopy LandcClientFrame/dart 失败 rc=$rc" >&2; exit 1; }
  }
  cd "$APP_U/host-mobile/app"
  "$FLUTTER" pub get
  "$FLUTTER" build apk --debug
  mkdir -p "$REPO/host-mobile/app/build/app/outputs/flutter-apk"
  cp "$APP_U/host-mobile/app/build/app/outputs/flutter-apk/app-debug.apk" "$REPO/$APK_REL"
  cd "$WIN_PWD"
else
  echo "== 2/3 打包（本地盘，直接构建） =="
  cd "$REPO/host-mobile/app"
  "$FLUTTER" build apk --debug
fi

echo "== 3/3 断言包里真有货 =="
APK="$REPO/$APK_REL"
[ -f "$APK" ] || { echo "没找到 $APK" >&2; exit 1; }

APK="$APK" ABIS="$ABIS" python - <<'PY'
import hashlib, os, sys, zipfile

apk = os.environ["APK"]
abis = os.environ["ABIS"].split()
z = zipfile.ZipFile(apk)
names = set(z.namelist())

missing = []
for abi in abis:
    for lib in ("libxianhost_core.so", "libminimal_plugin.so"):
        n = f"lib/{abi}/{lib}"
        if n not in names:
            missing.append(n)
if missing:
    print("APK 缺二进制:", *missing, sep="\n  ")
    sys.exit(1)

blob = z.read("assets/flutter_assets/kernel_blob.bin")
# 探针要在 kernel_blob（Dart 侧代码）里出现：字面量方法名与 lookup 名。
# 探针要跟着导出面走：每加一个绑定，就把它加进来 —— 否则「APK 断言通过」
# 只证明包里是某个旧版本。`xianhost_consent` / `xianhost_uninstall_force`
# 是这一轮新增的两个（授权与依赖保护），缺任一个说明打进包的是旧 Dart 代码。
for probe in (
    b"relay:fs.read",
    b"xianhost_gate",
    b"xianhost_install",
    b"xianhost_list",
    b"xianhost_consent",
    b"xianhost_uninstall_force",
    b"xianhost_load_installed",
):
    if probe not in blob:
        print(f"kernel_blob 里没有 {probe!r} —— 包里的不是这一版 Dart 代码")
        sys.exit(1)

data = open(apk, "rb").read()
print(f"APK {len(data)} bytes  sha256 {hashlib.sha256(data).hexdigest()}")
for abi in abis:
    n = f"lib/{abi}/libxianhost_core.so"
    print(f"  {n}  {z.getinfo(n).file_size} bytes")
print("包内二进制与 Dart 代码都在。")
PY

echo "完成。仍未验：真机上的 dlopen（插上设备才算）。"
