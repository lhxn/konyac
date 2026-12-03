use rustix::fs::OFlags;
use rustix::io::FdFlags;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};

pub use vocab_core::socket::default_socket_path;

pub fn default_db_path() -> Result<PathBuf, String> {
    let base = if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(dir)
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home).join(".local/share")
    } else {
        return Err("Cannot determine database path ($XDG_DATA_HOME or $HOME not set)".to_string());
    };
    Ok(base.join("konyac-vocab").join("vocab.db"))
}

/// Validates that a persistent default database path never points under ephemeral runtime/temp directories
/// (normalizing relative paths against `$PWD`/current_dir and walking canonicalized ancestors for symlinks).
pub fn validate_persistent_db_path(path: &Path) -> Result<(), String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("Failed resolving current directory for DB path: {e}"))?;
        cwd.join(path)
    };
    check_ephemeral_prefix(&abs, path)?;

    // Resolve the deepest existing ancestor to catch symlinked parent directories pointing into /tmp or /dev/shm.
    let mut probe = Some(abs.as_path());
    while let Some(cur) = probe {
        if cur.exists() {
            if let Ok(canon) = cur.canonicalize() {
                check_ephemeral_prefix(&canon, path)?;
            }
            break;
        }
        probe = cur.parent().filter(|p| !p.as_os_str().is_empty());
    }
    Ok(())
}

fn check_ephemeral_prefix(candidate: &Path, original: &Path) -> Result<(), String> {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let rt = Path::new(&runtime_dir);
        let rt_canon = rt.canonicalize().unwrap_or_else(|_| rt.to_path_buf());
        if candidate.starts_with(rt) || candidate.starts_with(&rt_canon) {
            return Err(format!(
                "Refusing to place persistent vocabulary database inside XDG_RUNTIME_DIR: {}",
                original.display()
            ));
        }
    }
    if candidate.starts_with("/tmp")
        || candidate.starts_with("/dev/shm")
        || candidate.starts_with("/private/tmp")
    {
        return Err(format!(
            "Refusing to place persistent vocabulary database inside temporary directory: {}",
            original.display()
        ));
    }
    Ok(())
}

/// Validates or privately creates a strict `0700` leaf directory owned by the current UID.
pub fn ensure_private_dir(dir: &Path) -> io::Result<PathBuf> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let uid = rustix::process::geteuid().as_raw();
    let meta = dir.symlink_metadata()?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("Refusing symlink directory: {}", dir.display()),
        ));
    }
    let canonical = dir.canonicalize()?;
    let cmeta = canonical.symlink_metadata()?;
    if !cmeta.is_dir() || cmeta.uid() != uid {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("Unsafe directory ownership: {}", canonical.display()),
        ));
    }
    let mode = cmeta.mode() & 0o777;
    if mode & 0o077 != 0 {
        fs::set_permissions(&canonical, fs::Permissions::from_mode(0o700))?;
    }
    Ok(canonical)
}

/// Single-writer lock + strict `0700` dir / `0600` file preparation inside the data directory,
/// ensuring two `konyac-vocabd` instances with different `--socket` flags cannot open the same DB.
pub struct DataDirLock {
    pub db_path: PathBuf,
    _lock: File,
}

impl DataDirLock {
    pub fn acquire_and_prepare(raw_db_path: &Path) -> io::Result<Self> {
        let file_name = raw_db_path
            .file_name()
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Missing database file name"))?;
        let parent = raw_db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = ensure_private_dir(parent)?;
        let db_path = canonical_parent.join(file_name);
        let uid = rustix::process::geteuid().as_raw();

        let mut lock_name = file_name.to_os_string();
        lock_name.push(".lock");
        let lock_path = canonical_parent.join(lock_name);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(&lock_path)?;
        let lock_meta = lock.metadata()?;
        if !lock_meta.is_file() || lock_meta.uid() != uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "Unsafe database lock file",
            ));
        }
        if lock_meta.mode() & 0o077 != 0 {
            fs::set_permissions(&lock_path, fs::Permissions::from_mode(0o600))?;
        }
        lock.try_lock().map_err(|e| {
            io::Error::new(
                io::Error::from(e).kind(),
                format!(
                    "Database '{}' is already locked by another konyac-vocabd instance",
                    db_path.display()
                ),
            )
        })?;

        // Create/verify the DB file itself privately with mode 0600 before SQLite opens it.
        let db_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&db_path)?;
        let db_meta = db_file.metadata()?;
        if !db_meta.is_file() || db_meta.uid() != uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "Unsafe database file ownership or type",
            ));
        }
        if db_meta.nlink() > 1 {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "Refusing hard-linked SQLite database file (nlink={}): {}",
                    db_meta.nlink(),
                    db_path.display()
                ),
            ));
        }
        if db_meta.mode() & 0o077 != 0 {
            fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600))?;
        }
        drop(db_file);

        // If WAL/SHM sidecars already exist, ensure they are private non-symlink files owned by us.
        for suffix in ["-wal", "-shm"] {
            let mut side_name = file_name.to_os_string();
            side_name.push(suffix);
            let side_path = canonical_parent.join(side_name);
            match side_path.symlink_metadata() {
                Ok(m) => {
                    if !m.is_file() || m.uid() != uid {
                        return Err(io::Error::new(
                            ErrorKind::PermissionDenied,
                            format!("Unsafe SQLite sidecar file: {}", side_path.display()),
                        ));
                    }
                    if m.mode() & 0o077 != 0 {
                        fs::set_permissions(&side_path, fs::Permissions::from_mode(0o600))?;
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }

        Ok(Self {
            db_path,
            _lock: lock,
        })
    }
}

pub struct SocketGuard {
    path: PathBuf,
    metadata: Metadata,
    _lock: File,
}

impl SocketGuard {
    pub async fn bind(raw_path: &Path) -> io::Result<(UnixListener, Self)> {
        let name = raw_path
            .file_name()
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Missing socket file name"))?;
        let parent = raw_path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = ensure_private_dir(parent)?;
        let uid = rustix::process::geteuid().as_raw();
        let path = canonical_parent.join(name);

        if path.as_os_str().as_encoded_bytes().len() >= 104 {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "Unix socket path is too long (max 103 bytes): {}",
                    path.display()
                ),
            ));
        }

        let mut lock_name = name.to_os_string();
        lock_name.push(".lock");
        let lock_path = canonical_parent.join(lock_name);
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
            .open(&lock_path)?;
        let lock_metadata = lock.metadata()?;
        if !lock_metadata.is_file() || lock_metadata.uid() != uid {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "Unsafe Unix socket lock file",
            ));
        }
        lock.try_lock().map_err(|e| {
            io::Error::new(
                io::Error::from(e).kind(),
                format!("Cannot lock Unix socket path {}", path.display()),
            )
        })?;

        match path.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_socket() && metadata.uid() == uid => {
                match tokio::time::timeout(Duration::from_secs(1), UnixStream::connect(&path)).await
                {
                    Ok(Err(e)) if e.kind() == ErrorKind::ConnectionRefused => {
                        if !same_socket(&path, &metadata) {
                            return Err(io::Error::new(
                                ErrorKind::AddrInUse,
                                "Unix socket changed during startup",
                            ));
                        }
                        fs::remove_file(&path)?;
                    }
                    Ok(Err(e)) => return Err(e),
                    _ => {
                        return Err(io::Error::new(
                            ErrorKind::AddrInUse,
                            format!("Unix socket is in use: {}", path.display()),
                        ));
                    }
                }
            }
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!("Refusing to replace existing path: {}", path.display()),
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        // Bind -> chmod(0600) -> listen closes the connect-before-chmod window.
        let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
            .map_err(io::Error::from)?;
        rustix::io::fcntl_setfd(&fd, FdFlags::CLOEXEC).map_err(io::Error::from)?;
        let sock_addr = SocketAddrUnix::new(&path).map_err(io::Error::from)?;
        rustix::net::bind(&fd, &sock_addr).map_err(io::Error::from)?;

        if let Err(err) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&path);
            return Err(err);
        }
        if let Err(err) = rustix::net::listen(&fd, 128) {
            let _ = fs::remove_file(&path);
            return Err(io::Error::from(err));
        }

        let std_listener = std::os::unix::net::UnixListener::from(fd);
        std_listener.set_nonblocking(true)?;
        let listener = UnixListener::from_std(std_listener)?;
        let guard = Self {
            metadata: path.symlink_metadata()?,
            path,
            _lock: lock,
        };
        Ok((listener, guard))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn same_socket(path: &Path, expected: &Metadata) -> bool {
    path.symlink_metadata().is_ok_and(|actual| {
        actual.file_type().is_socket()
            && actual.dev() == expected.dev()
            && actual.ino() == expected.ino()
    })
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if same_socket(&self.path, &self.metadata) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn socket_and_data_dir_enforce_private_permissions_and_locks() {
        let dir = tempfile::TempDir::new().unwrap();
        let priv_dir = dir.path().join("priv");
        let db_path = priv_dir.join("vocab.db");
        let sock_path = priv_dir.join("vocabd.sock");

        let db_lock = DataDirLock::acquire_and_prepare(&db_path).unwrap();
        assert_eq!(priv_dir.symlink_metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!(db_path.symlink_metadata().unwrap().mode() & 0o777, 0o600);
        // Second lock on the same DB MUST fail even if another socket is requested
        assert!(DataDirLock::acquire_and_prepare(&db_path).is_err());

        let (listener, sock_guard) = SocketGuard::bind(&sock_path).await.unwrap();
        assert_eq!(sock_path.symlink_metadata().unwrap().mode() & 0o777, 0o600);
        assert!(SocketGuard::bind(&sock_path).await.is_err());
        assert!(UnixStream::connect(&sock_path).await.is_ok());

        drop((listener, sock_guard, db_lock));
        assert!(!sock_path.exists());
    }

    #[test]
    fn refuses_ephemeral_default_db_paths() {
        assert!(validate_persistent_db_path(Path::new("/tmp/vocab.db")).is_err());
        assert!(
            validate_persistent_db_path(Path::new("/home/u/.local/share/konyac-vocab/vocab.db"))
                .is_ok()
        );
    }
}
