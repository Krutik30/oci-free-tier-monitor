# Architecture

InfraPulse is **one Rust binary** running as **one process** under **one systemd service**. It serves the dashboard and the JSON API from the same Axum server and collects metrics in the background.

```
┌──────────────────────────── infrapulse serve ─────────────────────────────┐
│                                                                           │
│  Tokio runtime (2 worker threads)                                         │
│  ├─ Axum HTTP server                                                      │
│  │    ├─ security-headers middleware (CSP, nosniff, frame deny, no-store) │
│  │    ├─ public:    /  /app.js  /app.css  /favicon.svg                    │
│  │    │             /api/health  /api/auth/login  /api/auth/logout        │
│  │    └─ require_auth middleware ─► all other /api/* routes               │
│  ├─ services task   (every 60 s)  systemctl, Docker socket, pg_isready,   │
│  │                                Ollama API, nginx -v, /proc/net/tcp     │
│  ├─ OCI task        (start + 6 h) http://169.254.169.254/opc/v2/          │
│  └─ retention task  (hourly)      prune metrics / alerts / sessions       │
│                                                                           │
│  "collector" OS thread (every N s, default 15)                            │
│     sysinfo (CPU, memory, disks) + /proc (network, processes)             │
│     ─► in-memory snapshot ─► SQLite row ─► alert evaluation               │
│                                                                           │
│  SQLite (single connection behind a mutex, WAL mode)                      │
└───────────────────────────────────────────────────────────────────────────┘
```

## Source layout

| Path | Responsibility |
|---|---|
| `src/main.rs` | CLI (`serve`, `init`, `reset-password`, `check-config`, `version`), runtime setup, graceful shutdown |
| `src/config.rs` | Configuration from environment variables and `/etc/infrapulse/infrapulse.env` |
| `src/db.rs` | SQLite open, permissions, migrations (`PRAGMA user_version`), retention |
| `src/settings.rs` | Settings stored in SQLite (interval, retention, thresholds) |
| `src/state.rs` | Shared `App` state and the HTTP error type |
| `src/auth.rs` | Admin account, Argon2id, sessions, CSRF check, API tokens, login rate limit |
| `src/api.rs` | JSON handlers |
| `src/web.rs` | Router, embedded dashboard assets, security headers, router tests |
| `src/tasks.rs` | Collector thread and background tasks |
| `src/alerts.rs` | Threshold checks and alert lifecycle |
| `src/advisor.rs` | Deployment Capacity Advisor (pure functions + tests) |
| `src/httpc.rs` | Minimal HTTP/1.0 GET client for local endpoints (OCI metadata, Ollama, Docker socket) |
| `src/collectors/system.rs` | Host identity, CPU, memory, filesystems, block devices, network counters |
| `src/collectors/processes.rs` | Process list from `/proc` with CPU deltas |
| `src/collectors/services.rs` | systemd, Docker, PostgreSQL, Nginx, Redis, Ollama, interface addresses |
| `src/collectors/ports.rs` | Listening TCP sockets and their owners |
| `src/collectors/oci.rs` | OCI detection and metadata parsing (with redaction) |
| `migrations/` | SQL schema, embedded at compile time |
| `web/` | `index.html`, `app.css`, `app.js`, `favicon.svg`, embedded at compile time |
| `deploy/` | `install.sh`, `update.sh`, `uninstall.sh`, systemd unit, example config |
| `scripts/smoke-test.sh` | End-to-end test against a running binary (used by CI) |

## Data flow

1. **Collector thread.** On each cycle it reads CPU usage (averaged since the previous cycle), memory, filesystems, `/proc/net/dev` and every `/proc/<pid>/stat`. The snapshot is stored in memory for the API, written as one row to `metrics`, and checked against thresholds. CPU alerts use the average of the last 4 samples, so a short spike does not page you.
2. **Services task.** Every 60 seconds it runs a fixed set of read-only probes. Each probe tolerates a missing tool, socket or service. Failed systemd units become alerts if that option is enabled.
3. **OCI task.** It checks the DMI asset tag and, when it matches (or `INFRAPULSE_OCI_METADATA=on`), queries IMDSv2. Results are labelled `verified`, `inferred`, `not_detected` or `disabled`.
4. **API.** Handlers read the in-memory snapshot or query SQLite. History is averaged into about 240 buckets per range, so every chart stays small.
5. **Dashboard.** Static files with no build step. `app.js` polls the API: the overview every 10 s, history every 60 s, processes every 10 s and services every 30 s. Polling pauses while the browser tab is hidden.

## Database schema

Defined in `migrations/001_init.sql` and applied once. The version is tracked with `PRAGMA user_version`.

| Table | Contents | Growth |
|---|---|---|
| `metrics` | One row per cycle: CPU, load, memory, swap, root disk, fullest disk, network rates | Pruned after `retention_days` (default 7; about 40k rows, a few MB) |
| `alerts` | Open and resolved alerts | Resolved alerts pruned after the retention window |
| `settings` | One JSON document | Constant |
| `users` | The `admin` account (Argon2id hash) | Constant |
| `sessions` | SHA-256 of session ids with expiry | Expired sessions pruned hourly |
| `api_tokens` | SHA-256 of tokens, name and prefix | At most 20 |

New migrations go in `migrations/NNN_name.sql` and are appended to the `MIGRATIONS` list in `src/db.rs`. Never edit an applied migration. `update.sh` copies the database before a new version starts, so a failed migration can be rolled back.

## API

The dashboard uses all of these endpoints. Tokens are sent as `Authorization: Bearer <token>`.

| Method | Path | Auth | Purpose |
|---|---|---|---|
| GET | `/api/health` | none | Liveness/readiness (`status`, `ready`, `version`) with no host details |
| POST | `/api/auth/login` | none | `{username, password}` → session cookie. Rate limited |
| POST | `/api/auth/logout` | none | Deletes the session and clears the cookie |
| GET | `/api/auth/me` | session/token | Who am I |
| POST | `/api/auth/password` | session + CSRF | `{current_password, new_password}` |
| GET | `/api/overview` | session/token | Identity, current metrics, health, alerts, services, warnings |
| GET | `/api/host` | session/token | Hardware, OS, filesystems, block devices, interfaces |
| GET | `/api/oci` | session/token | OCI detection result and redacted metadata |
| GET | `/api/metrics/current` | session/token | Latest snapshot |
| GET | `/api/metrics/history?range=1h\|6h\|24h\|7d\|30d` | session/token | Bucketed history |
| GET | `/api/processes?sort=cpu\|mem\|pid\|name\|user\|threads&order=asc\|desc&q=&limit=` | session/token | Processes |
| GET | `/api/services` | session/token | systemd units, known services, Docker, Ollama, listening ports |
| GET | `/api/advisor` | session/token | Deployment Capacity Advisor report |
| GET | `/api/alerts?active=true&limit=` | session/token | Alerts |
| GET | `/api/settings` | session/token | Settings and runtime info |
| PUT | `/api/settings` | session + CSRF | Replace settings (validated) |
| GET/POST | `/api/tokens` | session (+ CSRF for POST) | List/create tokens. The plain token is returned once |
| DELETE | `/api/tokens/:id` | session + CSRF | Revoke a token |

Errors use the shape `{"error": "message"}` with a matching HTTP status.

## Deployment Capacity Advisor

`advisor::advise` is a pure function, which keeps it unit-testable:

- **Total** is what the guest OS reports.
- **Available** is free now. For CPU this is the idle share averaged over the last hour. For memory, the lower of current and the lowest value in the last hour is used.
- **Reserve** is held back for the OS and spikes: 10% of RAM (256 MB to 1 GB) and 5% of disk (1 to 10 GB).
- **Headroom** is available minus reserve. Each workload has minimum and recommended CPU, RAM and disk figures. The verdict is *Not recommended* below the minimum, *Limited* below the recommendation, and *Suitable* otherwise.
- Pressure is the projected usage after adding the recommended size.
- Limitations are written per workload (I/O, ARM64 images, firewall, GPU, and so on).

The figures are typical footprints, not measurements of your workload. The report says so on every page.

## Design decisions

- **No frontend toolchain.** Plain HTML, CSS and JS are embedded with `include_str!`, so the release is one file and needs no Node.js.
- **No HTTP client crate.** The three plain-HTTP local endpoints need only a ~100-line HTTP/1.0 client. That avoids pulling in TLS and connection-pool dependencies.
- **Synchronous collector on its own thread.** `/proc` reads are blocking; a dedicated thread keeps them off the async runtime.
- **One SQLite connection.** Writes are tiny and infrequent, and the mutex keeps things simple.
- **Read-only by construction.** No handler takes user input that reaches a command, a path or SQL text. The commands InfraPulse runs are fixed in the source.

## Resource targets

The process is designed to stay around 20 to 40 MB of RSS and well under 1% of one core at the 15-second default. The systemd unit caps memory at 160 MB. These are targets: measure them on your VM with `systemctl status infrapulse` and the Processes page.
