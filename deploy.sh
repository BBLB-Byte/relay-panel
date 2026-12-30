#!/usr/bin/env bash
#
# RelayPanel one-click deployment script for Linux (Debian/Ubuntu).
#
# Usage:
#   ./deploy.sh              # pull pre-built images from GHCR (fast, default)
#   ./deploy.sh /path/to/dir # same, but use the given repo directory
#   RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
#                            # build from source instead of pulling images
#
# What it does:
#   1. Checks Docker + docker compose are installed (installs via get.docker.com if not)
#   2. Generates JWT_SECRET + PANEL_KEY into .env (skips if .env already exists)
#   3. Pulls pre-built images from GHCR, falling back to mirror registries where
#      GHCR / Docker Hub are slow or blocked (or builds from source if BUILD_LOCAL=1)
#   4. docker compose up -d
#   5. Waits for panel HTTP, then checks GET /api/v1/health (a real JSON health
#      probe — requires HTTP 200 + application/json + status:"ok" + a version).
#      Does NOT probe the default admin password (that was a needless login
#      attempt that could trip rate-limiting and never proved anything the
#      health endpoint doesn't already prove).
#
# NOTE: This script was accidentally emptied in commit b03ae7a (ASCII-only
# rewrite) and shipped empty through v0.1.7, which caused `./deploy.sh` to
# exit 0 without doing anything. Restored verbatim from cf1c193 in v0.1.8.
#
set -euo pipefail

REPO_DIR="${1:-$(cd "$(dirname "$0")" && pwd)}"
cd "$REPO_DIR"

GREEN='\033[0;32m'
YELLOW='\033[1;33m'
RED='\033[0;31m'
NC='\033[0m'

info()  { echo -e "${GREEN}[INFO]${NC}  $*"; }
warn()  { echo -e "${YELLOW}[WARN]${NC}  $*"; }
fail()  { echo -e "${RED}[FAIL]${NC}  $*"; exit 1; }

# Download acceleration: container images are pulled from ghcr.io / Docker Hub
# first and, where those are slow or blocked, from mirror registries (see
# scripts/mirror-lib.sh). Nothing to configure.
if [ ! -f scripts/mirror-lib.sh ]; then
    fail "未找到 scripts/mirror-lib.sh（${REPO_DIR}）。仓库可能不完整；请执行：git -C ${REPO_DIR} status 检查"
fi
rp_say() { info "$*"; }
# shellcheck source=scripts/mirror-lib.sh
. scripts/mirror-lib.sh

# v1.2.11: install the host half of the panel's one-click update (see
# scripts/panel-updater.sh). The panel only drops ./run/update-request; this
# systemd path unit notices it and runs the updater as root on the host, so the
# panel container never needs the Docker socket. Best-effort: without root or
# systemd the dashboard simply keeps pointing at the manual steps.
install_panel_updater() {
    local root; root="$(pwd)"
    if [ "$(id -u)" != "0" ]; then
        warn "当前不是 root 用户：未启用面板一键更新（可手动更新：git pull --quiet && ./deploy.sh）"
        return 0
    fi
    if ! command -v systemctl >/dev/null 2>&1 || [ ! -d /run/systemd/system ]; then
        warn "系统未运行 systemd：未启用面板一键更新（可手动更新：git pull --quiet && ./deploy.sh）"
        return 0
    fi
    cat > /etc/systemd/system/relaypanel-updater.service <<UNIT
[Unit]
Description=RelayPanel one-click update (requested from the panel)

[Service]
Type=oneshot
WorkingDirectory=${root}
ExecStart=/bin/bash ${root}/scripts/panel-updater.sh
TimeoutStartSec=1800
UNIT
    cat > /etc/systemd/system/relaypanel-updater.path <<UNIT
[Unit]
Description=Watch for a RelayPanel update request

[Path]
PathExists=${root}/run/update-request
Unit=relaypanel-updater.service

[Install]
WantedBy=multi-user.target
UNIT
    cat > /etc/systemd/system/relaypanel-rollback.path <<UNIT
[Unit]
Description=Watch for a RelayPanel rollback request

[Path]
PathExists=${root}/run/rollback-request
Unit=relaypanel-updater.service

[Install]
WantedBy=multi-user.target
UNIT
    if ! { systemctl daemon-reload && systemctl enable --now relaypanel-updater.path relaypanel-rollback.path >/dev/null 2>&1; }; then
        warn "无法启用面板更新监听单元，一键更新 / 回滚功能不可用"
        return 0
    fi
    # ./run is writable by the panel container: write via a fresh temp file and
    # rename, so a planted symlink is replaced rather than followed.
    local tmp; tmp="$(mktemp "${root}/run/.ready.XXXXXX")" || return 0
    echo '{"version":1}' > "$tmp" && chmod 644 "$tmp" && mv -f "$tmp" "${root}/run/updater-ready"
    info "已启用面板一键更新（relaypanel-updater.path）"
}

# Read a single KEY's value from .env WITHOUT sourcing it. Sourcing (`. ./.env`)
# executes the file as shell, so a value containing &, $(...), backticks, spaces
# or quotes — all legal in a PostgreSQL DSN like
# `postgres://u:p@h/db?sslmode=require&application_name=relaypanel` — would be
# interpreted (or even executed) instead of read literally. We grep the last
# matching KEY=VALUE line and strip the key prefix plus one optional layer of
# surrounding quotes. Prints nothing if the key is absent.
env_get() {
    key="$1"
    [ -f .env ] || return 0
    line=$(grep -E "^${key}=" .env 2>/dev/null | tail -n1) || return 0
    [ -n "$line" ] || return 0
    val="${line#"${key}="}"
    case "$val" in
        \"*\") val="${val#\"}"; val="${val%\"}" ;;
        \'*\') val="${val#\'}"; val="${val%\'}" ;;
    esac
    printf '%s' "$val"
}

# Redact the password in a postgres:// URL for safe logging:
#   postgres://user:secret@host:5432/db?x=1 -> postgres://user:***@host:5432/db?x=1
# Never print a raw DATABASE_URL — it carries credentials that would otherwise
# land in terminal scrollback and CI logs.
redact_url() {
    printf '%s' "$1" | sed -E 's#(://[^:/@]+:)[^@]*@#\1***@#'
}

validate_admin_username() {
    [[ "$1" =~ ^[A-Za-z0-9_]{1,64}$ ]]
}

validate_admin_password() {
    local bytes
    case "$1" in
        *$'\n'*|*$'\r'*) return 1 ;;
    esac
    bytes=$(printf '%s' "$1" | wc -c | tr -d '[:space:]')
    [ "$bytes" -ge 8 ] && [ "$bytes" -le 72 ]
}

collect_fresh_admin_credentials() {
    # Open the controlling terminal when the script arrives on stdin (for
    # example: curl ... | sudo bash), so prompts still work.
    if [ ! -t 0 ] && [ -r /dev/tty ]; then
        exec < /dev/tty || true
    fi

    if [ -t 0 ]; then
        if [ -z "${ADMIN_USERNAME:-}" ]; then
            printf "管理员用户名 [admin]: "
            IFS= read -r ADMIN_USERNAME || ADMIN_USERNAME=""
            ADMIN_USERNAME="${ADMIN_USERNAME:-admin}"
        fi
        if [ -z "${ADMIN_INITIAL_PASSWORD:-}" ]; then
            echo "管理员密码（8-72 字节；留空则自动生成随机密码）"
            while :; do
                printf "管理员密码: "
                IFS= read -rs ADMIN_INITIAL_PASSWORD || ADMIN_INITIAL_PASSWORD=""
                echo
                if [ -z "$ADMIN_INITIAL_PASSWORD" ]; then
                    break
                fi
                if ! validate_admin_password "$ADMIN_INITIAL_PASSWORD"; then
                    warn "管理员密码必须为 8-72 字节，且不能包含换行，请重试"
                    ADMIN_INITIAL_PASSWORD=""
                    continue
                fi
                printf "再次输入管理员密码: "
                IFS= read -rs ADMIN_PASSWORD_CONFIRM || ADMIN_PASSWORD_CONFIRM=""
                echo
                if [ "$ADMIN_INITIAL_PASSWORD" != "$ADMIN_PASSWORD_CONFIRM" ]; then
                    warn "两次输入的密码不一致，请重试"
                    ADMIN_INITIAL_PASSWORD=""
                    continue
                fi
                break
            done
            unset ADMIN_PASSWORD_CONFIRM
        fi
    fi

    ADMIN_USERNAME="${ADMIN_USERNAME:-admin}"
    if ! validate_admin_username "$ADMIN_USERNAME"; then
        fail "管理员用户名无效：必须为 1-64 位 ASCII 字母、数字或下划线"
    fi
    if [ -n "${ADMIN_INITIAL_PASSWORD:-}" ] && ! validate_admin_password "$ADMIN_INITIAL_PASSWORD"; then
        fail "管理员密码无效：必须为 8-72 字节且不能包含换行"
    fi

    export ADMIN_USERNAME
    if [ -n "${ADMIN_INITIAL_PASSWORD:-}" ]; then
        export ADMIN_INITIAL_PASSWORD
    else
        unset ADMIN_INITIAL_PASSWORD
    fi
}

# ---------- 1. Docker ----------
if ! command -v docker >/dev/null 2>&1; then
    info "未检测到 Docker，正在通过 get.docker.com 安装 ..."
    curl -fsSL https://get.docker.com | sh
    systemctl enable --now docker
    usermod -aG docker "$USER" 2>/dev/null || true
    warn "Docker 已安装完成，用户组变更可能需要重新登录后生效。"
fi

if ! docker compose version >/dev/null 2>&1; then
    fail "未检测到 docker compose 插件，请先安装：apt-get install docker-compose-plugin"
fi
info "Docker 正常：$(docker --version)"

# ---------- 2. .env ----------
# FRESH_INSTALL distinguishes a brand-new install (no .env yet) from an upgrade
# (.env already present). Only fresh installs get the interactive database
# backend menu; upgrades keep whatever backend they already use, untouched.
if [ ! -f .env ]; then
    FRESH_INSTALL=1
    collect_fresh_admin_credentials
    info "正在生成密钥并写入 .env ..."
    JWT_SECRET=$(openssl rand -hex 32)
    PANEL_KEY=$(openssl rand -hex 16)
    cat > .env <<EOF
JWT_SECRET=${JWT_SECRET}
PANEL_KEY=${PANEL_KEY}
NODE_TOKEN=change-me-after-creating-a-group
ADMIN_USERNAME=${ADMIN_USERNAME}
EOF
    chmod 600 .env
    info ".env 已创建（权限 600）"
else
    FRESH_INSTALL=0
    warn ".env 已存在，跳过密钥生成"
    # v1.2.12: the panel refuses to start with a JWT_SECRET shorter than 32
    # bytes (it is brute-forceable offline from any issued token). Replace a
    # short one here, so an upgrade — including the unattended one-click panel
    # update, which runs this script — cannot leave the panel down. The cost is
    # that everyone has to log in again once.
    current_jwt=$(grep -m1 '^JWT_SECRET=' .env | cut -d= -f2- | tr -d '\r' || true)
    current_jwt=${current_jwt#[\"\']}; current_jwt=${current_jwt%[\"\']}
    if [ "${#current_jwt}" -lt 32 ]; then
        new_jwt=$(openssl rand -hex 32)
        if grep -q '^JWT_SECRET=' .env; then
            sed -i "s|^JWT_SECRET=.*|JWT_SECRET=${new_jwt}|" .env
        else
            printf 'JWT_SECRET=%s\n' "$new_jwt" >> .env
        fi
        warn ".env 中的 JWT_SECRET 缺失或不足 32 字符，已替换为新的随机密钥（所有登录会话需重新登录）"
    fi
    unset current_jwt new_jwt
fi

# ---------- 2b. Database backend resolution ----------
# The interactive backend MENU is shown ONLY on a brand-new install. Upgrades
# keep whatever backend they already use, untouched, and never see a switch
# option (switching SQLite<->PostgreSQL requires a manual stop + data migration
# by the operator, by design).
#
# Resolution precedence:
#   (A) DATABASE_URL from the environment (CI / pre-configured)  — used as-is
#   (B) Upgrade (.env already existed before this run):
#         1. DATABASE_URL stored in .env
#         2. Legacy DATABASE_PATH (pre-v0.4.3) — wrapped into a sqlite: URL at
#            the SAME location (the data file is never moved)
#         3. Neither present — pre-v0.4.3 default SQLite path
#       In all upgrade cases: no prompt, DATABASE_URL/RELAYPANEL_DB_MODE are
#       left unchanged, and one concise "(unchanged)" line is printed.
#   (C) Fresh install: interactive menu via /dev/tty (works under curl|bash),
#       or SQLite default when there is no terminal.
#
# Security boundaries:
#   - Upgrades NEVER offer to switch backends.
#   - PostgreSQL connectivity failure is fatal (handled in 2c) — never fall
#     back to SQLite.
#   - .env is never sourced (special chars in a DSN would break or execute).
#   - PostgreSQL URLs are redacted before logging (see redact_url).

# Human-readable backend label for the concise upgrade message.
db_backend_label() {
    case "${RELAYPANEL_DB_MODE:-}" in
        embedded-postgres) printf 'PostgreSQL（内置容器）' ;;
        external-postgres) printf 'PostgreSQL（外部）' ;;
        *)
            case "${1:-}" in
                postgres://*|postgresql://*) printf 'PostgreSQL' ;;
                *) printf 'SQLite' ;;
            esac
            ;;
    esac
}

if [ -n "${DATABASE_URL:-}" ]; then
    # (A) Provided by the environment — authoritative, used as-is.
    info "已通过环境变量提供 DATABASE_URL，将直接使用"
    # Fill RELAYPANEL_DB_MODE from .env only if the caller didn't set it; never
    # touch the caller's DATABASE_URL.
    if [ -z "${RELAYPANEL_DB_MODE:-}" ]; then
        RELAYPANEL_DB_MODE="$(env_get RELAYPANEL_DB_MODE)"
    fi
    if ! grep -q '^DATABASE_URL=' .env 2>/dev/null; then
        cat >> .env <<EOF
DATABASE_URL=${DATABASE_URL}
EOF
        chmod 600 .env
    fi
elif [ "$FRESH_INSTALL" = "0" ]; then
    # (B) Upgrade — detect and keep the existing backend. Never prompt.
    if grep -q '^DATABASE_URL=' .env 2>/dev/null; then
        DATABASE_URL="$(env_get DATABASE_URL)"
        RELAYPANEL_DB_MODE="${RELAYPANEL_DB_MODE:-$(env_get RELAYPANEL_DB_MODE)}"
    elif grep -q '^DATABASE_PATH=' .env 2>/dev/null; then
        # Legacy pre-v0.4.3 config: wrap DATABASE_PATH into a sqlite: URL at the
        # SAME location. We must NOT relocate the existing data file.
        _LEGACY_PATH="$(env_get DATABASE_PATH)"
        DATABASE_URL="sqlite:${_LEGACY_PATH}?mode=rwc"
        cat >> .env <<EOF
DATABASE_URL=${DATABASE_URL}
EOF
        chmod 600 .env
    else
        # No backend recorded at all — the pre-v0.4.3 default was SQLite here.
        DATABASE_URL="sqlite:/app/data/data.db?mode=rwc"
        cat >> .env <<EOF
DATABASE_URL=${DATABASE_URL}
EOF
        chmod 600 .env
    fi
    info "检测到已有安装。"
    info "数据库后端：$(db_backend_label "$DATABASE_URL")（保持不变）"
else
    # (C) Fresh install — interactive menu if we have a terminal.
    if [ -t 0 ] || [ -t 1 ]; then
        # Attach a terminal so prompts work even under curl|bash.
        exec < /dev/tty || true
    fi

    if [ -t 0 ]; then
        echo ""
        info "请选择数据库后端"
        echo "  1) SQLite（默认，零配置）"
        echo "  2) PostgreSQL（内置 Docker 容器）"
        echo ""
        printf "请选择 [1-2]（默认 1）: "
        read -r DB_CHOICE
        DB_CHOICE="${DB_CHOICE:-1}"

        case "$DB_CHOICE" in
            1)
                info "已选择：SQLite"
                DATABASE_URL="sqlite:/app/data/data.db?mode=rwc"
                ;;
            2)
                info "已选择：PostgreSQL（内置 Docker 容器）"
                # v1.0.7 fix: set the SHELL var (not just .env) so this same run's
                # pre-flight (2c) and profile decision (step 3) actually start the
                # postgres container + add --profile postgres. Without this, a fresh
                # interactive PG install wrote embedded-postgres to .env but left the
                # shell var empty, so postgres never started and the panel crash-looped
                # ("Panel did not become reachable") trying to resolve host `postgres`.
                RELAYPANEL_DB_MODE=embedded-postgres
                printf "  数据库名 [relaypanel]: "
                read -r PG_DB
                PG_DB="${PG_DB:-relaypanel}"
                printf "  用户名 [relaypanel]: "
                read -r PG_USER
                PG_USER="${PG_USER:-relaypanel}"
                # Auto-generate a hex password to avoid URL-escaping issues.
                PG_PASS=$(openssl rand -hex 16)
                echo "  密码（自动生成）：${PG_PASS}"
                DATABASE_URL="postgres://${PG_USER}:${PG_PASS}@postgres:5432/${PG_DB}"
                cat >> .env <<EOF
POSTGRES_DB=${PG_DB}
POSTGRES_USER=${PG_USER}
POSTGRES_PASSWORD=${PG_PASS}
RELAYPANEL_DB_MODE=embedded-postgres
EOF
                ;;
            *)
                fail "无效选择：$DB_CHOICE"
                ;;
        esac

        # Write DATABASE_URL into .env so future runs don't re-prompt.
        cat >> .env <<EOF
DATABASE_URL=${DATABASE_URL}
EOF
        chmod 600 .env
        info "DATABASE_URL 已写入 .env"
    else
        # No TTY — default to SQLite (e.g. curl|bash one-line install).
        info "未检测到交互终端，默认使用 SQLite"
        DATABASE_URL="sqlite:/app/data/data.db?mode=rwc"
        cat >> .env <<EOF
DATABASE_URL=${DATABASE_URL}
EOF
        chmod 600 .env
    fi
fi

# Export for compose.
export DATABASE_URL

# ---------- 2c. Database connectivity pre-flight (v0.4.3) ----------
# Before starting the panel, verify the database is reachable.
# Failure here is fatal — we never fall back to SQLite.
case "${RELAYPANEL_DB_MODE:-}" in
    embedded-postgres)
        # Start postgres container first, wait for healthy, then start panel.
        info "正在启动内置 PostgreSQL 容器 ..."
        # Determine which compose file we'll use (same logic as step 3).
        if [ "${RELAYPANEL_BUILD_LOCAL:-0}" = "1" ]; then
            _PRE_COMPOSE="docker-compose.yaml"
        elif [ -f "docker-compose.release.yaml" ]; then
            _PRE_COMPOSE="docker-compose.release.yaml"
        else
            _PRE_COMPOSE="docker-compose.yaml"
        fi
        # Fetch the image through the registry mirrors first, so that `up`
        # below finds it locally instead of waiting on a slow registry.
        _pg_image="$(docker compose -f "$_PRE_COMPOSE" --profile postgres config --images 2>/dev/null \
            | grep -E '(^|/)postgres:' | head -n1 || true)"
        if [ -n "$_pg_image" ] && ! rp_pull_image "$_pg_image"; then
            warn "无法从任何镜像源拉取 ${_pg_image}，将尝试交给 compose 直接拉取。"
        fi
        unset _pg_image
        docker compose -f "$_PRE_COMPOSE" --profile postgres up -d postgres

        info "正在等待 PostgreSQL 就绪 ..."
        for i in $(seq 1 30); do
            HEALTH=$(docker inspect --format='{{.State.Health.Status}}' \
                "$(docker compose -f "$_PRE_COMPOSE" ps -q postgres 2>/dev/null)" 2>/dev/null || echo "unknown")
            if [ "$HEALTH" = "healthy" ]; then
                info "PostgreSQL 已就绪"
                break
            fi
            sleep 2
            if [ "$i" -eq 30 ]; then
                fail "PostgreSQL 在 60 秒内未就绪，请查看日志：docker compose -f $_PRE_COMPOSE logs postgres"
            fi
        done
        ;;
    external-postgres)
        # Verify connectivity with a real psql query (not just pg_isready).
        # We use a temporary postgres container on the same compose network
        # so the user doesn't need psql installed on the host.
        info "正在验证外部 PostgreSQL 连接 ..."
        if ! rp_pull_image postgres:16-alpine; then
            warn "无法从任何镜像源拉取 postgres:16-alpine，如有本地镜像将直接使用。"
        fi
        if ! docker run --rm --network host \
            postgres:16-alpine \
            psql "${DATABASE_URL}" -v ON_ERROR_STOP=1 -c "SELECT 1" >/dev/null 2>&1; then
            fail "无法连接外部 PostgreSQL：$(redact_url "${DATABASE_URL}")，请检查主机、端口、用户名、密码和数据库名。"
        fi
        info "外部 PostgreSQL 连接正常"
        ;;
    *)
        # SQLite — nothing to pre-flight.
        ;;
esac

# ---------- 2d. Port pre-flight helper ----------
# Check whether a host port is already in use. Uses the first available tool
# (ss, lsof, netstat). Returns 0 if the port is free, 1 if in use, 2 if no
# tool is available (skip check with a warning).
port_in_use() {
    local port="$1"
    if command -v ss >/dev/null 2>&1; then
        ss -tlnp 2>/dev/null | grep -qE "LISTEN.*:${port}\b" && return 0 || return 1
    elif command -v lsof >/dev/null 2>&1; then
        lsof -iTCP:"${port}" -sTCP:LISTEN -nP 2>/dev/null | grep -q . && return 0 || return 1
    elif command -v netstat >/dev/null 2>&1; then
        netstat -tlnp 2>/dev/null | grep -qE ":${port}\b" && return 0 || return 1
    else
        return 2
    fi
}

# ---------- 2e. Web mode resolution ----------
# Like the database backend, web mode is resolved once and persisted in .env.
# Upgrades keep whatever mode they already use; fresh installs get an
# interactive menu (or direct default when there is no terminal).
#
# Modes:
#   direct         — panel publishes 0.0.0.0:9851 (public, default)
#   reverse-proxy  — panel binds 127.0.0.1:9851 by default (same-host proxy)
#   caddy          — Compose Caddy handles TLS on 80/443, panel localhost only
#
# Resolution precedence:
#   (A) RELAYPANEL_WEB_MODE from the environment (CI / pre-configured)
#   (B) Upgrade (.env already existed): read RELAYPANEL_WEB_MODE from .env,
#       default to "direct" if not present (pre-v0.4.5 compat).
#   (C) Fresh install: interactive menu, or "direct" default without TTY.

web_mode_label() {
    case "${1:-}" in
        reverse-proxy) printf '反向代理（外部）' ;;
        caddy)         printf 'Caddy（自动 HTTPS + 域名）' ;;
        *)             printf '直连（公网端口）' ;;
    esac
}

# Validate a domain name: reject empty, localhost, bare IPs, schemes, paths,
# spaces, and obviously invalid strings. This is a practical ACME sanity check,
# not a full RFC parser.
is_plausible_domain() {
    local d="$1"
    [ -n "$d" ] || return 1
    case "$d" in
        *://*|*/*|*\ *|localhost) return 1 ;;
    esac
    if echo "$d" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$'; then
        return 1
    fi
    if echo "$d" | grep -qE '^[0-9a-fA-F:]+:[0-9a-fA-F:]+$'; then
        return 1
    fi
    echo "$d" | grep -qE '^[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?(\.[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?)+$'
}

# Persist a KEY=VALUE into .env, replacing an existing line if present and
# appending otherwise. This avoids duplicate keys across repeated deploy runs.
env_set() {
    local key="$1" value="$2" found=0
    if [ -f .env ]; then
        while IFS= read -r line || [ -n "$line" ]; do
            case "$line" in
                "${key}="*)
                    printf '%s=%s\n' "$key" "$value"
                    found=1
                    ;;
                *)
                    printf '%s\n' "$line"
                    ;;
            esac
        done < .env > .env.tmp
        if [ "$found" -eq 0 ]; then
            printf '%s=%s\n' "$key" "$value" >> .env.tmp
        fi
        mv .env.tmp .env
    else
        printf '%s=%s\n' "$key" "$value" > .env
    fi
    chmod 600 .env
}

# Always load persisted runtime values before deciding. Environment variables
# still take precedence, but upgrades must not lose .env values such as
# PUBLIC_PANEL_URL.
_web_mode_env="${RELAYPANEL_WEB_MODE:-}"
_saved_web_mode="$(env_get RELAYPANEL_WEB_MODE)"
_saved_domain="$(env_get RELAYPANEL_DOMAIN)"
_saved_public_url="$(env_get PUBLIC_PANEL_URL)"
_saved_reverse_proxy_external="$(env_get REVERSE_PROXY_EXTERNAL)"
_saved_acme_email="$(env_get ACME_EMAIL)"

if [ -n "$_web_mode_env" ]; then
    case "$_web_mode_env" in
        direct|reverse-proxy|caddy) ;;
        *) fail "RELAYPANEL_WEB_MODE must be one of: direct, reverse-proxy, caddy (got '${_web_mode_env}')" ;;
    esac
    RELAYPANEL_WEB_MODE="$_web_mode_env"
    WEB_MODE_FROM_ENV=1
    info "RELAYPANEL_WEB_MODE=${RELAYPANEL_WEB_MODE}（来自环境变量）"
elif [ "$FRESH_INSTALL" = "0" ]; then
    RELAYPANEL_WEB_MODE="${_saved_web_mode:-direct}"
    info "访问方式：$(web_mode_label "$RELAYPANEL_WEB_MODE")（保持不变）"
else
    if [ -t 0 ] || [ -t 1 ]; then
        exec < /dev/tty || true
    fi

    if [ -t 0 ]; then
        echo ""
        info "请选择访问方式"
        echo "  1) 直连（默认）—— 面板端口 9851 对公网开放"
        echo "  2) 反向代理 —— 面板仅监听本机，由 Nginx / Caddy 对外提供访问"
        echo "  3) Caddy —— 由 Compose 管理 Caddy，自动申请 HTTPS 证书 + 自定义域名"
        echo ""
        printf "请选择 [1-3]（默认 1）: "
        read -r WEB_CHOICE
        WEB_CHOICE="${WEB_CHOICE:-1}"

        case "$WEB_CHOICE" in
            1) RELAYPANEL_WEB_MODE="direct" ;;
            2) RELAYPANEL_WEB_MODE="reverse-proxy" ;;
            3) RELAYPANEL_WEB_MODE="caddy" ;;
            *) fail "无效选择：$WEB_CHOICE" ;;
        esac

        if [ "$RELAYPANEL_WEB_MODE" = "reverse-proxy" ]; then
            if [ -n "${PUBLIC_PANEL_URL:-}" ]; then
                :
            elif [ -n "$_saved_public_url" ]; then
                PUBLIC_PANEL_URL="$_saved_public_url"
            fi
            if [ -z "${PUBLIC_PANEL_URL:-}" ]; then
                warn "未设置 PUBLIC_PANEL_URL。节点将使用浏览器访问面板时的地址；"
                warn "如果面板位于带域名的反向代理之后，请在 .env 中设置"
                warn "PUBLIC_PANEL_URL=https://你的域名 后重新运行。"
            fi
            if [ "${REVERSE_PROXY_EXTERNAL:-0}" = "1" ]; then
                warn "已选择跨服务器反向代理：面板端口将监听在 0.0.0.0:9851。"
                warn "请用防火墙（ufw / iptables）限制访问，只允许代理服务器连接面板。"
            fi
        fi

        if [ "$RELAYPANEL_WEB_MODE" = "caddy" ]; then
            printf "  域名（例如 panel.example.com）: "
            read -r RELAYPANEL_DOMAIN
            if ! is_plausible_domain "$RELAYPANEL_DOMAIN"; then
                fail "RELAYPANEL_DOMAIN='${RELAYPANEL_DOMAIN}' 必须是纯域名（例如 panel.example.com），不能包含协议头、路径、IP 或 localhost"
            fi
            env_set RELAYPANEL_DOMAIN "$RELAYPANEL_DOMAIN"

            printf "  ACME 邮箱（可选，用于接收 Let's Encrypt 通知）: "
            read -r ACME_EMAIL
            if [ -n "$ACME_EMAIL" ]; then
                env_set ACME_EMAIL "$ACME_EMAIL"
            fi

            if [ -n "${PUBLIC_PANEL_URL:-}" ]; then
                :
            elif [ -n "$_saved_public_url" ]; then
                PUBLIC_PANEL_URL="$_saved_public_url"
            else
                PUBLIC_PANEL_URL="https://${RELAYPANEL_DOMAIN}"
                env_set PUBLIC_PANEL_URL "$PUBLIC_PANEL_URL"
                info "PUBLIC_PANEL_URL 已自动设为 ${PUBLIC_PANEL_URL}"
            fi
        fi

        env_set RELAYPANEL_WEB_MODE "$RELAYPANEL_WEB_MODE"
        if [ "${REVERSE_PROXY_EXTERNAL:-0}" = "1" ]; then
            env_set REVERSE_PROXY_EXTERNAL "1"
        fi
        info "访问方式：$(web_mode_label "$RELAYPANEL_WEB_MODE")"
    else
        info "未检测到交互终端，默认使用直连模式"
        RELAYPANEL_WEB_MODE="direct"
        env_set RELAYPANEL_WEB_MODE "$RELAYPANEL_WEB_MODE"
    fi
fi

# Persist env-selected mode/domain/public URL so the next upgrade keeps the
# same behavior instead of falling back to direct mode.
if [ "${WEB_MODE_FROM_ENV:-0}" = "1" ]; then
    env_set RELAYPANEL_WEB_MODE "$RELAYPANEL_WEB_MODE"
    if [ "$RELAYPANEL_WEB_MODE" = "caddy" ] && [ -n "${RELAYPANEL_DOMAIN:-}" ]; then
        if ! is_plausible_domain "$RELAYPANEL_DOMAIN"; then
            fail "RELAYPANEL_DOMAIN='${RELAYPANEL_DOMAIN}' 必须是纯域名（例如 panel.example.com），不能包含协议头、路径、IP 或 localhost"
        fi
        env_set RELAYPANEL_DOMAIN "$RELAYPANEL_DOMAIN"
    fi
    if [ -n "${PUBLIC_PANEL_URL:-}" ]; then
        env_set PUBLIC_PANEL_URL "$PUBLIC_PANEL_URL"
    fi
    if [ -n "${ACME_EMAIL:-}" ]; then
        env_set ACME_EMAIL "$ACME_EMAIL"
    fi
    if [ -n "${REVERSE_PROXY_EXTERNAL:-}" ]; then
        env_set REVERSE_PROXY_EXTERNAL "$REVERSE_PROXY_EXTERNAL"
    fi
fi

# Resolve persisted Caddy domain and PUBLIC_PANEL_URL. Never overwrite an
# existing PUBLIC_PANEL_URL during upgrades.
if [ "$RELAYPANEL_WEB_MODE" = "caddy" ]; then
    RELAYPANEL_DOMAIN="${RELAYPANEL_DOMAIN:-${_saved_domain:-}}"
    if ! is_plausible_domain "$RELAYPANEL_DOMAIN"; then
        fail "RELAYPANEL_WEB_MODE=caddy 需要把 RELAYPANEL_DOMAIN 设置为纯域名（例如 panel.example.com）"
    fi
    if ! grep -q '^RELAYPANEL_DOMAIN=' .env 2>/dev/null; then
        env_set RELAYPANEL_DOMAIN "$RELAYPANEL_DOMAIN"
    fi
    if [ -z "${PUBLIC_PANEL_URL:-}" ] && [ -n "$_saved_public_url" ]; then
        PUBLIC_PANEL_URL="$_saved_public_url"
    fi
    if [ -z "${PUBLIC_PANEL_URL:-}" ]; then
        PUBLIC_PANEL_URL="https://${RELAYPANEL_DOMAIN}"
        env_set PUBLIC_PANEL_URL "$PUBLIC_PANEL_URL"
        info "PUBLIC_PANEL_URL 已自动设为 ${PUBLIC_PANEL_URL}"
    fi
    ACME_EMAIL="${ACME_EMAIL:-${_saved_acme_email:-}}"
fi

# Resolve PUBLIC_PANEL_URL for all modes so compose does not receive an empty
# value that would clobber a persisted .env setting during upgrades.
PUBLIC_PANEL_URL="${PUBLIC_PANEL_URL:-${_saved_public_url:-}}"

# Resolve optional ACME email so Compose receives the persisted value on Caddy
# upgrades. Caddyfile uses this value in its global ACME account settings.
ACME_EMAIL="${ACME_EMAIL:-${_saved_acme_email:-}}"
if [ -n "$ACME_EMAIL" ]; then
    CADDY_ACME_EMAIL_DIRECTIVE="email ${ACME_EMAIL}"
else
    CADDY_ACME_EMAIL_DIRECTIVE=""
fi

# Restore persisted separate-server reverse-proxy setting unless explicitly
# overridden by the current run.
if [ -z "${REVERSE_PROXY_EXTERNAL:-}" ] && [ -n "$_saved_reverse_proxy_external" ]; then
    REVERSE_PROXY_EXTERNAL="$_saved_reverse_proxy_external"
fi

# Set the panel port binding based on web mode.
case "${RELAYPANEL_WEB_MODE}:${REVERSE_PROXY_EXTERNAL:-0}" in
    reverse-proxy:1|direct:*) RELAYPANEL_PANEL_PORT_BINDING="0.0.0.0:9851" ;;
    *)                         RELAYPANEL_PANEL_PORT_BINDING="127.0.0.1:9851" ;;
esac
export RELAYPANEL_PANEL_PORT_BINDING
export RELAYPANEL_DOMAIN
export PUBLIC_PANEL_URL
export REVERSE_PROXY_EXTERNAL
export ACME_EMAIL
export CADDY_ACME_EMAIL_DIRECTIVE

# ---------- 2f. Port conflict pre-flight ----------
# Check that required host ports are free before starting containers.
# For Caddy mode, 80/443 conflicts are fatal because ACME HTTP/TLS
# challenges and HTTPS service cannot work without those ports.
_port_check_ok=1
case "$RELAYPANEL_WEB_MODE" in
    direct|reverse-proxy)
        if port_in_use 9851; then
            _rc=0
        else
            _rc=$?
        fi
        if [ "$_rc" -eq 0 ]; then
            warn "端口 9851 已被占用，面板可能无法启动。"
            _port_check_ok=0
        elif [ "$_rc" -eq 2 ]; then
            warn "无法检查 9851 端口（缺少 ss/lsof/netstat），跳过端口预检。"
        fi
        ;;
    caddy)
        for _p in 80 443; do
            if port_in_use "$_p"; then
                _rc=0
            else
                _rc=$?
            fi
            if [ "$_rc" -eq 0 ]; then
                fail "端口 $_p 已被占用。Caddy 模式需要 80/443 端口空闲以申请证书和提供 HTTPS，请停止占用该端口的服务，或改用反向代理模式。"
            elif [ "$_rc" -eq 2 ]; then
                warn "无法检查端口（缺少 ss/lsof/netstat），跳过端口预检。"
                break
            fi
        done
        if port_in_use 9851; then
            _rc=0
        else
            _rc=$?
        fi
        if [ "$_rc" -eq 0 ]; then
            warn "端口 9851 已被占用，面板可能无法启动。"
            _port_check_ok=0
        fi
        ;;
esac
if [ "$_port_check_ok" -eq 0 ]; then
    warn "有必需的端口被占用。如果部署失败，请停止占用端口的服务后重新运行 deploy.sh。"
fi

# ---------- 3. Decide: pre-built images vs source build + profiles ----------
RELEASE_COMPOSE="docker-compose.release.yaml"

# Profile arrays (replaces the old PROFILE_FLAGS string). Each array element
# is a separate --profile argument, avoiding whitespace/order bugs.
PROFILE_ARGS=()

# Node profile: off by default. Most deployments run relay-node on a separate
# server. Set RELAYPANEL_WITH_NODE=1 to also start the node container here.
if [ "${RELAYPANEL_WITH_NODE:-0}" = "1" ]; then
    info "RELAYPANEL_WITH_NODE=1：将同时启动节点容器"
    PROFILE_ARGS+=("--profile" "node")
    # Warn if NODE_TOKEN is still the placeholder — the node will 401.
    if [ "${NODE_TOKEN:-}" = "default-token" ] || [ "${NODE_TOKEN:-}" = "change-me-after-creating-a-group" ] || [ -z "${NODE_TOKEN:-}" ]; then
        warn "NODE_TOKEN 未设置或仍是占位值，节点容器会返回 401 未授权。"
        warn "请先在面板的「设备分组」创建入口分组，把令牌填入 .env 的 NODE_TOKEN 后重新运行 deploy.sh。"
    fi
fi

# PostgreSQL profile: if embedded-postgres was selected, include --profile postgres.
# The postgres container is already started in step 2c; this ensures compose
# knows about it when we start the panel.
if [ "${RELAYPANEL_DB_MODE:-}" = "embedded-postgres" ]; then
    PROFILE_ARGS+=("--profile" "postgres")
fi

# Caddy profile: if web mode is caddy, include --profile caddy.
if [ "$RELAYPANEL_WEB_MODE" = "caddy" ]; then
    PROFILE_ARGS+=("--profile" "caddy")
fi

if [ "${RELAYPANEL_BUILD_LOCAL:-0}" = "1" ]; then
    # User explicitly requested source build
    info "RELAYPANEL_BUILD_LOCAL=1：将从源码构建 ..."
    COMPOSE_FILE="docker-compose.yaml"
    COMPOSE_FLAGS="--build"
elif [ -f "$RELEASE_COMPOSE" ]; then
    # Default: pull pre-built images from GHCR (fast, no compilation).
    # The exact image version comes from docker-compose.release.yaml (e.g.
    # ghcr.io/bblb-byte/relay-panel-node:0.2.1), so bumping the tag there is
    # what rolls users forward.
    info "正在从 GHCR 拉取预构建镜像（网络慢或被拦截时会自动尝试镜像源）..."
    COMPOSE_FILE="$RELEASE_COMPOSE"
    COMPOSE_FLAGS=""
    # Only the services the active profiles enable are pulled. An image that
    # came from a mirror is tagged back to the name the compose file uses, so
    # `up -d` below finds it locally. If the image list cannot be read (return
    # 2), fall back to a plain `docker compose pull`.
    pull_rc=0
    rp_pull_compose_images -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" || pull_rc=$?
    if [ "$pull_rc" -eq 2 ]; then
        pull_rc=0
        docker compose -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" pull || pull_rc=1
    fi
    if [ "$pull_rc" -ne 0 ]; then
        fail "从 GHCR 及所有镜像源拉取镜像均失败。请检查网络，或改用源码构建：RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh"
    fi
    unset pull_rc
else
    # Fallback: no release compose file, build from source
    warn "未找到 docker-compose.release.yaml，改为从源码构建 ..."
    COMPOSE_FILE="docker-compose.yaml"
    COMPOSE_FLAGS="--build"
fi

# ---------- 3b. Back up the SQLite database before an upgrade ----------
# v1.2.12: `up -d` below replaces the panel with the new version, whose schema
# migrations run on start. Keep a copy from just before, as the one-click
# update always did (it runs this script with RELAYPANEL_BACKUP_DONE=1 after
# taking its own backup). PostgreSQL is not backed up here.
if [ "$FRESH_INSTALL" = "0" ] && [ "${RELAYPANEL_BACKUP_DONE:-0}" != "1" ] \
    && { [ -z "${RELAYPANEL_DB_MODE:-}" ] || [ "$RELAYPANEL_DB_MODE" = "sqlite" ]; }; then
    # Build a source image first, so the panel is not down for the compile.
    if [ "$COMPOSE_FLAGS" = "--build" ]; then
        info "正在构建镜像（随后重启面板）..."
        docker compose -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" build
        COMPOSE_FLAGS=""
    fi
    backup_rc=0
    backup_path="$(bash scripts/sqlite-backup.sh "$COMPOSE_FILE" "pre-deploy")" || backup_rc=$?
    case $backup_rc in
        0)
            info "数据库已备份到 backups/${backup_path##*/}（保留最近 5 份）"
            # The backup left the old panel stopped; see step 4.
            PANEL_STOPPED_FOR_BACKUP=1
            ;;
        3) info "No existing SQLite database found - skipping the backup" ;;
        *) fail "No usable database backup could be taken (the copy failed, or the panel could not be confirmed stopped), so nothing was changed and the old version stays in place. See the messages above; check free disk space and permissions on ./backups." ;;
    esac
    unset backup_rc backup_path
fi

# ---------- 4. Start ----------
# v1.2.11: shared with the panel container (./run -> /app/run) for the
# one-click update's request and status files.
mkdir -p run && chmod 755 run
info "正在启动服务（docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} up -d $COMPOSE_FLAGS）..."
if ! docker compose -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" up -d $COMPOSE_FLAGS; then
    # v1.2.12: the backup above stopped the old panel. If the new one could
    # not be started, bring the old container back rather than leaving the
    # panel down.
    if [ "${PANEL_STOPPED_FOR_BACKUP:-0}" = "1" ]; then
        warn "正在重新启动之前的面板容器 ..."
        docker compose -f "$COMPOSE_FILE" start panel || true
    fi
    fail "docker compose up 失败（见上方输出），请查看日志：docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} logs"
fi

# ---------- 5. Verify ----------
# Deployment success is decided by the CONTAINER + PORT + a real health
# endpoint, NOT by logging in as admin/admin123. Existing deployments have
# almost always changed the default password, so a 401 on the default login is
# a normal condition for an upgrade — it must NOT fail the deploy.
# (Regression: v0.2.x made the admin/admin123 login a hard FAIL, so every
# upgrade on a deployment that had changed its password reported FAIL even
# though the panel was running fine on :9851.)

info "正在等待面板可访问 ..."
for i in $(seq 1 30); do
    if curl -sf http://127.0.0.1:9851/ >/dev/null 2>&1; then
        info "面板已可访问（端口 9851）"
        break
    fi
    sleep 2
    if [ "$i" -eq 30 ]; then
        fail "面板在 60 秒内仍无法访问，请查看日志：docker compose -f $COMPOSE_FILE logs panel"
    fi
done

# Health check: GET /api/v1/health (unauthenticated, returns JSON status+version).
#
# This is a REAL check, not a "did something answer on :9851" check. The old
# code hit /system/version (which is admin-gated) — the request fell through to
# the SPA fallback and returned index.html, so curl saw a 200 with an HTML body
# and wrongly printed "Panel health OK: <!doctype html>...".
#
# We now require ALL of:
#   - HTTP 200
#   - Content-Type: application/json  (rejects the HTML SPA fallback)
#   - body contains "status":"ok"
#   - body contains a non-empty "version"
# Anything else (HTML, 401, empty body, invalid JSON) fails the deploy.
info "正在检查面板健康状态（GET /api/v1/health）..."
health_code=$(curl -s -o /tmp/rp-health-body -w '%{http_code}' \
    -D /tmp/rp-health-headers \
    http://127.0.0.1:9851/api/v1/health 2>/dev/null || echo '000')
health_body=$(cat /tmp/rp-health-body 2>/dev/null || true)
health_ct=$(grep -i '^content-type:' /tmp/rp-health-headers 2>/dev/null || true)
rm -f /tmp/rp-health-body /tmp/rp-health-headers

health_ok=1
[ "$health_code" = "200" ] || health_ok=0
echo "$health_ct" | grep -qi 'application/json' || health_ok=0
echo "$health_body" | grep -q '"status"[[:space:]]*:[[:space:]]*"ok"' || health_ok=0
echo "$health_body" | grep -q '"version"[[:space:]]*:[[:space:]]*"[^"]' || health_ok=0

if [ "$health_ok" = "1" ]; then
    # Extract the version for a clean one-line status (no HTML noise).
    health_ver=$(echo "$health_body" | grep -o '"version"[[:space:]]*:[[:space:]]*"[^"]*"' | head -1 | sed 's/.*:"\([^"]*\)".*/\1/')
    info "面板健康检查通过（版本 $health_ver）"
else
    fail "面板健康检查失败：/api/v1/health 应返回 JSON {\"status\":\"ok\",\"version\":\"...\"}，实际 HTTP $health_code ($health_ct)：${health_body:0:120}。请查看日志：docker compose -f $COMPOSE_FILE logs panel"
fi

if [ "$RELAYPANEL_WEB_MODE" = "caddy" ]; then
    info "正在检查 Caddy 容器状态 ..."
    caddy_id=$(docker compose -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" ps -q caddy 2>/dev/null || true)
    if [ -z "$caddy_id" ]; then
        fail "Caddy 容器未运行，请查看日志：docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} logs caddy"
    fi
    caddy_state=$(docker inspect --format='{{.State.Status}}' "$caddy_id" 2>/dev/null || echo unknown)
    if [ "$caddy_state" != "running" ]; then
        fail "Caddy 容器状态为 $caddy_state，期望为 running。请查看日志：docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} logs caddy"
    fi
    info "Caddy 容器运行正常"

    info "正在验证 Caddy HTTPS 访问（https://${RELAYPANEL_DOMAIN}/）..."
    caddy_https_ok=0
    for i in $(seq 1 30); do
        if curl -fsS "https://${RELAYPANEL_DOMAIN}/" >/dev/null 2>&1; then
            caddy_https_ok=1
            break
        fi
        sleep 2
    done
    if [ "$caddy_https_ok" != "1" ]; then
        fail "Caddy HTTPS 访问检查失败：https://${RELAYPANEL_DOMAIN}/ 在 60 秒内未就绪。请确认域名解析指向本服务器、80/443 端口可访问，并查看日志：docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} logs caddy"
    fi
    info "Caddy HTTPS 访问正常"
fi

install_panel_updater

echo ""
info "=========================================="
info " RelayPanel 已启动！"
info "=========================================="
# Build the URL line based on web mode.
case "$RELAYPANEL_WEB_MODE" in
    caddy)
        echo "  访问地址: https://${RELAYPANEL_DOMAIN}"
        ;;
    reverse-proxy)
        if [ -n "${PUBLIC_PANEL_URL:-}" ]; then
            echo "  访问地址: ${PUBLIC_PANEL_URL}"
        else
            echo "  访问地址: http://$(hostname -I 2>/dev/null | awk '{print $1}' || echo 'server-ip'):9851（通过反向代理）"
        fi
        ;;
    *)
        echo "  访问地址: http://$(hostname -I 2>/dev/null | awk '{print $1}' || echo 'server-ip'):9851"
        ;;
esac
echo "  数据库:   ${RELAYPANEL_DB_MODE:-sqlite}"
echo "  访问方式: $(web_mode_label "$RELAYPANEL_WEB_MODE")"
# Show first-boot login details once. A custom password is known by the
# operator and is not written to .env; a generated password is logged by the
# panel and parsed here. Upgrades do not print credentials.
CONFIGURED_ADMIN_USERNAME="${ADMIN_USERNAME:-$(env_get ADMIN_USERNAME)}"
CONFIGURED_ADMIN_USERNAME="${CONFIGURED_ADMIN_USERNAME:-admin}"
CUSTOM_ADMIN_PASSWORD=""
INITIAL_ADMIN_LOGIN_LINE=""
INITIAL_ADMIN_USERNAME=""
INITIAL_ADMIN_PASSWORD=""
if [ "$FRESH_INSTALL" = "1" ]; then
    CUSTOM_ADMIN_PASSWORD="${ADMIN_INITIAL_PASSWORD:-}"
    if [ -z "$CUSTOM_ADMIN_PASSWORD" ]; then
        INITIAL_ADMIN_LOGIN_LINE="$(docker compose -f "$COMPOSE_FILE" "${PROFILE_ARGS[@]}" logs --no-color panel 2>/dev/null \
            | sed 's/\x1b\[[0-9;]*m//g' \
            | grep -o 'initial admin login: username `[^`]*`, password `[^`]*`' \
            | tail -n 1 || true)"
        if [ -n "$INITIAL_ADMIN_LOGIN_LINE" ]; then
            INITIAL_ADMIN_USERNAME="$(printf '%s\n' "$INITIAL_ADMIN_LOGIN_LINE" | sed -n 's/.*username `\([^`]*\)`, password `[^`]*`.*/\1/p')"
            INITIAL_ADMIN_PASSWORD="$(printf '%s\n' "$INITIAL_ADMIN_LOGIN_LINE" | sed -n 's/.*password `\([^`]*\)`.*/\1/p')"
        fi
    fi
fi
if [ -n "$CUSTOM_ADMIN_PASSWORD" ]; then
    echo "  登录:     ${CONFIGURED_ADMIN_USERNAME} / ${CUSTOM_ADMIN_PASSWORD}"
    echo "           （自定义初始密码，无需强制修改密码）"
elif [ -n "$INITIAL_ADMIN_PASSWORD" ]; then
    echo "  登录:     ${INITIAL_ADMIN_USERNAME:-$CONFIGURED_ADMIN_USERNAME} / ${INITIAL_ADMIN_PASSWORD}"
    echo "           （自动生成的初始密码，首次登录后会要求修改）"
else
    # Upgrades land here, and so would a first install whose log no longer
    # holds the line (rotated away, or the password was supplied externally).
    echo "  登录:     打开上面的访问地址登录即可"
    echo "           首次安装且没有显示密码？可用下面的命令重置管理员密码："
    # Through the entrypoint, like the panel itself: it fixes ownership of the
    # data directory and drops to the panel user, so the reset never leaves
    # root-owned database files behind.
    echo "           docker compose -f $COMPOSE_FILE exec panel relaypanel-entrypoint ./relay-panel reset-admin-password ${CONFIGURED_ADMIN_USERNAME}"
fi
unset CUSTOM_ADMIN_PASSWORD INITIAL_ADMIN_LOGIN_LINE INITIAL_ADMIN_USERNAME INITIAL_ADMIN_PASSWORD
if [ "${RELAYPANEL_WITH_NODE:-0}" != "1" ]; then
    echo ""
    echo "  当前仅启动了面板。要转发流量，请在面板「设备分组」页面获取令牌后，到另一台服务器安装 relay-node；"
    echo "  如需同时在本机运行节点，可执行：RELAYPANEL_WITH_NODE=1 ./deploy.sh"
fi
echo ""
echo "  查看日志:  docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} logs -f"
echo "  停止服务:  docker compose -f $COMPOSE_FILE ${PROFILE_ARGS[*]} down"
echo "  更新升级:  面板右上角「立即更新」，或执行：git pull --quiet && ./deploy.sh（也可直接运行 ./upgrade.sh）"
