#!/usr/bin/env bash
# 按 Flutter content-desc 定位并点击控件（自动两向滚动搜索）
# 用法：bash click_by_desc.sh "echo"
set -euo pipefail
ADB="/d/java/android/sdk/platform-tools/adb.exe"
S="192.168.0.101:40641"
DESC="${1:?需要控件描述}"

python3 - "$DESC" <<'PY'
import re, subprocess, sys, time
desc = sys.argv[1]
ADB = 'D:/java/android/sdk/platform-tools/adb.exe'
S = '192.168.0.101:40641'
TMP = 'D:/LandC/projects/tmp/ui_click.xml'

def adb(*args):
    return subprocess.run([ADB, '-s', S, *args], capture_output=True, text=True).stdout

def dump():
    adb('shell', 'uiautomator', 'dump', '/data/local/tmp/ui.xml')
    raw = adb('shell', 'cat', '/data/local/tmp/ui.xml')
    open(TMP, 'w', encoding='utf-8').write(raw)
    return raw

def find(raw):
    m = re.search(r'content-desc="' + re.escape(desc) + r'"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', raw)
    if m:
        x1,y1,x2,y2 = map(int, m.groups())
        return (x1+x2)//2, (y1+y2)//2
    return None

# 先收键盘
adb('shell', 'input', 'keyevent', '111')
time.sleep(0.3)

pos = find(dump())
# 当前视口没找到：先滚回顶部，再逐步向下搜索
if not pos:
    adb('shell', 'input', 'swipe', '540', '1250', '540', '2300', '400')
    time.sleep(0.5)
    pos = find(dump())
if not pos:
    for _ in range(8):  # 逐步向下找
        adb('shell', 'input', 'swipe', '540', '2000', '540', '600', '300')
        time.sleep(0.4)
        pos = find(dump())
        if pos:
            break
if not pos:
    print(f'未找到控件: {desc}', file=sys.stderr)
    sys.exit(2)

cx, cy = pos
print(f'点击 {desc} @ ({cx},{cy})')
adb('shell', 'input', 'tap', str(cx), str(cy))
PY
