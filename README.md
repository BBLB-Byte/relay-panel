# RelayPanel — BBLB-Byte 私有自用版

面向个人使用的单管理员 TCP/UDP 端口转发管理面板。

- 仓库：[BBLB-Byte/relay-panel](https://github.com/BBLB-Byte/relay-panel)
- 许可证：[Apache-2.0](LICENSE)
- 修改记录：[MODIFICATIONS.md](MODIFICATIONS.md)

## 关于本版本

本仓库是仅用于个人部署和维护的私有版本，已精简为单管理员模式。界面与主文档固定为简体中文，不提供中英文切换：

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
- 节点状态监控、Telegram 告警、systemd 节点一键升级与 TCP/ICMP 网络监控
- 近 1 / 7 / 30 天流量趋势图与设备分组管理
- 单管理员安全策略：随机一次性初始 `admin` 密码、首次登录强制改密、JWT 会话、节点 Bearer Token 与操作审计
- 无公开注册入口，无多用户管理入口

## 界面预览

<table>
  <tr>
    <th width="50%">仪表盘</th>
    <th width="50%">节点状态</th>
  </tr>
  <tr>
    <td><a href="docs/screenshots/zh/dashboard.png"><img src="docs/screenshots/zh/dashboard.png" alt="仪表盘" /></a></td>
    <td><a href="docs/screenshots/zh/nodes.png"><img src="docs/screenshots/zh/nodes.png" alt="节点状态" /></a></td>
  </tr>
  <tr>
    <th colspan="2">转发规则</th>
  </tr>
  <tr>
    <td colspan="2" align="center"><a href="docs/screenshots/zh/rules.png"><img src="docs/screenshots/zh/rules.png" alt="转发规则" /></a></td>
  </tr>
  <tr>
    <th colspan="2">网络监控</th>
  </tr>
  <tr>
    <td colspan="2" align="center"><a href="docs/screenshots/zh/latency.png"><img src="docs/screenshots/zh/latency.png" alt="网络监控" /></a></td>
  </tr>
</table>

<sub>截图中的线路和地址均为演示用虚构数据。</sub>

## 快速开始

### 环境要求

- Debian / Ubuntu 服务器（或其他已安装 Docker 与 Docker Compose 的 Linux 主机）
- 对私有仓库 `BBLB-Byte/relay-panel` 有访问权限的 Git 凭据（SSH Key 或已登录的 HTTPS 凭据）
- 首次部署需要 `sudo` 权限

### 1. 部署面板

仓库当前为私有仓库，请使用有权限的 GitHub 账号克隆：

```bash
git clone git@github.com:BBLB-Byte/relay-panel.git
cd relay-panel
```

在仓库目录内构建并启动。`RELAYPANEL_BUILD_LOCAL=1` 会直接使用当前仓库构建镜像，不依赖尚未发布的公开镜像：

```bash
sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
```

`deploy.sh` 会自动生成 `.env`、启动面板并检查 `/api/v1/health`。首次启动的初始管理员密码会打印在面板日志中：

```bash
docker compose logs panel
```

访问 `http://<服务器IP>:18888`，使用 `admin` 登录并按提示修改密码。

如果之后忘记管理员密码：

```bash
docker compose exec panel relaypanel-entrypoint ./relay-panel reset-admin-password
```

### 2. 接入转发节点

1. 登录面板，进入 **设备分组** → **新建分组**，复制节点令牌。
2. 在节点服务器上，可以先用本私有仓库直接构建：

```bash
git clone git@github.com:BBLB-Byte/relay-panel.git
cd relay-panel
cargo build --release -p relay-node
```

或者，在仓库公开并发布节点 Release 后，使用本仓库的安装脚本：

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh) \
  -t <node-token> -u https://<你的面板域名>
```

> 仓库保持私有时，未认证的 Raw GitHub 地址无法直接访问。请使用本地克隆构建，或在部署环境中配置可访问私有仓库的 GitHub 凭据。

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

在服务器的私有仓库目录中执行：

```bash
cd /opt/relay-panel
git pull --quiet
sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
```

如果后续仓库公开并已通过 Release 工作流发布 `ghcr.io/bblb-byte/relay-panel-*` 镜像，也可以去掉 `RELAYPANEL_BUILD_LOCAL=1`，直接拉取镜像升级。

## 文档导航

| 文档 | 说明 |
|---|---|
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | 面板部署、环境变量、SQLite / PostgreSQL 与备份 |
| [docs/REVERSE-PROXY.md](docs/REVERSE-PROXY.md) | Caddy / Nginx 反向代理、HTTPS 与 `PUBLIC_PANEL_URL` |
| [docs/NODE.zh-CN.md](docs/NODE.zh-CN.md) | 节点安装、调优、文件描述符上限与升级 |
| [MODIFICATIONS.md](MODIFICATIONS.md) | 本私有版本相对上游的修改记录 |
| [docs/VERSIONS.md](docs/VERSIONS.md) | 版本同步与发布检查清单 |
| [CHANGELOG.md](CHANGELOG.md) | 面板更新日志（`v*`） |
| [CHANGELOG-NODE.md](CHANGELOG-NODE.md) | 节点更新日志（`node-v*`） |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 仓库规范 |

## 本地开发

```bash
cargo build && cargo run -p relay-panel &   # API 运行在 :18888
cd frontend && npm install && npm run dev   # UI 运行在 :5173
cargo test --workspace                      # Rust 测试
```

## 许可证

本项目采用 **Apache-2.0** 协议，详见 [LICENSE](LICENSE)。本仓库是基于原开源项目修改的私有版本，原项目及其贡献者保留其版权。
