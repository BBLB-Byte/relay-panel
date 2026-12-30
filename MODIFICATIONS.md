# 修改记录

本仓库是 `BBLB-Byte/relay-panel` 的公开二开私人版，基于原开源项目进行精简和定制。仓库现已公开，供部署和查看；本文档记录相对上游的主要修改，方便查看和后续维护。

## 2026-12-30：发布预构建版本

- 发布面板 Release `v1.3.10`，并推送公开的多架构 GHCR 镜像（`linux/amd64` + `linux/arm64`）。
- 发布节点 Release `node-v1.3.6`，附带 `relay-node-linux-amd64`、`relay-node-linux-arm64` 及 SHA256 校验文件。
- 一键安装脚本默认拉取 GHCR 预构建镜像，不再在服务器本机编译；仍保留 `RELAYPANEL_BUILD_LOCAL=1` 本地源码构建方式。

## 2026-12-30：一键安装与默认端口调整

- 完善 `install.sh` 一键安装脚本：要求 root 运行，自动安装依赖，克隆到 `/opt/relay-panel-bblb`，默认拉取 GHCR 预构建镜像并执行 `deploy.sh`；需要本地源码构建时可设置 `RELAYPANEL_BUILD_LOCAL=1`。
- 一键安装支持 `--username` / `--password` 参数，也会在终端提示输入；后端支持 `ADMIN_USERNAME`，并可把自定义首次密码设为无需强制改密的初始密码。
- 将默认安装目录改为私有化路径 `/opt/relay-panel-bblb`，并支持通过 `RELAYPANEL_INSTALL_DIR` 覆盖。
- 安装完成后直接输出访问地址、管理员用户名和初始密码。
- README 增加一键安装命令、凭证自定义说明、手动部署说明和默认访问地址。
- 将面板默认端口由 `18888` 统一改为 `9851`，覆盖 Dockerfile、Compose、Caddy、后端配置、节点默认面板地址、前端开发代理、部署脚本、测试和文档。

## 2026-12-30：公开仓库、中文提交说明与 README 精简

- 将仓库由 Private 调整为 Public。
- README 标题改为“RelayPanel二开 — BBLB-Byte 私人版”，并更新公开仓库的克隆、节点安装和镜像升级说明。
- 删除 README 的“界面预览”章节。
- 将 GitHub 仓库简介改为“RelayPanel二开 — BBLB-Byte 私人版”。
- 将文件列表中显示的提交说明改为中文，并重写相关历史提交说明（提交哈希随之变化）。
- 同步更新发布检查脚本和版本文档中的仓库可见性说明。

## 2026-12-30：固定为纯中文界面并补充修改记录

- 移除登录页右上角、桌面端顶部栏和移动端“更多”菜单中的中英文切换入口。
- 移除前端语言状态、`relaypanel_lang` 本地存储、英文词典 `frontend/src/i18n/en-US.ts` 和 Ant Design 英文语言包。
- 前端固定使用 `zh-CN` 中文词典和 `zhCN_antd` 语言包，页面语言固定为 `zh-CN`。
- `README.md` 改为中文主文档，删除重复的 `README.zh-CN.md` 双语入口，并同步更新相关脚本和文档链接。
- 新增本修改记录文档，并在 README 顶部和文档导航中提供入口。
- 保留国家/地区旗帜图标，它们用于节点地区展示，不是语言切换功能。

## 2026-12-30：私有单管理员自用化（提交 `1cc7a1d`）

- 删除套餐商店、套餐管理、卡密管理、充值/计费页面、路由、接口、服务和相关数据代码。
- 删除公开注册页面、注册接口和注册设置，不开放注册，登录页不显示注册按钮。
- 删除用户管理页面及 `/admin/users*` 相关接口，系统只保留单管理员自用模式。
- 删除公告管理页面、公告接口及相关服务。
- 删除邮件 / SMTP 通知配置和发送逻辑，保留 Telegram 通知。
- 删除基础设置页面（注册与套餐配置）及相关接口；系统设置菜单仅保留站点设置、通知设置和操作审计。
- 个人中心新增修改当前账号用户名的功能，修改密码功能保持不变。
- 同步更新前端路由与菜单、后端接口与数据库代码、测试、文档和界面截图。

## 2026-12-30：品牌与安装入口清理（提交 `ee42cac`）

- 将 README、界面链接、Docker 镜像、发布工作流、安装脚本、更新脚本、节点安装脚本和文档中的仓库地址统一为 `BBLB-Byte/relay-panel`。
- 将面板和节点镜像地址改为 `ghcr.io/bblb-byte/relay-panel-*`。
- 移除对原项目旧域名和旧下载镜像地址的依赖。
- 部署方式改为使用当前仓库克隆，并在本地构建：
  ```bash
  git clone https://github.com/BBLB-Byte/relay-panel.git
  cd relay-panel
  sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
  ```
- 保留原项目 Apache-2.0 许可证和版权归属说明。

## 保留的功能

- TCP/UDP 转发规则、故障转移、轮询负载均衡、DDNS 目标和熔断恢复。
- PROXY protocol、多跳级联、按规则限速和并发连接数限制。
- 设备分组、节点状态、节点一键升级、网络监控和流量历史。
- 操作审计、站点设置、Telegram 通知和个人中心。
- 单管理员安全策略：首次登录强制修改密码、JWT 会话和节点 Bearer Token。
- 账号自助修改用户名和密码。

## 验证记录

每次修改后在本地执行以下检查，确认类型、测试、构建和发布脚本均正常：

```bash
cd frontend
npm run typecheck
npm run lint
npm run test
npm run build
```

```bash
# 在仓库根目录使用 Git Bash 执行
bash scripts/release-check.sh panel 1.3.10
bash scripts/release-check.sh node 1.3.6
```

本次验证结果：前端类型检查、Lint、49 个测试文件共 754 项测试和生产构建全部通过；Rust 格式检查、Clippy 和 workspace 测试全部通过；`release-check.sh panel 1.3.10` 与 `release-check.sh node 1.3.6` 均为 0 FAIL；Shell 语法及部署、更新、镜像、节点安装脚本测试全部通过；一键安装自定义管理员用户名/密码测试和首次启动凭证测试通过。

如修改了 Rust 代码，另外执行：

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```
