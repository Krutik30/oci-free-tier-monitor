# InfraPulse

A lightweight personal infrastructure monitor for a single Linux host, built for an **Oracle Cloud Always Free Ubuntu VM**.

One Rust binary inspects the machine it runs on, records history in SQLite, and serves its own dashboard and API. It is a practical personal tool, not an enterprise monitoring platform.

> **Status: implemented, not yet compiled.** The full application is written: backend, dashboard, collectors, advisor, authentication, scripts, CI and docs. It was written on a machine without a Rust toolchain, so **it has not been compiled or run yet**. The first run of the GitHub Actions **CI** workflow is the first build, test and end-to-end smoke test. Expect to fix compile errors there before tagging a release. Shell scripts were checked with `shellcheck` and `app.js` with `node --check`.

## Features

- **Host discovery:** hostname, OS, kernel, architecture, uptime, boot time, CPU model, vendor and cores, RAM, swap, filesystems, block devices, network interfaces and IP addresses.
- **Live metrics:** CPU (overall and per core), load, memory, swap, disk, and network throughput, refreshed automatically.
- **History in SQLite:** CPU, memory, swap, storage and network charts (1 hour to 30 days), with configurable retention and automatic pruning.
- **Alerts:** warning and critical thresholds for CPU, memory, swap and every filesystem, plus failed systemd units, with history.
- **Processes and services:** a sortable, filterable process list; systemd units; Docker containers; PostgreSQL, Nginx, Redis and Ollama (with model inventory); listening ports with exposure. Every probe is optional.
- **Oracle Cloud:** verified IMDSv2 metadata (shape, OCPUs, memory, region, AD) kept separate from guest OS figures and from tenancy quotas, which InfraPulse cannot see.
- **Deployment Advisor:** Suitable, Limited or Not recommended verdicts for Rust APIs, lightweight web apps, PostgreSQL, Redis, Nginx, Docker and Ollama, with requirements, headroom, projected pressure, reasoning and limitations.
- **Security:** binds to localhost by default; login required; Argon2id passwords; hashed sessions and tokens; read-only API tokens; CSRF header; login rate limiting; strict CSP; hardened systemd unit; no shell execution.

**Not included, on purpose:** remote process or service control, command execution, multi-user roles, multi-host monitoring, Docker/Kubernetes/Prometheus/Grafana, and any frontend build toolchain.

## Architecture

```
infrapulse (one binary, one process, one systemd service)
├── Axum server ── embedded dashboard (HTML/CSS/vanilla JS) + JSON API under /api
├── collector thread ── sysinfo + /proc ──► memory snapshot ──► SQLite ──► alerts
├── services task (60 s) ── systemctl, Docker socket, pg_isready, Ollama API, ports
├── OCI task ── IMDSv2 (only on Oracle Cloud)
└── retention task (hourly)
```

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Quick start (Oracle Ubuntu VM)

1. Push this repository to GitHub and let **CI** pass.
2. Tag a release (`git tag v0.1.0 && git push origin v0.1.0`). The **Release** workflow publishes the amd64 and arm64 archives, the scripts and `SHA256SUMS`.
3. On the VM:
   ```bash
   BASE=https://github.com/<owner>/<repo>/releases/latest/download
   curl -fsSLO "$BASE/install.sh" && curl -fsSLO "$BASE/SHA256SUMS"
   sha256sum -c --ignore-missing SHA256SUMS
   sudo bash install.sh --release-url "$BASE"
   sudo cat /etc/infrapulse/initial-admin-password
   ```
4. From your PC: `ssh -L 8080:127.0.0.1:8080 ubuntu@<vm-ip>`, then open <http://localhost:8080> and sign in as `admin`.

No Rust, Cargo, Node.js or npm is needed on the VM. The release URL is never hard-coded: you pass your own with `--release-url`, or set `RELEASE_BASE_URL_DEFAULT` in `deploy/install.sh`.

| Task | Command |
|---|---|
| Update (keeps config and data, rolls back on failure) | `sudo /opt/infrapulse/update.sh` |
| Uninstall (asks about your data) | `sudo /opt/infrapulse/uninstall.sh` |
| Reset password | `sudo -u infrapulse /opt/infrapulse/infrapulse reset-password --config /etc/infrapulse/infrapulse.env` |
| Logs | `journalctl -u infrapulse -f` |

Full guide: [docs/INSTALLATION.md](docs/INSTALLATION.md).

## Remote access

| Mode | How | Ports opened |
|---|---|---|
| Localhost (default) | SSH tunnel | none |
| **Tailscale (recommended)** | `sudo tailscale serve --bg 8080` gives you HTTPS at `https://<vm>.<tailnet>.ts.net` | none |
| Public IP (optional) | Nginx with TLS in front, limited to your IP | 443, opened by you in OCI and iptables |

No domain name is required. Plain HTTP over a public IP would send your password unencrypted, so don't use it. See [docs/SECURITY.md](docs/SECURITY.md) and [docs/ORACLE_CLOUD.md](docs/ORACLE_CLOUD.md).

## Configuration

`/etc/infrapulse/infrapulse.env` (example: [deploy/infrapulse.env.example](deploy/infrapulse.env.example)):

| Variable | Default | Meaning |
|---|---|---|
| `INFRAPULSE_BIND` | `127.0.0.1:8080` | Listen address |
| `INFRAPULSE_DATA_DIR` | `./data` (installer sets `/var/lib/infrapulse`) | SQLite location |
| `INFRAPULSE_COLLECT_INTERVAL_SECS` | `15` | Initial collection interval (then set in Settings) |
| `INFRAPULSE_RETENTION_DAYS` | `7` | Initial history retention (then set in Settings) |
| `INFRAPULSE_OCI_METADATA` | `auto` | `auto`, `on` or `off` |
| `INFRAPULSE_SECURE_COOKIES` | `auto` | `auto`, `true` or `false` |
| `INFRAPULSE_SESSION_TTL_HOURS` | `12` | Login lifetime |
| `INFRAPULSE_TRUST_PROXY` | `false` | Trust `X-Forwarded-*` from a local Nginx |
| `INFRAPULSE_OLLAMA_ADDR` | `127.0.0.1:11434` | Ollama API address |
| `RUST_LOG` | `info` | Log level |

## API

Every route is under `/api`. Use a session cookie (the dashboard) or `Authorization: Bearer <token>` (read-only tokens created under Settings):

```bash
curl -H "Authorization: Bearer ipt_..." http://127.0.0.1:8080/api/metrics/current
```

Endpoints: `health`, `auth/login|logout|me|password`, `overview`, `host`, `oci`, `metrics/current`, `metrics/history?range=`, `processes`, `services`, `advisor`, `alerts`, `settings`, `tokens`. The full table is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#api).

## Project layout

```
Cargo.toml
src/            Rust backend (main, config, db, settings, auth, api, web, tasks, alerts, advisor, httpc, collectors/)
migrations/     SQLite schema
web/            Dashboard (embedded into the binary at compile time)
deploy/         install.sh, update.sh, uninstall.sh, infrapulse.service, infrapulse.env.example
scripts/        smoke-test.sh (end-to-end test used by CI)
.github/        CI and release workflows (Linux amd64 + arm64)
docs/           ARCHITECTURE, INSTALLATION, ORACLE_CLOUD, SECURITY, TROUBLESHOOTING
```

## Development

There is no local toolchain requirement: GitHub Actions builds and tests everything.

- **CI** (`.github/workflows/ci.yml`) runs on every push: build, unit and router tests, an end-to-end smoke test against the real binary, shellcheck, and a JS syntax check. Formatting and Clippy run too, but are informational for now.
- **Release** (`.github/workflows/release.yml`) runs on `v*` tags. It cross-compiles the ARM64 build on Ubuntu 22.04, starts it under QEMU, smoke-tests the AMD64 build, and publishes the release.

With Rust installed (for example in WSL): `cargo test`, `cargo run`, `scripts/smoke-test.sh target/debug/infrapulse`.

## Acceptance criteria

| # | Criterion | Implemented in | Verified by |
|---|---|---|---|
| 1 | Single binary serves the whole dashboard | `src/web.rs` (`include_str!`) | CI smoke test (pending first run) |
| 2 | Dashboard shows real machine information | `src/collectors/*`, `web/app.js` | CI smoke test checks the API with real host data (pending) |
| 3 | Metrics update automatically | collector thread, dashboard polling | manual check on a host (pending) |
| 4 | Historical metrics persisted | `metrics` table, `/api/metrics/history` | unit tests + smoke test (pending) |
| 5 | Processes and services inspectable | `/api/processes`, `/api/services` | smoke test (pending) |
| 6 | Hosting recommendations work | `src/advisor.rs` | unit tests + smoke test (pending) |
| 7 | Authentication protects access | `src/auth.rs` | router tests + smoke test (pending) |
| 8 | GitHub Actions builds ARM64 and AMD64 | `release.yml` | first tagged release (pending) |
| 9 | No toolchain needed on Oracle | prebuilt binaries + `install.sh` | first install on a VM (pending) |
| 10 | Install, update and uninstall automated and documented | `deploy/*.sh`, `docs/INSTALLATION.md` | shellcheck passed; real VM run pending |

## Known limitations

- Not compiled or executed yet (see Status above).
- Prebuilt binaries need glibc 2.35+ (Ubuntu 22.04 or newer).
- Without extra privileges, some details are hidden: Docker containers (needs the root-equivalent `docker` group) and the owners of other users' listening sockets. This is documented, not worked around.
- Advisor figures are estimates from typical footprints, not performance guarantees.
- Tenancy quotas and remaining Always Free allowance are not visible from inside a VM and are never guessed.
