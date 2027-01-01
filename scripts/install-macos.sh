#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_APP="${ROOT_DIR}/src-tauri/target/release/bundle/macos/PickBar.app"
DST_APP="/Applications/PickBar.app"
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
CERT_NAME="${PICKBAR_CODESIGN_IDENTITY:-PickBar Local Dev}"

RESIGN_ONLY=0
if [[ "${1:-}" == "--resign-only" || "${1:-}" == "--in-place" ]]; then
  RESIGN_ONLY=1
elif [[ $# -gt 0 ]]; then
  echo "用法: bash scripts/install-macos.sh [--resign-only]" >&2
  exit 1
fi

if [[ "${RESIGN_ONLY}" -eq 1 ]]; then
  if [[ ! -d "${DST_APP}" ]]; then
    echo "未找到已安装的应用: ${DST_APP}" >&2
    exit 1
  fi
else
  if [[ ! -d "${SRC_APP}" ]]; then
    echo "未找到构建产物: ${SRC_APP}" >&2
    if [[ -d "${DST_APP}" ]]; then
      echo "提示: 若仅需用本机固定证书就地重签已安装的 ${DST_APP}，请执行: bash scripts/install-macos.sh --resign-only" >&2
    fi
    exit 1
  fi
fi

# 解析代码签名身份：优先匹配登录钥匙串中的固定自签名证书，未配置时回退至 Ad-hoc (-)。
LOGIN_KEYCHAIN="$(security login-keychain 2>/dev/null | sed 's/^[[:space:]]*"//; s/"[[:space:]]*$//' || true)"
if [[ -z "${LOGIN_KEYCHAIN}" || ! -f "${LOGIN_KEYCHAIN}" ]]; then
  LOGIN_KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
fi

SIGN_TARGET="-"
SIGN_KEYCHAIN_ARGS=()
SIGN_DESC="Ad-hoc 临时签名 (--sign -)"

if [[ "${CERT_NAME}" == "-" ]]; then
  SIGN_TARGET="-"
elif [[ "${CERT_NAME}" =~ ^[0-9A-Fa-f]{40}$ ]]; then
  SIGN_TARGET="${CERT_NAME}"
  SIGN_DESC="指定证书指纹 (${CERT_NAME})"
  if [[ -f "${LOGIN_KEYCHAIN}" ]]; then
    SIGN_KEYCHAIN_ARGS=(--keychain "${LOGIN_KEYCHAIN}")
  fi
elif [[ -f "${LOGIN_KEYCHAIN}" ]]; then
  MATCHED_HASH="$(
    security find-identity -v -p codesigning "${LOGIN_KEYCHAIN}" 2>/dev/null \
      | awk -F '"' -v name="${CERT_NAME}" '$2 == name { print $1 }' \
      | awk '{ print $2 }' \
      | head -n 1
  )"
  if [[ -n "${MATCHED_HASH}" ]]; then
    SIGN_TARGET="${MATCHED_HASH}"
    SIGN_KEYCHAIN_ARGS=(--keychain "${LOGIN_KEYCHAIN}")
    SIGN_DESC="固定自签名证书 \"${CERT_NAME}\" (${MATCHED_HASH})"
  fi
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

# 2. 部署新包或就地重签现有包
if [[ "${RESIGN_ONLY}" -eq 0 ]]; then
  if [[ -x "${LSREGISTER}" && -d "${DST_APP}" ]]; then
    "${LSREGISTER}" -u "${DST_APP}" >/dev/null 2>&1 || true
  fi
  rm -rf "${DST_APP}"
  ditto --noextattr --norsrc "${SRC_APP}" "${DST_APP}"
fi

# 3. 剥离扩展属性并在宿主机会话内重新签名、严格校验与刷新 LaunchServices
xattr -cr "${DST_APP}" 2>/dev/null || true
codesign --force --deep ${SIGN_KEYCHAIN_ARGS[@]+"${SIGN_KEYCHAIN_ARGS[@]}"} --sign "${SIGN_TARGET}" "${DST_APP}" >/dev/null
codesign --verify --deep --strict "${DST_APP}" >/dev/null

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
echo "本次签名方式: ${SIGN_DESC}"
if [[ "${SIGN_TARGET}" == "-" ]]; then
  echo "提示: 未检测到固定证书 \"${CERT_NAME}\"，重编译后可能需重开辅助功能开关；可执行 bash scripts/setup-macos-cert.sh 一键配置固定证书。"
fi
