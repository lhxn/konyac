use clap::Parser;
use konyac_vocabd::{
    DataDirLock, DbPool, SocketGuard, default_db_path, default_socket_path, router,
    validate_persistent_db_path,
};
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Debug, Parser)]
#[command(
    name = "konyac-vocabd",
    version,
    about = "Pure-local offline vocabulary storage and FSRS-5 scheduling daemon (HTTP-over-UDS)"
)]
struct Cli {
    /// Unix domain socket path to listen on (overrides KONYAC_VOCABD_SOCKET)
    #[arg(long)]
    socket: Option<PathBuf>,

    /// SQLite database file path (defaults to $XDG_DATA_HOME/konyac-vocab/vocab.db)
    #[arg(long)]
    db: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(err) = run().await {
        eprintln!("konyac-vocabd error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let db_path = match cli.db {
        Some(p) => {
            validate_persistent_db_path(&p)?;
            p
        }
        None => {
            let p = default_db_path()?;
            validate_persistent_db_path(&p)?;
            p
        }
    };
    let sock_path = cli.socket.unwrap_or_else(default_socket_path);

    let data_lock = DataDirLock::acquire_and_prepare(&db_path)
        .map_err(|e| format!("Failed preparing database lock/permissions: {e}"))?;
    let db = DbPool::open(&data_lock.db_path)?;
    let (listener, sock_guard) = SocketGuard::bind(&sock_path)
        .await
        .map_err(|e| format!("Failed binding UDS '{}': {e}", sock_path.display()))?;

    eprintln!(
        "konyac-vocabd listening on {} (db: {})",
        sock_guard.path().display(),
        data_lock.db_path.display()
    );

    let app = router(db.clone());
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("Server error: {e}"))?;

    db.shutdown_drain();
    drop(sock_guard);
    drop(data_lock);
    Ok(())
}

async fn shutdown_signal() {
    let mut sigint = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    let mut sigterm = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    tokio::select! {
        _ = sigint.recv() => {}
        _ = sigterm.recv() => {}
    }
}
