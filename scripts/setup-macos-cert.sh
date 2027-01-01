#!/usr/bin/env bash
set -euo pipefail

CERT_NAME="${PICKBAR_CODESIGN_IDENTITY:-PickBar Local Dev}"
APP_BUNDLE_ID="com.pickbar.desktop"

if [[ -x "/usr/bin/openssl" ]]; then
  OPENSSL_BIN="/usr/bin/openssl"
elif command -v openssl >/dev/null 2>&1; then
  OPENSSL_BIN="$(command -v openssl)"
else
  echo "未找到 openssl，无法生成自签名代码证书。" >&2
  exit 1
fi

LOGIN_KEYCHAIN="$(security login-keychain 2>/dev/null | sed 's/^[[:space:]]*"//; s/"[[:space:]]*$//' || true)"
if [[ -z "${LOGIN_KEYCHAIN}" || ! -f "${LOGIN_KEYCHAIN}" ]]; then
  LOGIN_KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
fi
if [[ ! -f "${LOGIN_KEYCHAIN}" ]]; then
  echo "未找到本机登录钥匙串: ${LOGIN_KEYCHAIN}" >&2
  exit 1
fi

find_codesign_identity_hash() {
  security find-identity -v -p codesigning "${LOGIN_KEYCHAIN}" 2>/dev/null \
    | awk -F '"' -v name="${CERT_NAME}" '$2 == name { print $1 }' \
    | awk '{ print $2 }' \
    | head -n 1
}

TMP_DIR="$(mktemp -d /tmp/pickbar-codesign-cert.XXXXXX)"
chmod 700 "${TMP_DIR}"
trap 'rm -rf "${TMP_DIR}"' EXIT

verify_probe_signature() {
  local identity_hash="$1"
  cp /usr/bin/true "${TMP_DIR}/pickbar-sign-probe"
  echo "正在校验 codesign 私钥调用（若弹出钥匙串访问提示，请点击「始终允许」以免后续打包重复弹窗）..."
  codesign --force \
    --keychain "${LOGIN_KEYCHAIN}" \
    --identifier "${APP_BUNDLE_ID}" \
    --sign "${identity_hash}" \
    "${TMP_DIR}/pickbar-sign-probe" >/dev/null
  local dr_line
  dr_line="$(codesign -dr - "${TMP_DIR}/pickbar-sign-probe" 2>&1 | grep 'designated =>' || true)"
  if [[ -n "${dr_line}" ]]; then
    echo "签名指定需求 (Designated Requirement): ${dr_line}"
  fi
}

EXISTING_HASH="$(find_codesign_identity_hash)"
if [[ -n "${EXISTING_HASH}" ]]; then
  echo "本机登录钥匙串已存在有效的代码签名证书: \"${CERT_NAME}\" (${EXISTING_HASH})"
  verify_probe_signature "${EXISTING_HASH}"
  exit 0
fi

echo "正在生成 10 年期本机自签名代码证书: \"${CERT_NAME}\" ..."
cat > "${TMP_DIR}/openssl.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = v3_codesign
prompt = no

[dn]
CN = ${CERT_NAME}
O = PickBar Local Development

[v3_codesign]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
EOF

"${OPENSSL_BIN}" req -x509 -newkey rsa:2048 -nodes \
  -keyout "${TMP_DIR}/key.pem" \
  -out "${TMP_DIR}/cert.pem" \
  -days 3650 \
  -config "${TMP_DIR}/openssl.cnf" >/dev/null 2>&1

P12_PASS="$("${OPENSSL_BIN}" rand -hex 16)"
PKCS12_ARGS=()
if "${OPENSSL_BIN}" version 2>/dev/null | grep -q '^OpenSSL 3\.'; then
  PKCS12_ARGS+=(-legacy)
fi

"${OPENSSL_BIN}" pkcs12 -export ${PKCS12_ARGS[@]+"${PKCS12_ARGS[@]}"} \
  -inkey "${TMP_DIR}/key.pem" \
  -in "${TMP_DIR}/cert.pem" \
  -out "${TMP_DIR}/cert.p12" \
  -passout "pass:${P12_PASS}" \
  -name "${CERT_NAME}" >/dev/null 2>&1

echo "正在将证书与私钥导入登录钥匙串 (${LOGIN_KEYCHAIN}) 并授权 /usr/bin/codesign ..."
security import "${TMP_DIR}/cert.p12" \
  -k "${LOGIN_KEYCHAIN}" \
  -P "${P12_PASS}" \
  -T /usr/bin/codesign >/dev/null

echo "正在设置仅限代码签名 (codeSign) 的受信任根策略（请在系统弹窗中输入登录密码或验证 Touch ID）..."
security add-trusted-cert \
  -r trustRoot \
  -p codeSign \
  -k "${LOGIN_KEYCHAIN}" \
  "${TMP_DIR}/cert.pem"

NEW_HASH="$(find_codesign_identity_hash)"
if [[ -z "${NEW_HASH}" ]]; then
  echo "证书已导入，但在有效代码签名身份列表中未检索到 \"${CERT_NAME}\"，请检查钥匙串信任设置。" >&2
  exit 1
fi

echo "证书创建并信任成功: \"${CERT_NAME}\" (${NEW_HASH})"
verify_probe_signature "${NEW_HASH}"

cat <<EOF

下一步（仅首次切换证书时需执行一次）:
1. 重签当前已安装的 PickBar（或重新构建后部署）:
   bash scripts/install-macos.sh --resign-only
2. 因旧版 TCC 记录绑定的是 Ad-hoc 临时哈希 (cdhash)，首次切换到固定证书后，
   请在「系统设置 -> 隐私与安全性 -> 辅助功能」（及按需在「录屏与系统录音」）中
   将 PickBar 关闭再重新打开一次（或移除后重新添加）。
   此后所有重编译与 install-macos.sh 覆盖更新均会自动复用该证书，无需再次重开权限开关。
EOF
