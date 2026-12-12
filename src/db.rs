//! SQLite access: one connection behind a mutex, schema migrations and
//! retention. SQLite is never exposed over HTTP; only typed queries run here.

use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

/// Ordered list of migrations. Index + 1 is the schema version.
const MIGRATIONS: &[&str] = &[include_str!("../migrations/001_init.sql")];

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    /// Open (creating if needed) the database in `data_dir` with private
    /// permissions, then apply pending migrations.
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("cannot create data directory {}", data_dir.display()))?;
        set_mode(data_dir, 0o700);
        let path = data_dir.join("infrapulse.db");
        let conn = Connection::open(&path)
            .with_context(|| format!("cannot open database {}", path.display()))?;
        let db = Self::init(conn)?;
        // After migrations the database (and its WAL files) certainly exist.
        for suffix in ["", "-wal", "-shm"] {
            let p = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            if p.exists() {
                set_mode(&p, 0o600);
            }
        }
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        // auto_vacuum only takes effect before the first table is created.
        run_pragma(&conn, "PRAGMA auto_vacuum = INCREMENTAL")?;
        run_pragma(&conn, "PRAGMA journal_mode = WAL")?;
        run_pragma(&conn, "PRAGMA synchronous = NORMAL")?;
        run_pragma(&conn, "PRAGMA foreign_keys = ON")?;
        migrate(&mut conn)?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    /// Run a closure on the connection from synchronous code (collector thread, CLI).
    pub fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> Result<T> {
        let mut guard = self.conn.lock().map_err(|_| anyhow!("database lock poisoned"))?;
        f(&mut guard).map_err(anyhow::Error::from)
    }

    /// Run a closure on the connection from async code without blocking the runtime.
    pub async fn call<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let db = self.clone();
        tokio::task::spawn_blocking(move || db.with(f)).await?
    }
}

/// Execute a PRAGMA (or any statement) and discard any rows it returns.
fn run_pragma(conn: &Connection, sql: &str) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate() {
        let version = i as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)
            .with_context(|| format!("migration {version} failed"))?;
        tx.execute_batch(&format!("PRAGMA user_version = {version}"))?;
        tx.commit()?;
        tracing::info!(version, "applied database migration");
    }
    Ok(())
}

pub fn schema_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

/// Delete data older than the retention window and reclaim free pages.
pub fn prune(conn: &Connection, now: i64, retention_days: u32) -> rusqlite::Result<usize> {
    let cutoff = now - i64::from(retention_days) * 86_400;
    let mut n = conn.execute("DELETE FROM metrics WHERE ts < ?1", params![cutoff])?;
    n += conn.execute(
        "DELETE FROM alerts WHERE resolved_at IS NOT NULL AND resolved_at < ?1",
        params![cutoff],
    )?;
    n += conn.execute("DELETE FROM sessions WHERE expires_at < ?1", params![now])?;
    run_pragma(conn, "PRAGMA incremental_vacuum")?;
    Ok(n)
}

/// Key/value helpers for the settings table.
pub fn get_setting(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
}

pub fn put_setting(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)) {
        tracing::warn!(path = %path.display(), error = %e, "could not restrict permissions");
    }
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_and_is_idempotent() {
        let db = Db::open_in_memory().unwrap();
        let v = db.with(|c| schema_version(c)).unwrap();
        assert_eq!(v, MIGRATIONS.len() as i64);
        // Running migrate again must not fail or change the version.
        db.with(|c| {
            migrate(c).map_err(|e| rusqlite::Error::InvalidParameterName(e.to_string()))?;
            schema_version(c)
        })
        .map(|v2| assert_eq!(v, v2))
        .unwrap();
    }

    #[test]
    fn prune_removes_old_rows() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            for ts in [100_i64, 200, 10_000_000] {
                c.execute(
                    "INSERT INTO metrics VALUES (?1,1,0,0,0,1,1,1,0,0,1,1,1,0,0)",
                    params![ts],
                )?;
            }
            prune(c, 10_000_000, 1)?;
            c.query_row("SELECT COUNT(*) FROM metrics", [], |r| r.get::<_, i64>(0))
        })
        .map(|n| assert_eq!(n, 1))
        .unwrap();
    }

    #[test]
    fn settings_round_trip() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            put_setting(c, "k", "1")?;
            put_setting(c, "k", "2")?;
            get_setting(c, "k")
        })
        .map(|v| assert_eq!(v.as_deref(), Some("2")))
        .unwrap();
    }
}
