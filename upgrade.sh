#!/usr/bin/env bash
#
# RelayPanel 一键升级脚本（面板）
#
# 把已安装的 RelayPanel 仓库快进到 GitHub main 的最新提交，然后调用 deploy.sh
# 重新部署（拉取最新预构建镜像或本地源码构建），最后做面板健康检查。
#
# 用法：
#   sudo ./upgrade.sh                          # 在仓库目录内直接运行
#   sudo bash /opt/relay-panel-bblb/upgrade.sh
#   curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/upgrade.sh | sudo bash
#
# 选项：
#   -d, --dir DIR      指定安装目录（默认：脚本所在仓库目录；经 curl 管道运行时为 /opt/relay-panel-bblb）
#       --build-local  本地源码构建（等价于 RELAYPANEL_BUILD_LOCAL=1）
#       --node         同时在本机启动 node 容器（等价于 RELAYPANEL_WITH_NODE=1）
#   -h, --help         显示本帮助
#
# 说明：
#   - 升级只做快进（fast-forward），不会创建合并提交。本地有未提交修改或历史与
#     GitHub 分叉时会中止并保持原样。
#   - 直连 GitHub 慢或被拦截时，会自动尝试公共下载镜像；镜像内容必须能对上
#     GitHub 自己报告的提交 ID 才会被接受（见 scripts/mirror-lib.sh 的信任模型）。
#   - 升级不会修改数据库和 .env。需要回滚时，可在面板右上角「更新」里回滚到上一版本。
#
set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

info()  { echo -e "${GREEN}[信息]${NC}  $*"; }
warn()  { echo -e "${YELLOW}[警告]${NC}  $*"; }
fail()  { echo -e "${RED}[错误]${NC}  $*"; exit 1; }

usage() {
    cat <<'EOF'
RelayPanel 一键升级脚本

用法:
  sudo ./upgrade.sh
  sudo bash /opt/relay-panel-bblb/upgrade.sh
  curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/upgrade.sh | sudo bash

选项:
  -d, --dir DIR      指定安装目录（默认：脚本所在的仓库目录；经 curl 管道运行时为 /opt/relay-panel-bblb）
      --build-local  本地源码构建（等价于 RELAYPANEL_BUILD_LOCAL=1）
      --node         同时在本机启动 node 容器（等价于 RELAYPANEL_WITH_NODE=1）
  -h, --help         显示本帮助

说明:
  - 只做快进升级，不会创建合并提交；本地有未提交修改或历史分叉时会中止。
  - GitHub 直连失败时会自动尝试下载镜像，镜像返回的提交必须与 GitHub 报告的一致。
  - 升级后自动调用 deploy.sh 重启面板并做健康检查。
EOF
}

INSTALL_DIR=""
BUILD_LOCAL="${RELAYPANEL_BUILD_LOCAL:-0}"
WITH_NODE="${RELAYPANEL_WITH_NODE:-0}"

# 脚本所在目录。经 curl ... | bash 运行（或交互式 source）时没有这个路径，
# 此时回退到默认安装目录。
SCRIPT_DIR=""
if [ -n "${BASH_SOURCE[0]:-}" ] && [ -f "${BASH_SOURCE[0]}" ]; then
    SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi

while [ $# -gt 0 ]; do
    case "$1" in
        -d|--dir)
            [ $# -ge 2 ] || fail "选项 $1 缺少参数值"
            INSTALL_DIR="$2"
            shift 2
            ;;
        --dir=*)
            INSTALL_DIR="${1#*=}"
            shift
            ;;
        --build-local)
            BUILD_LOCAL=1
            shift
            ;;
        --node)
            WITH_NODE=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            fail "未知选项：$1（可用 --help 查看帮助）"
            ;;
    esac
done

if [ "$(uname -s)" != "Linux" ]; then
    fail "本升级脚本仅支持 Linux，当前系统：$(uname -s)"
fi
if [ "$(id -u)" -ne 0 ]; then
    fail "请使用 root 身份运行：sudo bash upgrade.sh"
fi

if [ -z "$INSTALL_DIR" ]; then
    if [ -n "$SCRIPT_DIR" ] && [ -f "$SCRIPT_DIR/deploy.sh" ] && [ -d "$SCRIPT_DIR/.git" ]; then
        INSTALL_DIR="$SCRIPT_DIR"
    else
        INSTALL_DIR="${RELAYPANEL_INSTALL_DIR:-/opt/relay-panel-bblb}"
    fi
fi

if [ ! -d "$INSTALL_DIR" ]; then
    fail "未找到安装目录 ${INSTALL_DIR}。请先运行一键安装脚本：curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/install.sh | sudo bash"
fi
INSTALL_DIR="$(cd "$INSTALL_DIR" && pwd)"
if [ ! -d "$INSTALL_DIR/.git" ]; then
    fail "${INSTALL_DIR} 不是 git 仓库，无法升级。请确认这是通过 install.sh 或 git clone 安装的目录。"
fi
if [ ! -f "$INSTALL_DIR/deploy.sh" ]; then
    fail "在 ${INSTALL_DIR} 中未找到 deploy.sh，仓库可能不完整。"
fi
if [ ! -f "$INSTALL_DIR/scripts/mirror-lib.sh" ]; then
    fail "在 ${INSTALL_DIR} 中未找到 scripts/mirror-lib.sh，仓库可能不完整。"
fi

cd "$INSTALL_DIR"

# 读取 crates/panel/Cargo.toml 里的版本号（只用于升级前后对比展示）。
panel_version() {
    sed -n 's/^version *= *"\([^"]*\)".*/\1/p' crates/panel/Cargo.toml 2>/dev/null | head -n1
}

GIT_RO=(git -c safe.directory="$INSTALL_DIR")
BEFORE_COMMIT="$("${GIT_RO[@]}" rev-parse --short HEAD 2>/dev/null || echo '?')"
BEFORE_VERSION="$(panel_version)"

# 下载加速库：rp_git_update 只做快进，提交 ID 取自 GitHub 直连，镜像必须交付同一个提交。
rp_say() { info "$*"; }
RP_GIT=("${GIT_RO[@]}")
# shellcheck source=scripts/mirror-lib.sh
. scripts/mirror-lib.sh

info "正在升级 ${INSTALL_DIR} 到 main 最新版本 ..."
rc=0
rp_git_update || rc=$?
case "$rc" in
    0) ;;
    1) fail "无法从 GitHub 获取最新代码（直连与下载镜像均失败）。仓库未做任何修改，请检查网络后重试。" ;;
    2) fail "仓库无法快进到最新版本（本地有未提交修改，或本地历史与 GitHub 分叉）。请先清理 ${INSTALL_DIR} 的本地改动后重试；仓库保持原样。" ;;
    *) fail "更新仓库时发生未知错误（返回码 $rc）。仓库未被修改。" ;;
esac

AFTER_COMMIT="$("${GIT_RO[@]}" rev-parse --short HEAD 2>/dev/null || echo '?')"
AFTER_VERSION="$(panel_version)"
if [ "$BEFORE_COMMIT" = "$AFTER_COMMIT" ]; then
    info "代码已是最新：${AFTER_COMMIT}（版本 ${AFTER_VERSION:-未知}），将继续重新部署以应用当前版本 ..."
else
    info "代码已更新：${BEFORE_COMMIT}（${BEFORE_VERSION:-未知}）-> ${AFTER_COMMIT}（${AFTER_VERSION:-未知}）"
fi

# 如果 .env 固定了面板镜像标签，deploy.sh 仍会部署该固定版本；提前提醒。
if [ -f .env ]; then
    PINNED_TAG="$(grep -E '^RELAYPANEL_PANEL_TAG=' .env 2>/dev/null | tail -n1 | cut -d= -f2- | tr -d '\r"'"'" || true)"
    if [ -n "$PINNED_TAG" ]; then
        warn ".env 中固定了 RELAYPANEL_PANEL_TAG=${PINNED_TAG}，本次仍会部署该固定版本；要升级到最新版请先从 .env 移除它。"
    fi
fi

chmod +x deploy.sh
export RELAYPANEL_BUILD_LOCAL="$BUILD_LOCAL"
export RELAYPANEL_WITH_NODE="$WITH_NODE"
if [ "$RELAYPANEL_BUILD_LOCAL" = "1" ]; then
    info "开始部署（本地源码构建）..."
else
    info "开始部署（GHCR 预构建镜像模式）..."
fi
exec ./deploy.sh "$INSTALL_DIR"