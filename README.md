# RelayPanel — BBLB-Byte Private Edition

A private, single-admin build of RelayPanel for personal TCP/UDP port-forwarding management.

- Repository: [BBLB-Byte/relay-panel](https://github.com/BBLB-Byte/relay-panel)
- License: [Apache-2.0](LICENSE)
- Chinese documentation: [README.zh-CN.md](README.zh-CN.md)

## About This Fork

This repository is maintained for private personal use. The panel is simplified to a single-admin workflow:

- **Removed:** plan shop, plan management, redeem codes, billing/top-up UI
- **Removed:** public registration and registration settings
- **Removed:** user management page and its HTTP API
- **Removed:** announcements, email/SMTP notifications, and base/system settings
- **Kept:** forwarding rules, device groups, node status, network monitoring, traffic history, audit log, site settings, Telegram notifications, and account management
- **Added:** self-service username change in Personal Center, alongside password change

## Features

- Multi-target TCP/UDP forwarding with failover, round-robin load balancing, DDNS targets, and circuit-breaker recovery
- PROXY protocol and chained relay support
- Per-rule rate limits, concurrent connection caps, diagnostics, and single/batch/scheduled restarts
- Node telemetry, Telegram alerts, one-click systemd upgrades, and TCP/ICMP network monitoring
- 1 / 7 / 30-day traffic charts and device-group management
- Single-admin security: random one-time initial `admin` password, forced password change, JWT sessions, node bearer tokens, and audit logging
- No public registration or multi-user administration surface

## Screenshots

<table>
  <tr>
    <th width="50%">Dashboard</th>
    <th width="50%">Node Status</th>
  </tr>
  <tr>
    <td><a href="docs/screenshots/en/dashboard.png"><img src="docs/screenshots/en/dashboard.png" alt="Dashboard" /></a></td>
    <td><a href="docs/screenshots/en/nodes.png"><img src="docs/screenshots/en/nodes.png" alt="Node Status" /></a></td>
  </tr>
  <tr>
    <th colspan="2">Forward Rules</th>
  </tr>
  <tr>
    <td colspan="2" align="center"><a href="docs/screenshots/en/rules.png"><img src="docs/screenshots/en/rules.png" alt="Forward Rules" /></a></td>
  </tr>
  <tr>
    <th colspan="2">Network Monitor</th>
  </tr>
  <tr>
    <td colspan="2" align="center"><a href="docs/screenshots/en/latency.png"><img src="docs/screenshots/en/latency.png" alt="Network Monitor" /></a></td>
  </tr>
</table>

<sub>Lines and addresses in the screenshots are fictional demo data.</sub>

## Quick Start

### Requirements

- Debian / Ubuntu server (or another Linux host with Docker and Docker Compose)
- Git access to the private `BBLB-Byte/relay-panel` repository (SSH key or authenticated HTTPS)
- `sudo` access for first-time Docker deployment

### 1. Deploy the Panel

The repository is private, so clone it with an account that has access:

```bash
git clone git@github.com:BBLB-Byte/relay-panel.git
cd relay-panel
```

Build and start from the local checkout. `RELAYPANEL_BUILD_LOCAL=1` avoids depending on registry images while the repository is private:

```bash
sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
```

`deploy.sh` generates `.env`, starts the panel, and checks `/api/v1/health`. The initial admin password is printed once in the panel logs:

```bash
docker compose logs panel
```

Open `http://<server-ip>:18888`, log in as `admin`, and change the password when prompted.

If you forget the password later:

```bash
docker compose exec panel relaypanel-entrypoint ./relay-panel reset-admin-password
```

### 2. Connect a Forwarding Node

1. In the panel, open **Device Groups**, create an inbound group, and copy its node token.
2. On the node server, either build from this private repository:

```bash
git clone git@github.com:BBLB-Byte/relay-panel.git
cd relay-panel
cargo build --release -p relay-node
```

or, after the repository is made public and node releases are published, use this repository's installer:

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/BBLB-Byte/relay-panel/main/scripts/relay-node-install.sh) \
  -t <node-token> -u https://<panel-domain>
```

> While the repository is private, unauthenticated Raw GitHub URLs are not reachable. Use the local clone/build path or provide GitHub credentials to your deployment workflow.

See [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md), [docs/REVERSE-PROXY.md](docs/REVERSE-PROXY.md), and [docs/NODE.md](docs/NODE.md) for detailed setup.

## Architecture

```text
   Browser (React UI)               relay-node (Tokio TCP/UDP)
         │                                    ▲
         ▼                                    │
    relay-panel   ◄─── WebSocket config push + HTTP status reports ───┘
     (Axum API)                               │
         │                                    ▼
   SQLite / PostgreSQL                 Forward traffic to real targets
```

Panel releases use `v*` tags; node releases use `node-v*` tags. The two tracks can be upgraded independently.

## Updating

From a private clone on the server:

```bash
cd /opt/relay-panel
git pull --quiet
sudo RELAYPANEL_BUILD_LOCAL=1 ./deploy.sh
```

If your deployment uses published GHCR images from this repository, you can omit `RELAYPANEL_BUILD_LOCAL=1` after the release workflow has published `ghcr.io/bblb-byte/relay-panel-*` images.

## Documentation

| Document | Description |
|---|---|
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | Panel deployment, environment variables, SQLite / PostgreSQL, backups |
| [docs/REVERSE-PROXY.md](docs/REVERSE-PROXY.md) | Caddy / Nginx reverse proxy, HTTPS, `PUBLIC_PANEL_URL` |
| [docs/NODE.md](docs/NODE.md) ([中文](docs/NODE.zh-CN.md)) | Node installation, tuning, file-descriptor limits, upgrades |
| [docs/VERSIONS.md](docs/VERSIONS.md) | Release and version synchronization checklist |
| [CHANGELOG.md](CHANGELOG.md) | Panel changelog (`v*`) |
| [CHANGELOG-NODE.md](CHANGELOG-NODE.md) | Node changelog (`node-v*`) |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Repository conventions |

## Local Development

```bash
cargo build && cargo run -p relay-panel &   # API on :18888
cd frontend && npm install && npm run dev   # UI on :5173
cargo test --workspace                      # Rust tests
```

## License

This project is distributed under the **Apache-2.0** license. See [LICENSE](LICENSE). This repository is a modified private edition; the original open-source project and its contributors retain their copyrights.
