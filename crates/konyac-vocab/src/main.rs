use clap::{Parser, Subcommand, ValueEnum};
use konyac_vocab::client::{ExportFormatArg, VocabdClient, resolve_socket_path};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(
    name = "konyac-vocab",
    version,
    about = "Offline vocabulary export and status. For the interactive wordbook and review, use konyac-tui --vocab or konyac-tui --review."
)]
struct Cli {
    /// Override konyac-vocabd Unix domain socket path
    #[arg(long, global = true, env = "KONYAC_VOCABD_SOCKET")]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Export the vocabulary database via konyac-vocabd (no direct DB access)
    Export {
        #[arg(long, value_enum, default_value_t = ExportFormatCli::AnkiTsv)]
        format: ExportFormatCli,
        #[arg(long, short)]
        output: PathBuf,
        /// Replace an existing non-symlink non-database regular output file atomically
        #[arg(long)]
        force: bool,
    },
    /// Query konyac-vocabd health and vocabulary counters
    #[command(visible_alias = "stats")]
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ExportFormatCli {
    #[value(name = "anki_tsv", alias = "anki-tsv")]
    AnkiTsv,
    Json,
}

impl From<ExportFormatCli> for ExportFormatArg {
    fn from(value: ExportFormatCli) -> Self {
        match value {
            ExportFormatCli::AnkiTsv => Self::AnkiTsv,
            ExportFormatCli::Json => Self::Json,
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let socket_path = resolve_socket_path(cli.socket.as_deref());

    let client = VocabdClient::new(socket_path);

    let res = match cli.command {
        Commands::Export {
            format,
            output,
            force,
        } => run_export(&client, format.into(), &output, force).await,
        Commands::Status { json } => run_status(&client, json).await,
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run_export(
    client: &VocabdClient,
    format: ExportFormatArg,
    output: &Path,
    force: bool,
) -> Result<(), String> {
    let existed_at_start = if output != Path::new("-") {
        validate_safe_export_target(output, force)?
    } else {
        false
    };

    if output == Path::new("-") {
        let mut stdout = std::io::stdout().lock();
        client
            .export(format, &mut stdout)
            .await
            .map_err(|e| e.to_string())?;
        stdout
            .flush()
            .map_err(|e| format!("Failed writing export to stdout: {e}"))?;
        return Ok(());
    }
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| format!("Failed creating directory {}: {e}", parent.display()))?;
    }

    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp_name = format!(
        ".konyac-export.{}.{}.tmp",
        std::process::id(),
        Uuid::now_v7()
    );
    let tmp_path = parent.join(tmp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp_path)
        .map_err(|e| format!("Failed creating temp export file: {e}"))?;
    let write_res = async {
        let bytes = client
            .export(format, &mut file)
            .await
            .map_err(|e| e.to_string())?;
        file.sync_all()
            .map_err(|e| format!("Failed writing temp export file: {e}"))?;
        drop(file);

        // If target did not exist at preflight (even with --force), publish strictly without overwrite
        // via hard_link so a database initialized during export is never silently replaced.
        if !force || !existed_at_start {
            std::fs::hard_link(&tmp_path, output).map_err(|e| {
                format!(
                    "Refusing to overwrite {} ({e}); target exists or was created concurrently",
                    output.display()
                )
            })?;
            let _ = std::fs::remove_file(&tmp_path);
        } else {
            let existed_now = validate_safe_export_target(output, true)?;
            if !existed_now {
                std::fs::hard_link(&tmp_path, output)
                    .map_err(|e| format!("Failed linking {}: {e}", output.display()))?;
                let _ = std::fs::remove_file(&tmp_path);
            } else {
                std::fs::rename(&tmp_path, output)
                    .map_err(|e| format!("Failed replacing {}: {e}", output.display()))?;
            }
        }
        Ok::<_, String>(bytes)
    }
    .await;

    let bytes = write_res.inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp_path);
    })?;

    println!(
        "Exported {} ({} bytes) -> {}",
        format.as_str(),
        bytes,
        output.display()
    );
    Ok(())
}

fn validate_safe_export_target(output: &Path, force: bool) -> Result<bool, String> {
    let fname = output
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("Invalid export output path: {}", output.display()))?;
    let lower = fname.to_ascii_lowercase();
    if lower.ends_with(".db")
        || lower.ends_with(".sqlite")
        || lower.ends_with(".sqlite3")
        || lower.ends_with("-wal")
        || lower.ends_with("-shm")
        || lower.ends_with(".lock")
    {
        return Err(format!(
            "Refusing to export over SQLite database/sidecar/lock file: {}",
            output.display()
        ));
    }
    match std::fs::symlink_metadata(output) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to write through symbolic link: {}",
                    output.display()
                ));
            }
            if meta.is_dir() {
                return Err(format!(
                    "Export output path is a directory: {}",
                    output.display()
                ));
            }
            if !force {
                return Err(format!(
                    "Refusing to overwrite existing file {} (pass --force to replace)",
                    output.display()
                ));
            }
            if !meta.file_type().is_file() {
                return Err(format!(
                    "Refusing to overwrite non-regular file: {}",
                    output.display()
                ));
            }
            if looks_like_sqlite_or_wal_file(output) || has_sqlite_sidecar_siblings(output) {
                return Err(format!(
                    "Refusing to overwrite active SQLite database or associated file: {}",
                    output.display()
                ));
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if has_sqlite_sidecar_siblings(output) {
                return Err(format!(
                    "Refusing to export alongside SQLite lock/WAL/SHM sidecars: {}",
                    output.display()
                ));
            }
            Ok(false)
        }
        Err(e) => Err(format!(
            "Cannot inspect export path {}: {e}",
            output.display()
        )),
    }
}

fn looks_like_sqlite_or_wal_file(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let Ok(n) = f.read(&mut header) else {
        return false;
    };
    (n == 16 && &header == b"SQLite format 3\0")
        || (n >= 4
            && matches!(
                &header[..4],
                [0x37, 0x7f, 0x06, 0x82] | [0x37, 0x7f, 0x06, 0x83]
            ))
}

fn has_sqlite_sidecar_siblings(path: &Path) -> bool {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Some(name) = path.file_name() else {
        return false;
    };
    for suffix in ["-wal", "-shm", ".lock"] {
        let mut s = name.to_os_string();
        s.push(suffix);
        if parent.join(s).exists() {
            return true;
        }
    }
    false
}

async fn run_status(client: &VocabdClient, json_mode: bool) -> Result<(), String> {
    let health = client.health().await.map_err(|e| e.to_string())?;
    if json_mode {
        let out = serde_json::to_string_pretty(&health)
            .map_err(|e| format!("Failed formatting health JSON: {e}"))?;
        println!("{out}");
    } else {
        println!("konyac-vocabd {}", health.version);
        println!("socket: {}", client.socket_path().display());
        println!("status: {}", health.status);
        println!("total_entries: {}", health.total_entries);
        println!("learning_entries: {}", health.learning_entries);
        println!("mastered_entries: {}", health.mastered_entries);
        println!("suspended_entries: {}", health.suspended_entries);
        println!("due_count: {}", health.due_count);
    }
    Ok(())
}
