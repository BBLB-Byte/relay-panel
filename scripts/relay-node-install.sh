#!/usr/bin/env bash
#
# RelayPanel node installer - downloads and runs relay-node as a systemd service.
#
# Usage:
#   bash <(curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh) \
#     -t <NODE_TOKEN> -u <PANEL_URL>
#
# If GitHub Raw is unavailable, build relay-node from a local clone instead:
#   cargo build --release -p relay-node
#
# Options:
#   -t, --token         Node token (required, from the panel UI)
#   -u, --url           Panel URL, e.g. http://panel-ip:9851 (required)
#   -s, --service-name  systemd service name (default: relay-node)
#   -p, --proxy         Proxy for downloads, e.g. socks5://127.0.0.1:10808
#                       (or set RELAY_PROXY env var)
#
# Environment:
#   RELAY_PROXY           Same as -p (e.g. socks5://127.0.0.1:10808)
#   RELAY_NODE_BASE_URL   Custom download mirror base, e.g. https://download.example.com/relay-panel
#                         The script will fetch {BASE_URL}/relay-node-linux-{arch}
#                         When set it is the ONLY source (no GitHub, no accelerators).
#
# Download acceleration (default, when RELAY_NODE_BASE_URL is not set):
#   Everything from GitHub is fetched directly first; if that cannot connect (5 s)
#   or is too slow, the script moves on to https://gh-proxy.com/ and
#   https://ghfast.top/.
#   Only direct GitHub is trusted for the latest-version lookup and for the
#   program's sha256 (GitHub's own .sha256 file, fetched BEFORE the program).
#   gh-proxy.com and ghfast.top may only carry the program file, which must then
#   match that sha256 exactly. If the sha256 cannot be obtained from GitHub the
#   install stops. Each switch is printed.
#
# Idempotent re-runs: downloading to a temp file and swapping atomically means
# this script can be re-run to upgrade an already-running node. The running
# binary is only replaced AFTER the new one is fully downloaded and validated,
# so a failed download never breaks an existing install.
#
set -euo pipefail

# v1.0.9: move off the invocation directory immediately. If the script is run
# from a directory that has since been deleted (common when piping via
# `bash <(curl ...)` from a scratch dir), child processes inherit a dead cwd and
# fail with "shell-init: error retrieving current directory: getcwd". Anchoring
# to / (all work uses absolute paths anyway) avoids that class of error.
cd / 2>/dev/null || true

# Bump this when releasing a new version. The binary is downloaded from
# GitHub Releases assets.
SCRIPT_VERSION="1.4.0"
REPO="BBLB-Byte/relay-panel"

GREEN='\033[0;32m'
YELLOW='\033[1;33m'
RED='\033[0;31m'
NC='\033[0m'

info()  { echo -e "${GREEN}[信息]${NC}  $*"; }
warn()  { echo -e "${YELLOW}[警告]${NC}  $*"; }
fail()  { echo -e "${RED}[错误]${NC}  $*"; exit 1; }

# v1.2.12: validate the values that end up in start.sh, the systemd unit and
# /opt/<name>. Before, -u/-t were spliced into start.sh with sed, so a value
# containing $(...) ran on every node start and a "|" or "&" broke the file.
validate_install_args() {
    # $1 = token, $2 = panel url, $3 = service name
    case "$1" in
        ''|*[!A-Za-z0-9._-]*) fail "令牌无效：只允许字母、数字、'.'、'_' 和 '-'，请从面板重新复制。" ;;
    esac
    case "$2" in
        http://?*|https://?*) ;;
        *) fail "面板地址无效：$2（应为 http://host:port 或 https://host）" ;;
    esac
    case "$2" in
        *[[:space:]\"\'\`\$\\]*) fail "面板地址无效：不能包含空格、引号、'\$'、'\`' 或 '\\'。" ;;
    esac
    case "$3" in
        ''|.*|*[!A-Za-z0-9._-]*) fail "服务名无效：$3（只能包含字母、数字、'.'、'_' 和 '-'，且不能以 '.' 开头）" ;;
    esac
}

# Write the node's start script. Values are shell-quoted with printf %q (never
# substituted into the text), so whatever they contain stays a literal string.
write_start_sh() {
    # $1 = start.sh path, $2 = install dir, $3 = panel url, $4 = token
    {
        printf '#!/usr/bin/env bash\nset -euo pipefail\n'
        printf 'cd %q\n' "$2"
        printf 'export RELAY_NODE_DIR=%q\n' "$2"
        printf 'export PANEL_URL=%q\n' "$3"
        printf 'export NODE_TOKEN=%q\n' "$4"
        cat <<'STARTEOF'
export POLL_INTERVAL="${POLL_INTERVAL:-10}"
export RUST_LOG="${RUST_LOG:-info}"
# Optional config sourced from relay-node.env (next to this script) if present
# (written by the installer with commented examples; edit it to set
# LISTEN_IPV4/LISTEN_IPV6, OUTBOUND_INTERFACE/OUTBOUND_BIND_IPV4 or
# SHUTDOWN_DRAIN_SECS). If the file doesn't exist, all of these stay unset and
# the node uses its defaults (dual-stack listen, system-routed egress).
if [ -f ./relay-node.env ]; then
    set -a
    . ./relay-node.env
    set +a
fi
exec ./relay-node
STARTEOF
    } > "$1"
}

# ---------- Defaults ----------
NODE_TOKEN=""
PANEL_URL=""
SERVICE_NAME="relay-node"
PROXY="${RELAY_PROXY:-}"
# v1.2: explicit node version override (--version X.Y.Z). When empty, the
# script queries GitHub for the latest node-v* tag and falls back to
# SCRIPT_VERSION if the query fails (it NEVER guesses the panel version).
TARGET_VERSION=""

# ---------- Parse args ----------
while [[ $# -gt 0 ]]; do
    case "$1" in
        -t|--token)         NODE_TOKEN="$2"; shift 2 ;;
        -u|--url)           PANEL_URL="$2"; shift 2 ;;
        -s|--service-name)  SERVICE_NAME="$2"; shift 2 ;;
        -p|--proxy)         PROXY="$2"; shift 2 ;;
        --version)          TARGET_VERSION="$2"; shift 2 ;;
        -h|--help)
            echo "用法: $0 -t <令牌> -u <面板地址> [-s <服务名>] [-p <代理>] [--version X.Y.Z]"
            echo ""
            echo "选项:"
            echo "  -t, --token         面板「设备分组」里的节点令牌（必填）"
            echo "  -u, --url           面板地址，例如 http://面板IP:9851（必填）"
            echo "  -s, --service-name  systemd 服务名（默认: relay-node）"
            echo "  -p, --proxy         下载代理，例如 socks5://127.0.0.1:10808"
            echo "  --version X.Y.Z     安装指定的节点版本（默认：GitHub 上最新的 node-v* 版本）"
            echo ""
            echo "环境变量:"
            echo "  RELAY_PROXY           同 -p"
            echo "  RELAY_NODE_BASE_URL   自定义下载镜像（单独使用：不走 GitHub，也不走加速源）"
            echo ""
            echo "默认先从 GitHub 直连下载，失败时依次尝试 gh-proxy.com 和 ghfast.top"
            echo "（连接超时 5 秒；程序下载速度低于 50 KB/s 持续 15 秒会切换下一个源）。"
            echo "sha256 和最新版本号只取自 GitHub 本身；"
            echo "gh-proxy.com 与 ghfast.top 只负责传输程序文件。"
            exit 0
            ;;
        *)
            fail "未知选项：$1，使用 -h 查看帮助。"
            ;;
    esac
done

# ---------- Validate ----------
if [ -z "$NODE_TOKEN" ]; then
    fail "缺少必填参数 -t/--token：请在面板「设备分组」页面获取节点令牌。"
fi
if [ -z "$PANEL_URL" ]; then
    fail "缺少必填参数 -u/--url，例如：http://203.0.113.10:9851"
fi
validate_install_args "$NODE_TOKEN" "$PANEL_URL" "$SERVICE_NAME"

# ---------- Platform check ----------
if [ "$(uname -s)" != "Linux" ]; then
    fail "本安装脚本仅支持 Linux，当前系统：$(uname -s)"
fi
if [ "$(id -u)" -ne 0 ]; then
    fail "请使用 root 身份运行（sudo）。"
fi

# ---------- Architecture detection ----------
ARCH_RAW="$(uname -m)"
case "$ARCH_RAW" in
    x86_64|amd64) ARCH="amd64" ;;
    aarch64|arm64) ARCH="arm64" ;;
    *)
        fail "不支持的 CPU 架构：$ARCH_RAW，仅支持 amd64 和 arm64。"
        ;;
esac
info "检测到架构：$ARCH ($ARCH_RAW)"

# ---------- Install dirs ----------
INSTALL_DIR="/opt/${SERVICE_NAME}"
BINARY="${INSTALL_DIR}/relay-node"
# Temp download target. We never curl directly onto $BINARY because if the
# service is running, the kernel refuses writes to the executing file with
# ETXTBSY ("Text file busy"). Downloading to .tmp sidesteps that entirely;
# the atomic mv happens only after the service is stopped.
TMP_BINARY="${BINARY}.tmp"

# ---------- GitHub download acceleration ----------
# GitHub is slow or blocked in some networks, so everything fetched from GitHub
# is tried in this order, and the first source that works is used:
#   1. direct                          (trusted)
#   2. https://gh-proxy.com/           (public third party)
#   3. https://ghfast.top/             (public third party)
# A proxy URL is the proxy prefix followed by the full GitHub URL.
#
# Trust: the sha256 file and the latest-version lookup are taken ONLY from
# direct GitHub (the first TRUSTED_MIRRORS entry), never from a public mirror
# and never because "it served the program": a mirror that supplies both the
# file and its hash proves nothing. The sha256 is fetched FIRST; if GitHub does
# not provide it the install stops. The program may come from any source and
# must match that sha256 exactly (a mismatch just moves on to the next source).
#
# Limits: 5 s to connect; small files (version, sha256) 10 s in all per source and
# at most 1 MB; the program has no total time limit but is dropped for the next
# source if it stays under 50 KB/s for 15 s, and is capped at 200 MB. Within one
# run, once a source delivered the program it is tried first for the next one.
# RELAY_NODE_BASE_URL (a mirror you run yourself) overrides all of this.
GH_PREFIXES=("" "https://gh-proxy.com/" "https://ghfast.top/")
# What messages call each source (never a URL); same order as GH_PREFIXES.
GH_LABELS=("direct" "gh-proxy.com" "ghfast.top")
# GH_PREFIXES[0 .. TRUSTED_MIRRORS-1] are the trusted ones.
TRUSTED_MIRRORS=1
# Index into GH_PREFIXES of the source that last delivered the program (-1 = none yet).
PREFERRED_MIRROR=-1
# Size caps passed to curl --max-filesize.
MAX_BINARY_BYTES=209715200
MAX_SMALL_BYTES=1048576
# sha256 (lowercase hex) the program must match; set once the trusted sha256 is known.
EXPECTED_SHA256=""

# Short name of a source for messages (never a full URL).
mirror_label() {
    # $1 = index into GH_PREFIXES
    echo "${GH_LABELS[$1]}"
}

# Indexes 0..n-1 in the order to try: the preferred one first, then the rest.
mirror_order() {
    # $1 = preferred index (-1 = none), $2 = count
    local p="$1" n="$2" i
    if [ "$p" -ge 0 ] && [ "$p" -lt "$n" ]; then
        echo "$p"
    else
        p=-1
    fi
    for ((i = 0; i < n; i++)); do
        if [ "$i" -ne "$p" ]; then
            echo "$i"
        fi
    done
    return 0
}

# Why a curl run failed, in a few words (no URLs).
curl_failure_reason() {
    # $1 = curl exit status, $2 = HTTP status curl reported
    case "$1" in
        6)  echo "无法解析域名" ;;
        7)  echo "无法连接" ;;
        22) echo "HTTP ${2:-error}" ;;
        28) echo "速度太慢或超时" ;;
        63) echo "文件过大" ;;
        35|51|52|53|54|58|59|60|77|83|90|91) echo "TLS/连接错误" ;;
        18|56) echo "下载中连接中断" ;;
        *)  echo "curl 错误 $1" ;;
    esac
}

# Content checks, so a 200 "blocked" page from a proxy counts as that source failing.
valid_elf_file() {
    # $1 = file. ELF magic 7f 45 4c 46.
    local magic
    magic="$(head -c 4 "$1" 2>/dev/null | od -A n -t x1 2>/dev/null | tr -d ' \n')"
    [ "$magic" = "7f454c46" ]
}
valid_sha256_file() {
    # $1 = file. First word must be 64 hex digits.
    local h
    h="$(awk '{ print $1; exit }' "$1" 2>/dev/null | tr -d '[:space:]')"
    [ "${#h}" -eq 64 ] && [ -z "${h//[0-9A-Fa-f]/}" ]
}

# sha256 of a file as lowercase hex ("" when no tool is available).
file_sha256() {
    # $1 = file
    local h=""
    if command -v sha256sum >/dev/null 2>&1; then
        h="$(sha256sum "$1" 2>/dev/null | awk '{ print $1 }')"
    elif command -v shasum >/dev/null 2>&1; then
        h="$(shasum -a 256 "$1" 2>/dev/null | awk '{ print $1 }')"
    elif command -v sha256 >/dev/null 2>&1; then
        h="$(sha256 "$1" 2>/dev/null | awk '{ print $1 }')"
    fi
    printf '%s' "$h" | tr '[:upper:]' '[:lower:]'
}

# The program: an ELF file that matches EXPECTED_SHA256 (when known).
# Returns 1 for "not an ELF", 2 for "sha256 mismatch".
valid_program_file() {
    # $1 = file
    local a
    valid_elf_file "$1" || return 1
    if [ -n "$EXPECTED_SHA256" ]; then
        a="$(file_sha256 "$1")"
        if [ -n "$a" ] && [ "$a" != "$EXPECTED_SHA256" ]; then
            return 2
        fi
    fi
    return 0
}

# Download a GitHub URL to a file through the source list.
fetch_with_mirrors() {
    # $1 = what (for messages), $2 = full GitHub URL, $3 = destination file,
    # $4 = "small" | "large", $5 = validator function name.
    #   small: TRUSTED sources only, list order (sha256, version text).
    #   large: the program; every source (preferred one first) when EXPECTED_SHA256
    #          is known, otherwise (SKIP_CHECKSUM) trusted sources only.
    # Returns 0 on success; 1 when every source failed (dest removed).
    local what="$1" url="$2" dest="$3" mode="$4" validator="$5"
    local i label rc code why vrc order
    local -a opts
    if [ "$mode" = "large" ] && [ -n "$EXPECTED_SHA256" ]; then
        order="$(mirror_order "$PREFERRED_MIRROR" "${#GH_PREFIXES[@]}")"
    elif [ "$mode" = "large" ]; then
        warn "${what}: 没有可校验的 sha256，只使用 GitHub 直连（不使用第三方加速源）"
        order="$(mirror_order -1 "$TRUSTED_MIRRORS")"
    else
        order="$(mirror_order -1 "$TRUSTED_MIRRORS")"
    fi
    for i in $order; do
        label="$(mirror_label "$i")"
        if [ "$mode" = "large" ]; then
            opts=(--progress-bar --connect-timeout 5 --speed-limit 51200 --speed-time 15 --max-filesize "$MAX_BINARY_BYTES")
        else
            opts=(-s --connect-timeout 5 --max-time 10 --max-filesize "$MAX_SMALL_BYTES")
        fi
        rm -f "$dest"
        rc=0
        code="$(curl -fL "${opts[@]}" ${PROXY:+--proxy "$PROXY"} \
            -o "$dest" -w '%{http_code}' "${GH_PREFIXES[$i]}${url}")" || rc=$?
        if [ "$rc" -eq 0 ]; then
            if [ ! -s "$dest" ]; then
                why="空响应"
            else
                vrc=0
                "$validator" "$dest" || vrc=$?
                case "$vrc" in
                    0)
                        info "${what}: 已通过 ${label} 下载"
                        if [ "$mode" = "large" ]; then
                            PREFERRED_MIRROR="$i"
                        fi
                        return 0
                        ;;
                    2) why="sha256 不匹配" ;;
                    *) why="内容异常" ;;
                esac
            fi
        else
            why="$(curl_failure_reason "$rc" "$code")"
        fi
        warn "${what}: ${label} 失败（${why}），尝试下一个下载源"
    done
    rm -f "$dest"
    return 1
}

# Small text via curl to stdout; empty output on any failure.
curl_small_text() {
    # $1 = URL
    curl -fsSL --connect-timeout 5 --max-time 10 --max-filesize "$MAX_SMALL_BYTES" \
        ${PROXY:+--proxy "$PROXY"} -H 'User-Agent: relay-node-install' "$1" 2>/dev/null || true
}

# Highest node-v* version in a GitHub releases JSON on stdin. jq is not assumed.
node_version_from_releases() {
    { grep -oE '"tag_name": ?"node-v[0-9]+\.[0-9]+\.[0-9]+[^"]*"' \
        | sed -E 's/"tag_name": ?"node-v//; s/"$//' \
        | grep -E '^[0-9]+\.[0-9]+\.[0-9]+' \
        | sort -rV \
        | head -n1; } || true
}

# The [package] version of a Cargo.toml on stdin.
node_version_from_cargo() {
    { sed -n '/^\[package\]/,/^\[/{ /^version[[:space:]]*=/{ s/^[^"]*"\([^"]*\)".*/\1/p; q; } }' \
        | grep -E '^[0-9]+\.[0-9]+\.[0-9]+$' \
        | head -n1; } || true
}

# Find the latest node version into LATEST_NODE (empty if every route failed).
# Direct GitHub only (a public accelerator could name any version):
#   1. GitHub API
#   2. Cargo.toml on main (raw.githubusercontent.com)
resolve_node_version() {
    local api="https://api.github.com/repos/${REPO}/releases?per_page=30"
    local raw="https://raw.githubusercontent.com/${REPO}/main/crates/node/Cargo.toml"
    LATEST_NODE="$(curl_small_text "$api" | node_version_from_releases)"
    if [ -n "$LATEST_NODE" ]; then
        info "版本查询：GitHub API（直连）"
        return 0
    fi
    warn "版本查询：GitHub API（直连）失败，改为读取仓库里的 Cargo.toml"
    LATEST_NODE="$(curl_small_text "$raw" | node_version_from_cargo)"
    if [ -n "$LATEST_NODE" ]; then
        info "版本查询：仓库 Cargo.toml（直连）"
        return 0
    fi
    warn "版本查询：Cargo.toml（直连）也失败了"
    return 0
}

# Download the program: RELAY_NODE_BASE_URL (your own mirror) alone if set,
# otherwise GitHub through the source list.
download_binary() {
    # $1 = GitHub URL, $2 = custom mirror URL or "", $3 = destination file
    if [ -n "$2" ]; then
        curl "${CURL_OPTS[@]}" "$2" -o "$3"
    else
        fetch_with_mirrors "relay-node" "$1" "$3" large valid_program_file
    fi
}

# Download the program's .sha256: from direct GitHub only. A custom mirror
# (RELAY_NODE_BASE_URL) may not serve one;
# the caller treats that as a warning, not an error.
fetch_checksum() {
    # $1 = GitHub .sha256 URL, $2 = custom mirror .sha256 URL or "", $3 = destination file
    if [ -n "$2" ]; then
        curl -fsSL --connect-timeout 10 --max-time 30 --retry 2 --retry-delay 2 \
            --retry-connrefused ${PROXY:+--proxy "$PROXY"} "$2" -o "$3"
    else
        fetch_with_mirrors "sha256" "$1" "$3" small valid_sha256_file
    fi
}

# ---------- Resolve the install version ----------
# v1.2: nodes release on their own node-v* track. By default install the LATEST
# node-v* tag from GitHub; --version pins a specific one. The script NEVER
# falls back to the panel version — if every version lookup fails it uses
# SCRIPT_VERSION (the version this script shipped with) and warns.
if [ -z "$TARGET_VERSION" ]; then
    info "正在查询最新的 node-v* 版本…"
    resolve_node_version
    if [ -n "$LATEST_NODE" ]; then
        TARGET_VERSION="$LATEST_NODE"
        info "最新节点版本：$TARGET_VERSION"
    else
        # Query failed — do NOT guess the panel version. Fall back to the
        # version this script shipped with and warn.
        TARGET_VERSION="$SCRIPT_VERSION"
        warn "无法从 GitHub 获取最新的 node-v* 版本，改用脚本内置版本 $SCRIPT_VERSION。可用 --version X.Y.Z 指定版本。"
    fi
else
    info "安装节点版本：$TARGET_VERSION（由 --version 指定）"
fi

# ---------- Already-latest check ----------
# v1.2: if the installed binary already reports this version, do NOT re-download
# or replace the binary (avoids a needless stop/swap/restart of a working node).
# BUT the operator may be re-running the installer to point the node at a NEW
# panel URL / token or to refresh the systemd unit — so we still rewrite
# start.sh, the env file, and the service file, then restart, below. The binary
# download/swap is the only step skipped (gated by ALREADY_AT_VERSION).
ALREADY_AT_VERSION=0
if [ -x "$BINARY" ]; then
    INSTALLED_VERSION="$("$BINARY" --version 2>/dev/null | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -n1 || true)"
    if [ -n "$INSTALLED_VERSION" ] && [ "$INSTALLED_VERSION" = "$TARGET_VERSION" ]; then
        info "当前已是节点版本 $TARGET_VERSION —— 跳过二进制下载，仅刷新面板地址 / 令牌 / 服务配置。"
        ALREADY_AT_VERSION=1
    else
        [ -n "$INSTALLED_VERSION" ] && info "已安装版本：$INSTALLED_VERSION → 升级到 $TARGET_VERSION"
    fi
fi

# v1.2: skip the binary download/verify/swap entirely when already at the
# target version (ALREADY_AT_VERSION=1). The config/service rewrite below still
# runs so a re-invocation with a new -t/-u refreshes the node's panel binding.
if [ "$ALREADY_AT_VERSION" != "1" ]; then

# ---------- Build download URL ----------
# v1.2: node binaries live under node-v{version} from 1.1.1 onward. Versions
# 1.1.0 and earlier were published under the joint v{version} tag, so fall back
# to that path for the known legacy range (mirrors the node's self-updater).
# Default: GitHub Releases (with the accelerators above). Override with
# RELAY_NODE_BASE_URL for a mirror of your own, which is then used alone.
ASSET_NAME="relay-node-linux-${ARCH}"
url_tag_prefix() {
    # $1 = bare version. Echo "node-v" or "v" (legacy fallback for <= 1.1.0).
    local v="$1"
    # Compare major.minor.patch numerically against 1.1.1.
    local major minor patch
    IFS=. read -r major minor patch <<< "${v%%-*}"
    major="${major:-0}"; minor="${minor:-0}"; patch="${patch:-0}"
    if [ "$major" -lt 1 ] \
        || { [ "$major" -eq 1 ] && [ "$minor" -lt 1 ]; } \
        || { [ "$major" -eq 1 ] && [ "$minor" -eq 1 ] && [ "$patch" -lt 1 ]; }; then
        echo "v"
    else
        echo "node-v"
    fi
}
GITHUB_URL=""
CUSTOM_URL=""
if [ -n "${RELAY_NODE_BASE_URL:-}" ]; then
    CUSTOM_URL="${RELAY_NODE_BASE_URL}/${ASSET_NAME}"
    DOWNLOAD_URL="$CUSTOM_URL"
    info "使用自定义镜像：${RELAY_NODE_BASE_URL}"
else
    TAG_PREFIX=$(url_tag_prefix "$TARGET_VERSION")
    GITHUB_URL="https://github.com/${REPO}/releases/download/${TAG_PREFIX}${TARGET_VERSION}/${ASSET_NAME}"
    DOWNLOAD_URL="$GITHUB_URL"
    info "下载地址：$DOWNLOAD_URL（先直连 GitHub，再尝试加速源）"
fi

# ---------- Download binary to temp file ----------
# curl flags for a custom mirror (RELAY_NODE_BASE_URL): follow redirects, fail on
# HTTP error, show progress bar, connect timeout 10s, total timeout 120s, retry
# 3x with 2s delay. GitHub downloads use fetch_with_mirrors instead.
CURL_OPTS=(-fL --progress-bar --connect-timeout 10 --max-time 120 --retry 3 --retry-delay 2 --retry-connrefused)
if [ -n "$PROXY" ]; then
    info "使用代理：$PROXY"
    CURL_OPTS+=(--proxy "$PROXY")
fi

info "正在下载 relay-node v${TARGET_VERSION}（${ARCH}）..."
info "  地址：$DOWNLOAD_URL"
mkdir -p "$INSTALL_DIR"

# Always start from a clean temp file so a previous failed run cannot leave
# a half-written file that passes the ELF check by accident.
rm -f "$TMP_BINARY"

# GitHub path: get the sha256 FIRST, from GitHub itself (never a third-party
# accelerator). Without it nothing is
# downloaded: a program from a public accelerator could not be checked. Fails
# closed; the only way past is the explicit SKIP_CHECKSUM=1, in which case the
# program is taken from GitHub itself only.
TMP_CHECKSUM="${TMP_BINARY}.sha256"
rm -f "$TMP_CHECKSUM"
EXPECTED_SHA256=""
if [ -z "$CUSTOM_URL" ] && [ "${SKIP_CHECKSUM:-0}" != "1" ]; then
    if ! fetch_checksum "${GITHUB_URL}.sha256" "" "$TMP_CHECKSUM"; then
        rm -f "$TMP_CHECKSUM"
        fail "无法从 GitHub 本身获取版本 v${TARGET_VERSION} 的 sha256
（尝试的线路：$(mirror_label 0)）。没有校验值就无法验证程序，
因此没有下载或安装任何内容。

可以尝试：
  1. 过几分钟重新运行安装脚本
  2. 使用代理：        $0 -t <token> -u <url> -p socks5://127.0.0.1:10808
  3. 使用镜像：        RELAY_NODE_BASE_URL=https://your-mirror.com $0 -t <token> -u <url>
  4. 跳过校验（不推荐；此时程序只从 GitHub 本身下载）：
     SKIP_CHECKSUM=1 $0 -t <token> -u <url>

已有二进制文件（如有）未被改动。"
    fi
    EXPECTED_SHA256="$(awk '{ print $1; exit }' "$TMP_CHECKSUM" | tr -d '[:space:]' | tr '[:upper:]' '[:lower:]')"
fi

if ! download_binary "$GITHUB_URL" "$CUSTOM_URL" "$TMP_BINARY"; then
    rm -f "$TMP_BINARY"
    echo ""
    fail "下载失败。可能原因：
  - 当前网络无法访问 GitHub Releases 或所有加速源（gh-proxy.com、ghfast.top），或速度太慢
  - 版本 v${TARGET_VERSION} 没有发布 ${ASSET_NAME} 这个文件
  - 各来源下载到的文件都与 GitHub 公布的 sha256 不一致（见上方提示）
  - 代理配置有误（如果你传了 -p）

可以尝试：
  1. 使用代理：        $0 -t <token> -u <url> -p socks5://127.0.0.1:10808
  2. 使用镜像：        RELAY_NODE_BASE_URL=https://your-mirror.com $0 -t <token> -u <url>
  3. 手动下载：
     curl -fL -o relay-node '${DOWNLOAD_URL}'
     然后复制到 ${BINARY}

注意：本次下载失败，已有的二进制文件（如有）未被改动。"
fi

# ---------- Verify SHA256 checksum (supply-chain integrity) ----------
# v0.3.9: every GitHub Release publishes <asset>.sha256 alongside the binary.
# We download it and run `sha256sum -c` so a tampered/truncated/replaced binary
# (MITM, compromised mirror, CDN cache poisoning) is caught BEFORE it replaces
# the working binary. The existing binary is NOT touched on verification
# failure (same guarantee as a failed download).
#
# Behavior:
#   - GitHub Releases (default): checksum is REQUIRED. Missing file or mismatch
#     is a hard FAIL — the release is expected to ship one (binary-release.yml
#     generates it). Set SKIP_CHECKSUM=1 only if you accept the risk.
#   - Custom mirror (RELAY_NODE_BASE_URL): we try the checksum but, if the
#     mirror doesn't serve a .sha256, we WARN and continue (a mirror operator
#     may legitimately not mirror it). A mismatch is still a hard FAIL.
if [ "${SKIP_CHECKSUM:-0}" != "1" ]; then
    CHECKSUM_URL="${DOWNLOAD_URL}.sha256"
    # v0.3.11: MUST use -L (follow redirects). GitHub Releases download URLs
    # 302-redirect to objects.githubusercontent.com; without -L, curl returns
    # exit 0 but downloads an EMPTY body (the 3xx response), so the checksum
    # file ends up 0 bytes and we falsely report "empty or malformed". Reuse
    # the same redirect/retry/proxy flags as the binary download for parity.
    # On GitHub the .sha256 was already fetched above, from GitHub itself only,
    # before the program was downloaded; the
    # comparison below is the final gate. A custom mirror's checksum is fetched
    # here, from the mirror only.
    if [ -z "$CUSTOM_URL" ] || fetch_checksum "" "${CUSTOM_URL}.sha256" "$TMP_CHECKSUM"; then
        # v0.3.10: verify by DIRECT hash comparison rather than `sha256sum -c`.
        # The `-c` mode re-parses the filename from the checksum file, whose
        # behaviour varies across GNU coreutils / BusyBox / toybox (filename
        # quoting, leading `*` for binary mode, path handling) and produced
        # false FAILs on otherwise-correct downloads. Extracting the hash and
        # comparing it as a plain string is robust across all of them.
        EXPECTED=$(awk '{ print $1 }' "$TMP_CHECKSUM" | tr -d '[:space:]')
        # Compute the actual hash, trying the common tool variants in order.
        #   sha256sum <file> | awk '{print $1}'   (GNU coreutils, BusyBox)
        #   shasum -a 256 <file> | awk '{print $1}' (macOS, some BSD-based)
        #   sha256 <file>   (Alpine/FreeBSD: prints just the hash)
        ACTUAL=""
        if command -v sha256sum >/dev/null 2>&1; then
            ACTUAL=$(sha256sum "$TMP_BINARY" 2>/dev/null | awk '{ print $1 }')
        elif command -v shasum >/dev/null 2>&1; then
            ACTUAL=$(shasum -a 256 "$TMP_BINARY" 2>/dev/null | awk '{ print $1 }')
        elif command -v sha256 >/dev/null 2>&1; then
            ACTUAL=$(sha256 "$TMP_BINARY" 2>/dev/null | awk '{ print $1 }')
        fi
        # Normalize both to lowercase hex so a case difference never causes a
        # false mismatch (some tools uppercase).
        EXPECTED_LC=$(printf '%s' "$EXPECTED" | tr '[:upper:]' '[:lower:]')
        ACTUAL_LC=$(printf '%s' "$ACTUAL" | tr '[:upper:]' '[:lower:]')
        if [ -z "$EXPECTED" ]; then
            rm -f "$TMP_BINARY" "$TMP_CHECKSUM"
            fail "校验文件为空或格式错误：${CHECKSUM_URL}
已丢弃下载内容。如确需跳过校验（不推荐）：SKIP_CHECKSUM=1"
        elif [ -z "$ACTUAL_LC" ]; then
            rm -f "$TMP_BINARY" "$TMP_CHECKSUM"
            fail "未找到 sha256 工具（尝试了 sha256sum、shasum、sha256）。
无法校验下载的二进制文件，请安装其中之一，或重新运行时设置
SKIP_CHECKSUM=1（不推荐）。已有的二进制文件未被改动。"
        elif [ "$ACTUAL_LC" = "$EXPECTED_LC" ]; then
            info "校验通过（sha256 一致）。"
        else
            rm -f "$TMP_BINARY" "$TMP_CHECKSUM"
            fail "校验失败：${ASSET_NAME}
期望：$EXPECTED
实际：$ACTUAL

下载的文件与公布的 sha256 不一致，可能是下载被截断、损坏或被篡改。
已有的二进制文件未被改动。如确需跳过校验（不推荐），请设置 SKIP_CHECKSUM=1 后重试。"
        fi
        rm -f "$TMP_CHECKSUM"
    elif [ -z "${RELAY_NODE_BASE_URL:-}" ]; then
        # GitHub Releases is REQUIRED to ship a checksum. Missing = hard fail.
        rm -f "$TMP_BINARY" "$TMP_CHECKSUM"
        fail "未找到校验文件：${CHECKSUM_URL}
版本 v${TARGET_VERSION} 应当发布对应的 .sha256 文件。已丢弃下载内容。
如确需跳过校验（不推荐）：SKIP_CHECKSUM=1"
    else
        warn "镜像没有提供校验文件（${CHECKSUM_URL}），跳过校验。
建议换一个同时提供 .sha256 的镜像，或设置 SKIP_CHECKSUM=1 关闭此提示。"
    fi
fi

# ---------- Validate downloaded temp file ----------
# Check it is not an HTML error page. Use two methods:
#   1. Read the first 4 bytes - ELF binaries start with 0x7f 'E' 'L' 'F'
#   2. If `file` command exists, use it as a secondary check
# This avoids depending on `file` being installed (many minimal images lack it).
ELF_MAGIC=$(head -c 4 "$TMP_BINARY" 2>/dev/null | xxd -p 2>/dev/null || od -A n -t x1 -N 4 "$TMP_BINARY" 2>/dev/null | tr -d ' \n')

if [ "$ELF_MAGIC" != "7f454c46" ]; then
    # Not an ELF - try `file` for a better error message
    FILE_DESC=$(file -b "$TMP_BINARY" 2>/dev/null || echo "不是 ELF 二进制文件")
    rm -f "$TMP_BINARY"
    fail "下载到的文件不是有效的二进制文件（${FILE_DESC}）。
下载地址可能返回了错误页面，请检查：
  ${DOWNLOAD_URL}

注意：已有的二进制文件（如有）未被改动。"
fi

FILE_SIZE=$(stat -c%s "$TMP_BINARY" 2>/dev/null || stat -f%z "$TMP_BINARY" 2>/dev/null || echo 0)
if [ "$FILE_SIZE" -lt 100000 ]; then
    rm -f "$TMP_BINARY"
    fail "下载到的文件太小（${FILE_SIZE} 字节），正常的二进制文件应有数 MB。

注意：已有的二进制文件（如有）未被改动。"
fi

# ---------- Atomic install: stop service, swap binary ----------
# We stop the service ONLY after the new binary is fully downloaded and
# validated. This guarantees a failed download or validation never leaves
# the node without a working binary.
#
# Why stop at all: writing over a running ELF fails with ETXTBSY
# ("Text file busy"). The download went to .tmp so we avoided that during
# curl, but we still stop before the swap so the old binary releases cleanly
# and the new one starts from a known state.
if systemctl list-unit-files 2>/dev/null | grep -q "^${SERVICE_NAME}\.service"; then
    if systemctl is-active --quiet "$SERVICE_NAME"; then
        info "正在停止已有的 ${SERVICE_NAME} 服务以替换二进制 ..."
        systemctl stop "$SERVICE_NAME" || warn "systemctl stop 返回非零（继续执行）"
    else
        info "检测到已有的 ${SERVICE_NAME} 服务，但当前未运行。"
    fi
else
    info "未检测到已有的 ${SERVICE_NAME} 服务（全新安装）。"
fi

# mv -f on the same filesystem is a single rename(2) syscall: atomic and
# never partial. The old running binary (if any) keeps its inode alive for
# the already-open file descriptors, so this cannot corrupt anything.
mv -f "$TMP_BINARY" "$BINARY"
chmod +x "$BINARY"
info "二进制文件已安装：${BINARY}（$(( FILE_SIZE / 1024 / 1024 )) MB，ELF ${ARCH}）"

fi  # end ALREADY_AT_VERSION skip (binary download/swap)

# ---------- Write start.sh ----------
# v1.2.12: start.sh works from ITS OWN install dir. It used to cd into (and
# source relay-node.env from) a hardcoded /opt/relay-node, so an instance
# installed with -s ran from the default instance's directory.
START_SH="${INSTALL_DIR}/start.sh"
info "正在写入启动脚本：$START_SH"
write_start_sh "$START_SH" "$INSTALL_DIR" "$PANEL_URL" "$NODE_TOKEN"
chmod 700 "$START_SH"

# Safety check: make sure /dev/fd did not leak into the file.
if grep -q '/dev/fd' "$START_SH" 2>/dev/null; then
    fail "start.sh 生成异常（包含 /dev/fd），已中止。"
fi

# Write an example env file if one doesn't exist (don't overwrite an existing
# one — the operator may have configured it).
ENV_FILE="${INSTALL_DIR}/relay-node.env"
if [ ! -f "$ENV_FILE" ]; then
    info "正在写入示例环境文件：$ENV_FILE（可编辑它来调整监听 / 出口 / 优雅停机）"
    cat > "$ENV_FILE" <<'ENVEOF'
# relay-node optional environment. start.sh sources this file (set -a), so any
# variable set here is exported to relay-node. All values below are commented:
# the defaults already enable IPv4+IPv6 listening with system-routed egress.

# ── v1.0.5: dual-stack inbound listen (TCP/UDP) ──
# By default every rule listens on BOTH 0.0.0.0 and :: (separate sockets, the
# IPv6 one is IPV6_V6ONLY). Set a family's variable EMPTY to disable it.
#   LISTEN_IPV4=0.0.0.0      # empty → IPv4 disabled (IPv6-only node)
#   LISTEN_IPV6=::           # empty → IPv6 disabled (IPv4-only node)

# ── v1.0.5: IPv4 outbound egress for multi-NIC servers ──
# When inbound (e.g. public IPv6 on ens19) and outbound (e.g. IPv4 via ens18)
# use different interfaces, force the source so connections leave the right NIC.
# Priority: OUTBOUND_BIND_IPV4 > OUTBOUND_INTERFACE > auto (system routing).
# The example values below are ILLUSTRATIVE — use your own server's NIC/address.
#   OUTBOUND_INTERFACE=ens18         # node resolves this NIC's IPv4 to bind
#   OUTBOUND_BIND_IPV4=10.0.2.61     # or pin the exact source IPv4 (overrides above)

# ── v1.2.1: public-IP detection endpoints ──
# The node does NOT read its own NIC: it asks an external service what source
# address the outside sees, which is what makes a NAT'd host (private NIC IP,
# mapped elastic IP) report the right address. The answer becomes the IP and
# country flag shown on the panel; failure shows "-" and never affects
# forwarding. Re-checked every 30 minutes, so restart to apply a change.
#
# Override only if the defaults are unreachable from this server. Whatever you
# point these at MUST return a BARE IP and MUST be family-pinned — the node
# discards an answer from the wrong family, so a dual-stack endpoint (one that
# replies with whichever family you connected over) leaves the address blank on
# dual-stack hosts. Test with: curl -s --max-time 5 <url>
#   PUBLIC_IPV4_CHECK_URL=https://ipv4.icanhazip.com
#   PUBLIC_IPV6_CHECK_URL=https://ipv6.icanhazip.com

# ── v1.2.5: graceful shutdown ──
# On `systemctl stop` / `restart` or a one-click upgrade, the node stops
# accepting, reports the traffic counted so far, then waits up to this many
# seconds for open TCP connections to finish before exiting (it exits at once
# when none are open). New connections are refused during the wait, so keep it
# short. Long-lived connections (tunnels, VPNs) are still cut when it ends.
# 0 = no wait (the traffic report still runs). Default 5, maximum 60.
#   SHUTDOWN_DRAIN_SECS=5

# ── v1.2.6: UDP session limit ──
# Every UDP client address holds one socket until it has been idle for 60 s.
# New sessions beyond this many (all rules together) are refused, so a flood of
# forged source addresses cannot use up the node's file descriptors and stop
# every rule. TCP and UDP share one budget of file descriptors (the service's
# LimitNOFILE minus a reserve); UDP may use at most half of it: 30720 sessions
# with LimitNOFILE=65536. This setting can only LOWER that cap; a larger value
# is clamped. For more UDP sessions, raise LimitNOFILE in the service file.
#   UDP_MAX_SESSIONS=30720
#
# One source address may hold at most this many UDP sessions (all rules
# together; IPv6 sources are counted per /64), so a single machine cannot fill
# the limit above. Raise it if many real clients share one address (NAT).
#   UDP_MAX_SESSIONS_PER_IP=1024
ENVEOF
    chmod 600 "$ENV_FILE"
fi

# ---------- Write systemd service ----------
SERVICE_FILE="/etc/systemd/system/${SERVICE_NAME}.service"
info "正在写入 systemd 服务：$SERVICE_FILE"
cat > "$SERVICE_FILE" <<SVCEOF
[Unit]
Description=RelayNode forwarding service
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory=${INSTALL_DIR}
ExecStart=/bin/bash ${START_SH}
Restart=always
RestartSec=3
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
SVCEOF

# ---------- Enable and start ----------
info "正在启用并启动 ${SERVICE_NAME} ..."
systemctl daemon-reload
systemctl enable "$SERVICE_NAME"
# restart handles both fresh start and post-upgrade start.
systemctl restart "$SERVICE_NAME"

# ---------- Verify ----------
sleep 2
if systemctl is-active --quiet "$SERVICE_NAME"; then
    info "服务 ${SERVICE_NAME} 已运行。"
else
    warn "服务 ${SERVICE_NAME} 启动失败，最近日志："
    echo "---"
    journalctl -u "$SERVICE_NAME" --no-pager -n 50 2>/dev/null || echo "（journalctl 不可用）"
    echo "---"
fi

# ---------- Done ----------
echo ""
info "=========================================="
info " relay-node 安装成功！"
info "=========================================="
echo ""
echo "  服务名:     ${SERVICE_NAME}"
echo "  程序:       ${BINARY}"
echo "  版本:       v${TARGET_VERSION}"
echo "  面板:       ${PANEL_URL}"
echo ""
echo "  查看日志:   journalctl -u ${SERVICE_NAME} -f"
echo "  服务状态:   systemctl status ${SERVICE_NAME}"
echo "  停止:       systemctl stop ${SERVICE_NAME}"
echo "  重启:       systemctl restart ${SERVICE_NAME}"
echo "  升级:       用同样的 -t/-u 参数重新运行本安装脚本"
echo "  卸载:       systemctl disable --now ${SERVICE_NAME}; rm -f ${SERVICE_FILE}; rm -rf ${INSTALL_DIR}"
echo ""
