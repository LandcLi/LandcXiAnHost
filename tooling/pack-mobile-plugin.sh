#!/usr/bin/env bash
# 打一个「移动端装得进去」的插件包：Android .so + manifest.json → zip。
#
# 跑法：bash tooling/pack-mobile-plugin.sh [--abi arm64-v8a] [--out 路径]
#
# 为什么要它：`host-mobile` 的安装链路（zip → 解压 → 校验 → 授权 → dlopen）
# 一直只有桌面那份 zip 可用，而桌面 zip 里是 `note_plugin.dll` —— 平台键是
# `win32`，拿到 Android 上第一步就被 `manifest.binary 没有 android` 拒掉。
# 于是「真机上装一个插件」这件事从来没有过可操作的输入。
#
# 这个包只做证据用：id / 平台 / 权限都写死成 `minimal-plugin` 的实际情况，
# 不从别处读。要装真插件（LandcNote）那是另一件事，它得先有 Android 产物。
#
# 口径：打得出 ≠ 装得上。`dlopen` 一个写在应用数据目录里的 .so 在 Android 10+
# 可能被命名空间/SELinux 拒掉（D070 说的就是这个），所以本脚本**不承诺**它能在
# 真机上加载 —— 那是 DEVICE-TEST-REQUEST.md 要问设备的事。
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
ABI="arm64-v8a"
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --abi) ABI="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    *) echo "未知参数：$1" >&2; exit 2 ;;
  esac
done

case "$ABI" in
  arm64-v8a) ELF_MACHINE=183 ;;   # EM_AARCH64 = 183
  x86_64)    ELF_MACHINE=62  ;;   # EM_X86_64  = 62
  *) echo "不认识的 ABI：$ABI（只支持 arm64-v8a / x86_64）" >&2; exit 2 ;;
esac

OUT="${OUT:-$REPO/out/landc.minimal-android-$ABI.zip}"

if [ -n "${LANDC_TOOLCHAIN_ENV:-}" ] && [ -f "$LANDC_TOOLCHAIN_ENV" ]; then
  set +u
  # shellcheck disable=SC1090
  . "$LANDC_TOOLCHAIN_ENV" >/dev/null 2>&1 || true
  set -u
fi

echo "== 1/3 交叉编译（$ABI） =="
# 复用另一支脚本：它自己会断言 19 + 3 个导出符号齐。
# 少一个符号时它会 exit 1，这里跟着失败 —— 别在这里写第二份符号清单。
ABIS="$ABI" bash "$REPO/tooling/build-android-libs.sh"

SO="$REPO/host-mobile/app/android/app/src/main/jniLibs/$ABI/libminimal_plugin.so"
[ -f "$SO" ] || { echo "编完却找不到 $SO" >&2; exit 1; }

echo "== 2/3 打 zip =="
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO/rust/minimal-plugin/Cargo.toml" | head -1)"
[ -n "$VERSION" ] || { echo "读不到 minimal-plugin 的版本" >&2; exit 1; }

SO="$SO" OUT="$OUT" VERSION="$VERSION" python - <<'PY'
import json, os, zipfile

so = os.environ["SO"]
out = os.environ["OUT"]
version = os.environ["VERSION"]

# 与 `host-mobile/app/lib/main.dart::_defaultManifest` 同形：平台键必须是 Rust
# `current_platform()` 认的那几个（android / ios / darwin / win32 / linux），
# 写成 `android-arm64` 那种会被直接拒。
manifest = {
    "id": "landc.demo-echo",
    "name": "Demo Echo (Android)",
    "version": version,
    "platforms": ["android"],
    "entry": "libminimal_plugin.so",
    "binary": {"android": "libminimal_plugin.so"},
    "permissions": {"fs": ["own"], "ui": ["statusBar"]},
}

os.makedirs(os.path.dirname(out) or ".", exist_ok=True)

# 时间戳**固定**：zip 默认写「现在」，于是同样的输入每次 sha256 都不同 ——
# 而这一份包的 sha 要写进真机执行单里当基线，变了就得追一遍「是不是内容变了」。
# 固定成 1980-01-01（zip 能表示的最小值）之后，sha 只随内容变。
FIXED = (1980, 1, 1, 0, 0, 0)


def put(z: zipfile.ZipFile, name: str, data: bytes) -> None:
    info = zipfile.ZipInfo(name, date_time=FIXED)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    z.writestr(info, data)


# 两个条目都放根。install 会剥「唯一共同顶层目录」，根下平铺时前缀为空，
# 解到 `<root>/<id>/manifest.json` 与 `<root>/<id>/libminimal_plugin.so`。
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    put(z, "manifest.json", json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8"))
    put(z, "libminimal_plugin.so", open(so, "rb").read())
print(f"  写出 {out}")
PY

echo "== 3/3 重新打开自检 =="
OUT="$OUT" ELF_MACHINE="$ELF_MACHINE" VERSION="$VERSION" python - <<'PY'
import json, os, sys, zipfile

out = os.environ["OUT"]
want_machine = int(os.environ["ELF_MACHINE"])
version = os.environ["VERSION"]

z = zipfile.ZipFile(out)
names = sorted(z.namelist())
bad = []

if names != ["libminimal_plugin.so", "manifest.json"]:
    bad.append(f"条目集合不对：{names}")

m = json.loads(z.read("manifest.json").decode("utf-8"))
if m.get("binary", {}).get("android") != "libminimal_plugin.so":
    bad.append(f"manifest.binary.android = {m.get('binary', {}).get('android')!r}，不是 libminimal_plugin.so")
if "android" not in m.get("platforms", []):
    bad.append("manifest.platforms 里没有 android")
if m.get("version") != version:
    bad.append(f"manifest.version = {m.get('version')!r}，与 Cargo.toml 的 {version!r} 不一致")

# ELF 头：e_ident[0..4] = \x7fELF，e_machine 在偏移 18（小端 u16）。
so = z.read("libminimal_plugin.so")
if so[:4] != b"\x7fELF":
    bad.append("二进制不是 ELF")
else:
    machine = int.from_bytes(so[18:20], "little")
    if machine != want_machine:
        bad.append(f"ELF e_machine = {machine}，期望 {want_machine}（架构不对，装上也 dlopen 不了）")

# 三个导出符号必须真的在里面。字符串搜索不是「符号表断言」，
# 但导出名是符号表的一部分、且 Rust 不会把它们编成别的东西 ——
# 这一条挡的是「拿了个空的或错的 .so 塞进去」。
for sym in (b"plugin_init_v3", b"plugin_invoke", b"plugin_dispose"):
    if sym not in so:
        bad.append(f"二进制里没有 {sym.decode()}")

if bad:
    print("自检失败：", *bad, sep="\n  ", file=sys.stderr)
    sys.exit(1)

import hashlib
data = open(out, "rb").read()
print(f"  {len(data)} bytes  sha256 {hashlib.sha256(data).hexdigest()}")
print(f"  libminimal_plugin.so  {len(so)} bytes（ELF machine {int.from_bytes(so[18:20], 'little')}）")
print("  条目、manifest、架构、导出符号都对。")
PY

echo "完成。仍未验：真机上装得上、dlopen 得了（那是设备侧的事）。"
