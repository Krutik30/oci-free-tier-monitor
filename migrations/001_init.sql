-- InfraPulse schema v1.
-- Applied once by src/db.rs; the version is tracked with PRAGMA user_version.

-- One row per collection cycle. Bounded by the retention job.
CREATE TABLE IF NOT EXISTS metrics (
    ts            INTEGER PRIMARY KEY,   -- unix seconds
    cpu_pct       REAL    NOT NULL,
    load1         REAL    NOT NULL,
    load5         REAL    NOT NULL,
    load15        REAL    NOT NULL,
    mem_total     INTEGER NOT NULL,
    mem_used      INTEGER NOT NULL,
    mem_available INTEGER NOT NULL,
    swap_total    INTEGER NOT NULL,
    swap_used     INTEGER NOT NULL,
    disk_total    INTEGER NOT NULL,      -- root filesystem
    disk_used     INTEGER NOT NULL,
    disk_max_pct  REAL    NOT NULL,      -- fullest monitored filesystem
    net_rx_bps    REAL    NOT NULL,
    net_tx_bps    REAL    NOT NULL
);

-- Single JSON document under key 'app' (see src/settings.rs).
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE,
    password_hash TEXT    NOT NULL,      -- Argon2id PHC string
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

-- Only the SHA-256 of the session id is stored.
CREATE TABLE IF NOT EXISTS sessions (
    id_hash    TEXT    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS sessions_expires ON sessions(expires_at);

-- Only the SHA-256 of the token is stored; `prefix` lets the user recognise it.
CREATE TABLE IF NOT EXISTS api_tokens (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL UNIQUE,
    prefix       TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER
);

CREATE TABLE IF NOT EXISTS alerts (
    id          INTEGER PRIMARY KEY,
    key         TEXT    NOT NULL,        -- e.g. 'cpu', 'disk:/', 'service:nginx.service'
    level       TEXT    NOT NULL,        -- 'warning' | 'critical'
    message     TEXT    NOT NULL,
    value       REAL,
    threshold   REAL,
    started_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE INDEX IF NOT EXISTS alerts_key_open ON alerts(key, resolved_at);
CREATE INDEX IF NOT EXISTS alerts_started ON alerts(started_at);
