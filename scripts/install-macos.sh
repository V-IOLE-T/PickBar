#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_APP="${ROOT_DIR}/src-tauri/target/release/bundle/macos/PickBar.app"
DST_APP="/Applications/PickBar.app"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"

if [[ ! -d "${SRC_APP}" ]]; then
  echo "未找到构建产物: ${SRC_APP}" >&2
  exit 1
fi

# 1. 彻底终止旧进程并等待 launchservicesd 注销旧 PID（避免 error -600 procNotFound）
killall pickbar PickBar 2>/dev/null || true
for _ in {1..15}; do
  if ! pgrep -xi pickbar >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done
if pgrep -xi pickbar >/dev/null 2>&1; then
  killall -9 pickbar PickBar 2>/dev/null || true
  while pgrep -xi pickbar >/dev/null 2>&1; do
    sleep 0.1
  done
fi
sleep 0.25

# 2. 注销旧的 LaunchServices 缓存条目并移除旧包
if [[ -x "${LSREGISTER}" && -d "${DST_APP}" ]]; then
  "${LSREGISTER}" -u "${DST_APP}" >/dev/null 2>&1 || true
fi
rm -rf "${DST_APP}"

# 3. 剥离扩展属性拷贝到 /Applications，并在宿主机会话内重新签名与注册
ditto --noextattr --norsrc "${SRC_APP}" "${DST_APP}"
xattr -cr "${DST_APP}" 2>/dev/null || true
codesign --force --deep --sign - "${DST_APP}" >/dev/null

if [[ -x "${LSREGISTER}" ]]; then
  "${LSREGISTER}" -f "${DST_APP}" >/dev/null 2>&1 || true
fi
sleep 0.15

# 4. 强制以全新进程实例拉起（避免向刚退出的旧 PSN 发送重开事件）
if ! open -n "${DST_APP}"; then
  nohup "${DST_APP}/Contents/MacOS/pickbar" >/dev/null 2>&1 &
  disown || true
fi

echo "PickBar 已成功更新并启动: ${DST_APP}"
