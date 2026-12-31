#!/usr/bin/env bash
# v1.7.4: RelayPanel 加密备份脚本
#
# 把 SQLite 数据库（data/data.db 及 -wal/-shm）和 .env（含 JWT_SECRET / PANEL_KEY /
# 节点 token 等）打包，用 openssl AES-256-CBC (PBKDF2, 20 万次迭代) 加密，
# 保存到 BACKUP_DIR 并只保留最近 KEEP 份。
#
# 用法:
#   BACKUP_PASSPHRASE='你的长口令' ./scripts/backup.sh
#   BACKUP_PASSPHRASE_FILE=/root/.relaypanel-backup-pass ./scripts/backup.sh
#   ./scripts/backup.sh --dir /opt/relay-panel-bblb --out /var/backups/relaypanel --keep 14
#
# 恢复:
#   openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 -in relaypanel-backup-YYYYmmdd-HHMMSS.tar.gz.enc \
#     -pass env:BACKUP_PASSPHRASE | tar -xzf - -C /tmp/restore
set -euo pipefail

usage() {
  cat <<'EOF'
RelayPanel 加密备份

用法: BACKUP_PASSPHRASE=... ./scripts/backup.sh [选项]
  --dir <目录>    面板安装目录（默认 $RELAYPANEL_DIR，否则 /opt/relay-panel-bblb）
  --out <目录>    备份输出目录（默认 <安装目录>/backups）
  --keep <N>      保留最近 N 份备份（默认 14）
  -h, --help      显示本帮助

环境变量:
  BACKUP_PASSPHRASE       加密口令（必填，除非设置 BACKUP_PASSPHRASE_FILE）
  BACKUP_PASSPHRASE_FILE  从文件读口令（建议 chmod 600）
  BACKUP_KEEP             同 --keep
EOF
}

APP_DIR="${RELAYPANEL_DIR:-/opt/relay-panel-bblb}"
BACKUP_DIR="${BACKUP_DIR:-}"
KEEP="${BACKUP_KEEP:-14}"

while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --dir) APP_DIR="${2:?--dir 需要参数}"; shift 2 ;;
    --out) BACKUP_DIR="${2:?--out 需要参数}"; shift 2 ;;
    --keep) KEEP="${2:?--keep 需要参数}"; shift 2 ;;
    *) echo "[错误] 未知参数: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$KEEP" in ''|*[!0-9]*) echo "[错误] --keep 必须是正整数" >&2; exit 2 ;; esac
[ "$KEEP" -ge 1 ] || { echo "[错误] --keep 必须 >= 1" >&2; exit 2; }
[ -n "$BACKUP_DIR" ] || BACKUP_DIR="$APP_DIR/backups"

PASS="${BACKUP_PASSPHRASE:-}"
if [ -z "$PASS" ] && [ -n "${BACKUP_PASSPHRASE_FILE:-}" ] && [ -f "${BACKUP_PASSPHRASE_FILE}" ]; then
  PASS="$(cat "${BACKUP_PASSPHRASE_FILE}")"
fi
if [ -z "$PASS" ]; then
  echo "[错误] 未设置 BACKUP_PASSPHRASE 或 BACKUP_PASSPHRASE_FILE（加密口令不能为空）" >&2
  exit 1
fi
export BACKUP_PASSPHRASE="$PASS"

command -v openssl >/dev/null 2>&1 || { echo "[错误] 需要 openssl" >&2; exit 1; }
command -v tar >/dev/null 2>&1 || { echo "[错误] 需要 tar" >&2; exit 1; }

[ -d "$APP_DIR" ] || { echo "[错误] 安装目录不存在: $APP_DIR" >&2; exit 1; }

mkdir -p "$BACKUP_DIR"
chmod 700 "$BACKUP_DIR" 2>/dev/null || true

ts="$(date +%Y%m%d-%H%M%S)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

items=()
for f in "$APP_DIR/data/data.db" "$APP_DIR/data/data.db-wal" "$APP_DIR/data/data.db-shm"; do
  if [ -f "$f" ]; then
    cp -p "$f" "$tmp/$(basename "$f")"
    items+=("$(basename "$f")")
  fi
done
if [ -f "$APP_DIR/.env" ]; then
  cp -p "$APP_DIR/.env" "$tmp/env"
  items+=("env")
fi

if [ "${#items[@]}" -eq 0 ]; then
  echo "[错误] 在 $APP_DIR 下找不到 data/data.db 或 .env（请用 --dir 指定安装目录）" >&2
  exit 1
fi

out="$BACKUP_DIR/relaypanel-backup-$ts.tar.gz.enc"
tar -C "$tmp" -czf - "${items[@]}" \
  | openssl enc -aes-256-cbc -pbkdf2 -iter 200000 -salt -pass env:BACKUP_PASSPHRASE -out "$out"
chmod 600 "$out" 2>/dev/null || true

echo "[信息] 备份完成: $out（包含: ${items[*]}）"

ls -1t "$BACKUP_DIR"/relaypanel-backup-*.tar.gz.enc 2>/dev/null | tail -n +"$((KEEP + 1))" | while IFS= read -r old; do
  rm -f -- "$old"
  echo "[信息] 已清理旧备份: $old"
done
