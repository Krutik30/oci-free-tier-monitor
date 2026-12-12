//! InfraPulse: a lightweight personal infrastructure monitor.
//!
//! One binary, one process: an Axum server that serves the embedded dashboard
//! and JSON API, plus background collectors writing to SQLite.

mod advisor;
mod alerts;
mod api;
mod auth;
mod collectors;
mod config;
mod db;
mod httpc;
mod settings;
mod state;
mod tasks;
mod util;
mod web;

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use anyhow::{bail, Context, Result};

use crate::{config::Config, db::Db, settings::Settings, state::App};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
InfraPulse - lightweight personal infrastructure monitor

USAGE:
    infrapulse [COMMAND] [--config <FILE>]

COMMANDS:
    serve            Run the web server and collectors (default)
    init             Create the database and admin user; prints a new
                     admin password to stdout only if one was created
    reset-password   Set a new random admin password, print it to stdout
                     and sign out all sessions
    check-config     Print the effective configuration and exit
    version          Print the version
    help             Show this help

OPTIONS:
    -c, --config <FILE>   Environment-style config file
                          (default: /etc/infrapulse/infrapulse.env if present)

Configuration variables are documented in deploy/infrapulse.env.example.";

enum Command {
    Serve,
    Init,
    ResetPassword,
    CheckConfig,
    Version,
    Help,
}

fn parse_args() -> Result<(Command, Option<PathBuf>)> {
    let mut args = std::env::args().skip(1);
    let mut command = None;
    let mut config = None;
    while let Some(arg) = args.next() {
        let cmd = match arg.as_str() {
            "-c" | "--config" => {
                config = Some(PathBuf::from(args.next().context("--config needs a file path")?));
                continue;
            }
            "serve" => Command::Serve,
            "init" => Command::Init,
            "reset-password" => Command::ResetPassword,
            "check-config" => Command::CheckConfig,
            "version" | "--version" | "-V" => Command::Version,
            "help" | "--help" | "-h" => Command::Help,
            other => bail!("unknown argument {other:?}; run `infrapulse help`"),
        };
        if command.is_some() {
            bail!("only one command may be given");
        }
        command = Some(cmd);
    }
    Ok((command.unwrap_or(Command::Serve), config))
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Logs go to stderr so stdout stays clean for `init` / `reset-password`.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .with_target(false)
        .init();
}

fn main() -> ExitCode {
    init_tracing();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let (command, config_path) = parse_args()?;
    match command {
        Command::Version => println!("infrapulse {VERSION}"),
        Command::Help => println!("{USAGE}"),
        Command::CheckConfig => {
            let cfg = Config::load(config_path.as_deref())?;
            println!("config file      : {}", cfg.source.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(none)".into()));
            println!("bind             : {}", cfg.bind);
            println!("data dir         : {}", cfg.data_dir.display());
            println!("initial interval : {}s", cfg.collect_interval_secs);
            println!("initial retention: {} days", cfg.retention_days);
            println!("OCI metadata     : {:?}", cfg.oci_mode);
            println!("secure cookies   : {:?}", cfg.secure_cookies);
            println!("session TTL      : {}h", cfg.session_ttl_hours);
            println!("trust proxy      : {}", cfg.trust_proxy);
            if !cfg.is_loopback_only() {
                println!("WARNING: not bound to localhost; see docs/SECURITY.md");
            }
        }
        Command::Init => {
            let cfg = Config::load(config_path.as_deref())?;
            let db = Db::open(&cfg.data_dir)?;
            db.with(|c| Settings::load_or_seed(c, &cfg))?;
            match auth::create_admin_if_missing(&db)? {
                Some(password) => println!("{password}"),
                None => eprintln!("InfraPulse is already initialized (admin user exists); nothing changed."),
            }
        }
        Command::ResetPassword => {
            let cfg = Config::load(config_path.as_deref())?;
            let db = Db::open(&cfg.data_dir)?;
            let password = auth::reset_admin_password(&db)?;
            println!("{password}");
        }
        Command::Serve => {
            let cfg = Config::load(config_path.as_deref())?;
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(8)
                .enable_all()
                .build()?
                .block_on(serve(cfg))?;
        }
    }
    Ok(())
}

async fn serve(cfg: Config) -> Result<()> {
    tracing::info!(version = VERSION, data_dir = %cfg.data_dir.display(), "starting InfraPulse");
    let db = Db::open(&cfg.data_dir)?;
    let settings = db.with(|c| Settings::load_or_seed(c, &cfg))?;

    if let Some(password) = auth::create_admin_if_missing(&db)? {
        let path = cfg.data_dir.join("initial-admin-password");
        write_secret_file(&path, &password)?;
        tracing::warn!(
            path = %path.display(),
            "created the admin user; its initial password was written to this file (delete it after signing in)"
        );
    }

    let dummy_hash = auth::hash_password(&auth::random_hex(16))?;
    let host = collectors::system::SystemCollector::new().host_static();
    tracing::info!(hostname = %host.hostname, os = %host.os_pretty, arch = %host.arch, cores = host.cpu.logical_cores, "host detected");

    let app = Arc::new(App::new(cfg.clone(), db, settings, host, dummy_hash));
    tasks::spawn_all(app.clone());

    let listener = tokio::net::TcpListener::bind(cfg.bind)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.bind))?;
    if cfg.is_loopback_only() {
        tracing::info!(address = %cfg.bind, "listening (localhost only)");
    } else {
        tracing::warn!(
            address = %cfg.bind,
            "listening on a non-loopback address; restrict access (Tailscale, firewall) and see docs/SECURITY.md"
        );
    }

    axum::serve(listener, web::router(app).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    tracing::info!("stopped");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutting down");
}

/// Write a secret to a file readable only by the current user.
fn write_secret_file(path: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).with_context(|| format!("cannot write {}", path.display()))?;
    writeln!(f, "{contents}")?;
    Ok(())
}
