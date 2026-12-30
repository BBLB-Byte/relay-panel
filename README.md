# RelayPanel二开 — BBLB-Byte 私人版

面向个人使用的单管理员 TCP/UDP 端口转发管理面板。

- 仓库：[BBLB-Byte/relay-panel](https://github.com/BBLB-Byte/relay-panel)
- 许可证：[Apache-2.0](LICENSE)
- 修改记录：[MODIFICATIONS.md](MODIFICATIONS.md)

## 关于本版本

本仓库是 BBLB-Byte 维护的 RelayPanel 二开私人版，面向个人单管理员部署。界面与主文档固定为简体中文，不提供中英文切换：

- **已移除：** 套餐商店、套餐管理、卡密管理、充值与计费界面
- **已移除：** 公开注册与注册设置
- **已移除：** 用户管理页面及其 HTTP 接口
- **已移除：** 公告管理、邮件 / SMTP 通知、基础设置（注册与套餐配置）
- **保留：** 转发规则、设备分组、节点状态、网络监控、流量历史、操作审计、站点设置、Telegram 通知与个人中心
- **新增：** 个人中心支持修改当前账号的用户名，修改密码功能保持不变

## 功能特性

- 多目标 TCP/UDP 转发，支持故障转移、轮询负载均衡、DDNS 目标与目标熔断恢复
- PROXY protocol 与多跳级联
- 按规则设置上下行限速与最大并发连接数，支持诊断及单条 / 批量 / 定时重启
- 节点状态监控、Telegram 告警（含每日 0 点规则流量报表）、设备分组延迟监控（内置常用探测目标，可一键添加，也支持自定义）、systemd 节点一键升级与 TCP/ICMP 网络监控
- 近 1 / 7 / 30 天流量趋势图与设备分组管理
- 单管理员安全策略：随机一次性初始 `admin` 密码、首次登录强制改密、JWT 会话、节点 Bearer Token 与操作审计
- 管理员安全中心：TOTP 两步验证、登录 IP 白名单、登录会话管理、API Token 与敏感操作确认
- 配置备份导出 / 恢复、节点级流量自动控制（每台节点独立计量，支持上下行合计 / 仅下行 / 仅上行，超额可暂停该节点转发、限速该节点或仅通知）、健康检查与自动重启、Prometheus 指标（`/metrics`）
- 实时连接列表（按规则 / 分组 / 节点 / 协议筛选）与节点拓扑图
- 规则拖拽排序、流量与延迟热力图、操作审计日志 CSV 导出
- 面板一键在线更新与回滚
- 无公开注册入口，无多用户管理入口

## 快速开始

### 环境要求

- Debian / Ubuntu 服务器（或其他已安装 Docker 与 Docker Compose 的 Linux 主机）
- 可访问 GitHub 仓库 `BBLB-Byte/relay-panel`（公开仓库，可直接使用 HTTPS 克隆）
- 首次部署需要 `sudo` 权限

### 一键安装（推荐）

Debian / Ubuntu 服务器可直接执行：

```bash
curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/install.sh | sudo bash
```

脚本会自动安装依赖、将仓库克隆到 `/opt/relay-panel-bblb`、生成配置，并拉取预构建镜像启动面板（无需本机编译），完成后输出访问地址和管理员登录信息。默认访问 `http://<服务器IP>:9851`。再次执行同一命令可更新。

不传参数时，脚本会在终端提示输入管理员用户名和密码；直接回车则用户名使用 `admin`，密码自动生成。也可以直接指定：

```bash
curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/install.sh | sudo bash -s -- \
  --username myadmin --password 'YourStrongPassword'
```

用户名只能包含字母、数字和下划线（1-64 位），密码长度为 8-72 字节。自定义密码不会写入 `.env`，仅在首次初始化时传入容器；设置自定义密码后首次登录不会强制改密。这些凭证只在首次初始化时生效，已安装实例请登录后在个人中心修改。

### 手动部署面板

仓库已公开，可直接克隆：

```bash
git clone https://github.com/BBLB-Byte/relay-panel.git
cd relay-panel
```

在仓库目录内启动。默认直接拉取已发布的 GHCR 预构建镜像；如需从源码构建，可使用 `RELAYPANEL_BUILD_LOCAL=1`：

```bash
sudo ./deploy.sh
```

源码构建：`sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh`。

`deploy.sh` 会自动生成 `.env`、启动面板并检查 `/api/v1/health`。未设置自定义管理员密码时，首次启动的随机密码会打印在面板日志中：也可以手动在 `.env` 中设置 `ADMIN_USERNAME` 和 `ADMIN_INITIAL_PASSWORD`。

```bash
docker compose logs panel
```

访问 `http://<服务器IP>:9851`，使用 `admin`（或自定义用户名）登录；随机密码首次登录会提示修改。

如果之后忘记管理员密码：

```bash
docker compose exec panel relaypanel-entrypoint ./relay-panel reset-admin-password
```

### 接入转发节点

1. 登录面板，进入 **设备分组** → **新建分组**，复制节点令牌。
2. 在节点服务器上，使用本仓库安装脚本下载已发布的节点 Release（amd64 / arm64）：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh) \
  -t <node-token> -u https://<你的面板域名>
```

> 如果服务器无法访问 GitHub Raw，也可以克隆仓库后执行 `cargo build --release -p relay-node` 本地构建。

详细配置见 [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)、[docs/REVERSE-PROXY.md](docs/REVERSE-PROXY.md) 和 [docs/NODE.zh-CN.md](docs/NODE.zh-CN.md)。

## 系统架构

```text
   浏览器 (React UI)               relay-node (Tokio TCP/UDP)
         │                                    ▲
         ▼                                    │
    relay-panel   ◄─── WebSocket 配置推送 + HTTP 状态上报 ───┘
     (Axum API)                               │
         │                                    ▼
   SQLite / PostgreSQL                 转发流量到真实目标
```

面板使用 `v*` 标签发布，节点使用 `node-v*` 标签发布，两条版本轨道互不强依赖。

## 更新升级

### 一键升级（推荐）

已安装面板的服务器可直接执行：

```bash
curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/upgrade.sh | sudo bash
```

也可以进入安装目录运行 `sudo ./upgrade.sh`。脚本会把仓库快进到 `main` 最新提交（GitHub 直连失败时自动尝试下载镜像），再调用 `deploy.sh` 拉取新镜像并重启面板，最后做健康检查。支持 `--build-local`（本地源码构建）、`--node`（同时启动本机节点容器）和 `--dir <安装目录>`。

### 手动升级

在服务器上的仓库目录中执行：

```bash
cd /opt/relay-panel-bblb
git pull --quiet
sudo ./deploy.sh
```

GHCR 多架构镜像已发布（面板 `v1.5.1`、节点 `node-v1.5.1`），默认直接拉取预构建镜像升级；如需本地源码构建，使用 `sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh`。

## 文档导航

| 文档 | 说明 |
|---|---|
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | 面板部署、环境变量、SQLite / PostgreSQL 与备份 |
| [docs/REVERSE-PROXY.md](docs/REVERSE-PROXY.md) | Caddy / Nginx 反向代理、HTTPS 与 `PUBLIC_PANEL_URL` |
| [docs/NODE.zh-CN.md](docs/NODE.zh-CN.md) | 节点安装、调优、文件描述符上限与升级 |
| [MODIFICATIONS.md](MODIFICATIONS.md) | 本二开版本相对上游的修改记录 |
| [docs/VERSIONS.md](docs/VERSIONS.md) | 版本同步与发布检查清单 |
| [CHANGELOG.md](CHANGELOG.md) | 面板更新日志（`v*`） |
| [CHANGELOG-NODE.md](CHANGELOG-NODE.md) | 节点更新日志（`node-v*`） |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 仓库规范 |

## 本地开发

```bash
cargo build && cargo run -p relay-panel &   # API 运行在 :9851
cd frontend && npm install && npm run dev   # UI 运行在 :5173
cargo test --workspace                      # Rust 测试
```

## 许可证

本项目采用 **Apache-2.0** 协议，详见 [LICENSE](LICENSE)。本仓库是基于原开源项目二次开发的私人版，原项目及其贡献者保留其版权。
