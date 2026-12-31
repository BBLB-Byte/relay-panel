# 修改记录

本仓库是 `BBLB-Byte/relay-panel` 的公开二开私人版，基于原开源项目进行精简和定制。仓库现已公开，供部署和查看；本文档记录相对上游的主要修改，方便查看和后续维护。

## 2026-12-31：安全加固批次（面板 v1.7.4）

- `/metrics`、`/api/v1/metrics` 支持可选 `METRICS_TOKEN` 环境变量：设置后需 `Authorization: Bearer <token>` 或 `?token=<token>`；未设置保持原公开只读。两个 compose 文件加入 `METRICS_TOKEN=${METRICS_TOKEN:-}` 透传。
- 登录异常告警（新增 `service::login_watch`，挂接 `api/auth.rs` 登录失败/成功分支）：同一用户名 10 分钟内失败 5 次发 `login_failed` 告警（每窗口一次）；成功登录来自此前未出现过的新 IP 发 `login_new_ip` 提醒（首次只记录基线、loopback 不提醒）；已知 IP 存 KVS `security:login_ips:{user_id}`（最多 50 个）。通知历史新增两个事件标签。
- 新增 `scripts/backup.sh` 加密备份脚本：打包 `data/data.db*` 与 `.env`，openssl AES-256-CBC（PBKDF2 20 万次迭代）加密，保留最近 N 份，支持 `--dir/--out/--keep` 与 `BACKUP_PASSPHRASE(_FILE)`。
- 新增 `.github/dependabot.yml`（cargo / npm / github-actions / docker 每周）。
- `docs/DEPLOYMENT.md` 追加「安全加固」章节（HTTPS/WSS、127.0.0.1 + 防火墙、TOTP/IP 白名单/强密码、密钥轮换、METRICS_TOKEN、加密备份 cron、登录告警、依赖与日志）。
- 全量审计 `tracing::*` 日志：未发现密码 / token / 密钥被写入日志。
- 面板版本 1.7.4（节点保持 node-v1.6.0）。

## 2026-12-31：拓扑「节点链路」视图（面板 v1.7.3）

- 拓扑页新增第三个视图选项「节点链路」（`frontend/src/components/NodeChainView.tsx`），落地 `修改意见.txt` 的节点级表达：每条转发规则一行，从左到右依次为
  - **入口节点**：逐台节点卡片（在线/离线圆点、节点名称或 ID、公网 IP、当前连接数、CPU%、内存%、上/下行速率、节点版本）；分组名作为标题；无节点上报时显示「暂无节点」。
  - **转发规则**：规则名、入口传输（RAW/WS/WSS/TLS）与协议标签、监听端口、暂停标签、负载均衡策略、目标数量。
  - **出口**：使用出口分组的规则展示出口分组内的逐台节点卡片；直连规则展示「目标池」卡片（列出启用的目标，超过 6 个折叠为 +N）。
  - 已暂停规则整行淡化；监控分组不在此视图出现（仅按规则引用的分组取节点）。
- 拓扑页 `Segmented` 现为 配置拓扑 / 实时拓扑 / 节点链路；原关系图与实时过滤保持不变。
- 面板版本 1.7.3（节点保持 node-v1.6.0）。

## 2026-12-31：规则页补齐前端入口（面板 v1.7.2）

- 规则列表操作列新增三个入口：
  - 「临时暂停」弹窗：输入 1~43200 分钟，调用 `POST /rules/{id}/temporary-pause`，到期由告警中心自动恢复。
  - 「流量阈值」弹窗（管理员）：填写规则每日 / 每月流量阈值（GB，0 = 关闭），读取/保存 `GET/PUT /api/v1/admin/traffic-alerts/rules`。
  - 「诊断历史」弹窗：读取 `GET /api/v1/rules/{id}/diagnose/history` 并展示最近 20 次诊断记录。
- 面板版本 1.7.2（节点保持 node-v1.6.0）。

## 2026-12-31：网络监控多探测点对比 + 流量 CSV 导出按钮（面板 v1.7.1）

- 网络监控（GroupLatency）趋势图标题处新增「对比全部探测点」开关（默认关闭，选择写入 localStorage）：开启后为分组内每个探测点并行拉取同范围/粒度的序列（`?target_id=N`），按时间桶取该探测点所有节点延迟的平均值画一条线（loss/min/max 同样聚合），图例为探测点名称；关闭保持原有「当前选中探测点的逐节点视图」。矩阵、热力图与逐节点条带保持不变。
- 流量控制页新增「导出流量 CSV（7 天）」按钮（`/api/v1/admin/traffic/export?range=7d`，blob 下载）。
- 面板版本 1.7.1（节点保持 node-v1.6.0）。

## 2026-12-31：流量控制累计读数 / 校正、规则阈值与批量运维等（面板 v1.7.0 / 节点 node-v1.6.0）

- 流量控制「已用流量」改为直接读取节点状态的累计上传/累计下载（`boot_upload_bytes` / `boot_download_bytes`，叠加管理员校正偏移），按计量口径（上下行合计 / 仅下行 / 仅上行）折算；去掉统计周期的手动选择，固定自动滚动刷新（前端表单移除周期下拉并注明）。
- 节点累计流量校正：`PUT /api/v1/admin/nodes/{group_id}/traffic-offset/{node_id}`，节点详情抽屉「校正累计流量」弹窗（管理员）填写校正后的累计上传/下载（GB），后端保存差值偏移；`get_node_status` 返回叠加偏移后的累计值与 `upload_offset_bytes` / `download_offset_bytes`；服务器重装/重启计数归零后可再次校正。
- 规则级流量阈值：`GET /api/v1/admin/traffic-alerts/rules`、`PUT .../rules/{id}`（日/月阈值）；告警中心每 30 秒用 `query_rule_traffic_totals` 比较当日/当月用量并按统一降噪策略发通知（事件 `traffic_limit`）。
- 流量 CSV 导出：`GET /api/v1/admin/traffic/export?range=1d|7d|30d|90d`（按小时桶，UTF-8 BOM，列：时间、分组、上传、下载、计费）。
- 规则临时暂停：`POST /api/v1/rules/{id}/temporary-pause`（1..43200 分钟）、`DELETE` 取消并恢复；告警中心 tick 扫描 `rule_pause:until:*` 到期自动恢复规则、下发 config_changed 并写审计。
- 节点批量运维：`POST /api/v1/admin/nodes/batch-control`（action = pause / resume / restart，targets 列表），通过 WS `node_control` 下发并返回逐节点投递结果；节点端 `ForwarderManager` 新增 `set_admin_paused` / `restart_all`，ws_client 处理 `node_control`；节点状态页新增「全部暂停 / 全部恢复 / 全部重启」按钮与失败节点重试弹窗（`BatchNodeControl.tsx`）。
- 规则诊断历史：每次诊断结果追加到 `diagnose:history:{rule_id}`（保留最近 20 次），新增 `GET /api/v1/rules/{id}/diagnose/history`。
- 审计增强：鉴权中间件记录已登录用户的来源 IP，`audit::record` 在 detail 前写入 `[来源 IP x]`；`GET /api/v1/admin/audit-log` 新增 `target_type` / `from` / `to` 过滤。
- 节点拓扑新增「配置拓扑 / 实时拓扑」切换：实时拓扑只显示在线节点、有活跃连接的未暂停规则及其引用分组（监控分组不出现）。
- 版本更新：面板 `1.7.0`、节点 `1.6.0`（`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`crates/node/Cargo.toml`、`scripts/relay-node-install.sh`、`docker-compose.release.yaml`、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`）。

## 2026-12-31：统一告警中心与告警策略（面板 v1.6.0）

- 新增 `service::alert_center`（每 30 秒扫描一次，面板启动时与 node_watch / daily_traffic 一起启动），把此前不会走通知的事件接入 Telegram：健康检查连续失败达到阈值、节点级流量控制超限、节点资源阈值（CPU / 内存 / 连接数，可开关）。
- 告警降噪策略写入 `NotifyConfig` 并在「通知设置 → 告警策略」卡片中配置：
  - `min_alert_level` 最低通知级别（info < warning < critical）；
  - `alert_silence_minutes` 告警静默窗口（同一告警键在窗口内不重复发送，防抖动刷屏）；
  - `alert_maintenance_until` 维护窗口截止时间（RFC3339；窗口内不发送新的故障告警，恢复通知照发）；
  - `repeat_alert_minutes` 持续告警的重复提醒间隔（0 = 只发一次）；
  - `notify_health_failure` / `notify_traffic_limit` / `notify_resource` 三个事件开关；恢复通知沿用 `notify_recovery`。
- 告警状态机 `decide()` 为纯函数并有 6 个单元测试覆盖：首次告警、持续不重复、重复间隔、静默窗口、维护窗口（恢复仍发）、最低级别过滤。
- 通知历史新增事件类型：健康检查失败（`health_failure`）、节点流量超限（`traffic_limit`）、资源预警（`resource_warning`），恢复统一记为 `recovery`；前端通知设置补充对应中文标签与新表单字段。
- 面板版本更新为 `1.6.0`（`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`docker-compose.release.yaml`、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`）；节点保持 `node-v1.5.1`。

## 2026-12-31：修复与节点名称（面板 v1.5.1 / 节点 node-v1.5.1）

- 修复 1.5.0 流量控制用量显示为 0：面板 `report_status` 手写状态 JSON 时遗漏了 `quota_used_bytes / quota_period_key / quota_limit_bytes / quota_over_limit` 四个字段，现已写入，`/traffic-control` 的节点已用流量与超额标记正常显示。
- 修复节点 CPU / 内存显示异常（CPU 一直接近 100%、内存不变化）：Linux 节点改为直接读取 `/proc/stat` 两次采样的差值计算 CPU 使用率、读取 `/proc/meminfo`（MemTotal − MemAvailable）计算内存，其它平台与 /proc 不可用时仍回退 sysinfo。
- 节点详情抽屉：管理员可直接编辑「节点名称」（沿用节点备注 label，`PUT /nodes/{group_id}/label/{node_id}`）；随机生成的 `node_id` 改标为「节点 ID（内部标识，不可修改）」，避免被误认为名称；界面里「备注」统一改称「节点名称」。
- 版本更新：面板 `1.5.1`、节点 `1.5.1`（`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`crates/node/Cargo.toml`、`scripts/relay-node-install.sh`、`docker-compose.release.yaml`、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`）。

## 2026-12-30：节点级流量控制（面板 v1.5.0 / 节点 node-v1.5.0）

- 重做流量控制：旧版是「整个面板一个上限，汇总所有节点上报后暂停/限速全部规则」，一个分组挂多台服务器时会互相牵连。新版改为**按节点设置、在节点端计量并执行**：每台节点（`node_status:{group_id}:{node_id}`）独立一份策略，同一分组下的多台服务器互不影响。
- 新增计量口径 `count_mode`：`both`（上下行合计）、`download`（仅下行）、`upload`（仅上行）。
- 节点每轮同步从 `GET /api/v1/node/traffic-policy`（节点 token + `X-Node-Id`）拉取自己的策略，使用 `TrafficCounter` 的进程内累计总量在本地计量，按日 / 按月（UTC）自动归零；已用流量持久化到节点状态目录的 `traffic-quota.json`，重启不丢配额。
- 超额动作：`pause`（关闭该节点全部监听，已有连接继续跑）、`throttle`（在该节点所有规则自身限速之上叠加更严格的配额限速）、`notify`（只上报状态）。管理员重置会轮换策略里的 `reset_nonce`，节点下一次同步清零本地计数。
- 面板接口：`GET /api/v1/admin/traffic-control` 返回节点列表 + 策略 + 节点上报的用量；`PUT /api/v1/admin/traffic-control/{group_id}/{node_id}` 保存策略；`POST /api/v1/admin/traffic-control/{group_id}/{node_id}/reset` 重置用量。删除旧的全局 `PUT /api/v1/admin/traffic-control` 与 `/reset`。
- 节点状态上报新增可选字段 `quota_used_bytes` / `quota_period_key` / `quota_limit_bytes` / `quota_over_limit`；`/metrics` 的流量控制指标改为按 `group_id` + `node_id` 标签输出。
- 配置备份改为导出 / 恢复全部节点策略（旧备份中的全局 `traffic_policy` 字段被忽略）。
- 前端 `/traffic-control` 页面重写为节点列表：显示分组、节点标签 / ID、在线状态、策略标签、本周期已用进度；每台节点可单独「设置」或「重置」。
- 版本更新：面板 `1.5.0`、节点 `1.5.0`（`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`crates/node/Cargo.toml`、`scripts/relay-node-install.sh`、`docker-compose.release.yaml`、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`）。

## 2026-12-30：发布 1.4.1（面板）

- 面板版本更新为 `1.4.1`：`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`docker-compose.release.yaml` 面板镜像标签、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`；节点保持 `node-v1.4.0`。
- `CHANGELOG.md` 新增 `## [1.4.1] - 2026-12-30` 发布说明（延迟监控内置探测目标）。
- 推送标签 `v1.4.1`（仅面板）触发 Docker Release 工作流，构建并发布 `ghcr.io/bblb-byte/relay-panel-panel:1.4.1`（含 `:latest`）与 GitHub Release `v1.4.1`。
## 2026-12-30：延迟监控内置探测目标

- 延迟监控新增 9 个内置探测目标（来自提供的「目标.txt」）：北京 / 上海 / 广东 × 电信 / 联通 / 移动 的 zstaticcdn 探测节点，TCP 80 端口。
- 新建分组时自动写入这套内置目标并设置默认探测间隔（10 秒），开箱即可看到延迟数据。
- 已有分组可在「设备分组 → 延迟监控」设置里点「内置目标」→「一键添加全部内置目标（N 个）」或逐个添加；与已有目标重复的探测（按主机 + 类型 + 端口判断）会自动跳过，目标上限仍为 16 个。
- 新增 `GET /api/v1/admin/latency/presets` 返回内置目标清单；前端 `LatencySettings` 新增「内置目标」菜单。
- 原有「添加目标」自定义方式保持不变；内置目标与自定义目标在存储、探测和展示上完全一致，可随时修改或删除。
## 2026-12-30：发布 1.4.0（面板 v1.4.0 / 节点 node-v1.4.0）

- 面板与节点版本统一更新为 `1.4.0`：`crates/panel/Cargo.toml`、`crates/panel/src/config.rs`、`crates/node/Cargo.toml`、`scripts/relay-node-install.sh`（`SCRIPT_VERSION`）、`docker-compose.release.yaml` 镜像标签、`Cargo.lock`、`README.md`、`docs/DEPLOYMENT.md`。
- `CHANGELOG.md` 新增 `## [1.4.0] - 2026-12-30` 面板发布说明，`CHANGELOG-NODE.md` 新增 `## [1.4.0] - 2026-12-30` 节点发布说明。
- `scripts/relay-node-install.sh` 的安装提示、用法帮助与完成摘要改为中文，`scripts/test-node-install.sh` 对应断言同步更新。
- 推送标签 `v1.4.0` 与 `node-v1.4.0` 触发 GitHub Actions 构建并发布 GHCR 多架构镜像（`ghcr.io/bblb-byte/relay-panel-panel:1.4.0`、`ghcr.io/bblb-byte/relay-panel-node:1.4.0`）和对应 GitHub Release。
## 2026-12-30：中文安装提示、一键升级脚本与每日流量报表

- `install.sh` 与 `deploy.sh` 的安装过程提示全部改为中文（`[信息]` / `[警告]` / `[错误]` 前缀、交互提示、选择菜单与安装完成摘要），`deploy-web-mode-check.sh` 中对应的输出断言同步更新。
- 新增根目录 `upgrade.sh` 一键升级脚本：把已安装仓库快进到 `main` 最新提交（GitHub 直连失败时自动尝试下载镜像，并校验提交 ID），随后调用 `deploy.sh` 拉取新镜像 / 本地构建并重启面板，最后做健康检查；支持 `--build-local`、`--node`、`--dir <安装目录>`；可 `curl -fsSL .../upgrade.sh | sudo bash` 一行运行，或在安装目录内执行 `sudo ./upgrade.sh`。
- `README.md`、`docs/DEPLOYMENT.md`、`scripts/release-check.sh`、`.gitattributes` 同步补充 `upgrade.sh` 的说明与检查项。
- 通知设置的「告警规则」新增「每日流量报表」开关与「报表时区（UTC 偏移）」：每天 0 点（默认 UTC+8 北京时间，可配置 -12 ~ 14 小时）通过 Telegram 发送前一天的规则流量消耗记录（每条规则的上传 / 下载 / 合计，以及全体合计）；首次运行只记基线不补发，关闭时只推进日期游标不发送；发送结果写入通知历史（事件 `daily_traffic`）。
- 新增按规则汇总的时间窗口流量查询 `query_rule_traffic_totals`（SQLite / PostgreSQL 同步实现）与每日报表调度器 `service::daily_traffic`。
## 2026-12-30：功能增强批次（安全、运维与可视化）

- 管理员安全中心：TOTP 两步验证、登录 IP 白名单、登录会话记录与强制下线、API Token（明文只在创建时返回一次，库内仅存 SHA-256）与敏感操作二次确认；新增 `/security-settings` 页面。
- 配置备份与恢复：新增 `GET /api/v1/admin/config/export` 与 `POST /api/v1/admin/config/import`，可导出并恢复设备分组、隧道配置、转发规则及目标、站点设置、通知设置、延迟监控目标、全局流量策略和健康检查配置；默认隐藏 token 等敏感字段（可选包含），支持合并 / 覆盖两种恢复模式，覆盖前自动保存恢复点。
- 全局流量自动控制：按整个服务器设置每日 / 每月流量上限，超额后暂停全部规则、统一限速或仅通知，支持周期自动清零；新增 `/traffic-control` 页面。该策略是全局单一策略，不按单条规则设置。
- 健康检查增强：面板侧 HTTP / HTTPS / TCP / UDP 探测，连续失败达到阈值可自动重启关联规则；节点诊断补充在线状态、最后上报时间、监听错误、节点版本、配置协议兼容性与约 7 天在线率采样；新增 `/health-checks` 页面。
- Prometheus 指标：新增 `/metrics` 与 `/api/v1/metrics`，输出规则流量、节点在线数、连接数、CPU / 内存、延迟与健康检查状态等只读聚合指标，不输出 token / 密码 / 会话明文。
- 面板更新与回滚：面板更新状态增加可回滚版本信息，新增 `POST /api/v1/system/panel-update/rollback`；主机侧通过 systemd path unit 与 root 状态文件校验后回滚到上一版本，前端更新按钮增加“回滚到上一版本”。
- 规则拖拽排序：转发规则新增 `sort_order` 字段（SQLite 迁移 51 / PostgreSQL 迁移 34）、`PUT /api/v1/rules/order` 接口与前端拖拽排序弹窗。
- 流量与延迟热力图：仪表盘新增近 7 天流量热力图；延迟矩阵新增节点 × 目标延迟热力图（绿色 → 黄色 → 红色）。
- 实时连接列表：节点状态上报新增连接快照（TCP / TLS / WS 连接与 UDP 会话的规则、协议、客户端、目标、已连接时长，单节点上限 500 条），面板新增 `GET /api/v1/admin/connections` 与 `/connections` 页面，可按规则、分组、节点、协议筛选并自动刷新；节点状态列表接口会剔除连接快照明细以保持响应精简。
- 节点拓扑图：新增 `/topology` 页面，以 入口分组 → 转发规则 → 出口分组 三列流程图展示分组、节点在线状态与规则连线，直连规则的目标显示在规则卡片上。
- 操作审计日志导出：新增 `GET /api/v1/admin/audit-log/export`，按当前动作筛选导出带 BOM 的 UTF-8 CSV，正确转义并防止表格公式注入；审计页面新增“导出 CSV”按钮，导出行为本身也会写入审计。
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
bash scripts/release-check.sh panel 1.4.1
bash scripts/release-check.sh node 1.4.0
```

本次验证结果：前端类型检查、Lint、50 个测试文件共 764 项测试和生产构建全部通过；Rust 格式检查、`cargo clippy --workspace --all-targets -- -D warnings` 与 workspace 测试（节点 267、共享 29、面板 668，共 964 项）全部通过；Shell 语法及部署、更新、镜像、节点安装脚本测试全部通过；`release-check.sh panel 1.4.1` 与 `release-check.sh node 1.4.0` 均为 84 OK / 0 FAIL。

如修改了 Rust 代码，另外执行：

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast
```
