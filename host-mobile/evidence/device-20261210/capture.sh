#!/usr/bin/env bash
# 真机采集助手：dump UI 文本 + 截图
# 用法：bash capture.sh <标签>
set -euo pipefail
ADB="/d/java/android/sdk/platform-tools/adb.exe"
S="192.168.0.101:40641"
EVID="/d/LandC/projects/LandcXiAnHost/host-mobile/evidence/device-20261210"
TMP="/d/LandC/projects/tmp"
LABEL="${1:-shot}"

# 结果区 JSON 较长时会被屏幕底部截断，先小幅下滚使其完整进入视口
"$ADB" -s "$S" shell input swipe 540 1900 540 1300 250 2>/dev/null || true
sleep 0.5

MSYS_NO_PATHCONV=1 "$ADB" -s "$S" shell uiautomator dump /data/local/tmp/ui.xml >/dev/null 2>&1
MSYS_NO_PATHCONV=1 "$ADB" -s "$S" shell cat /data/local/tmp/ui.xml | tr -d '\r' > "$TMP/ui_${LABEL}.xml"
"$ADB" -s "$S" exec-out screencap -p > "$EVID/${LABEL}.png" 2>/dev/null

python3 - "$LABEL" <<'PY'
import re, sys
label = sys.argv[1]
x = open(rf'D:/LandC/projects/tmp/ui_{label}.xml', encoding='utf-8').read()
# 提取所有非空 text；SelectableText 的原文会落在 text= 里
texts = []
for m in re.finditer(r'text="([^"]+)"', x):
    t = m.group(1)
    if t.strip():
        texts.append(t)
print(f'--- [{label}] UI 文本 ---')
for t in texts:
    print(t)
PY
echo "--- 截图: $EVID/${LABEL}.png ---"
