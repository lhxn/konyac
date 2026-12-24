//! Opt-in, same-user IPC. One length-delimited selection per connection;
//! the reply acknowledges admission by the UI, not completion of translation.
use konyac_tui::cli::MAX_STDIN_BYTES;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);
const MAX_CONTEXT: usize = 4096;
pub struct Selection {
    pub text: String,
    pub context: Option<String>,
    pub admitted: oneshot::Sender<bool>,
}
fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn check_path(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|_| path.is_absolute() && path.file_name().is_some())
        .ok_or_else(|| io::Error::other("expected an absolute socket path"))?;
    let meta = parent.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "socket directory must be private (0700) and owned by you",
        ));
    }
    if path.as_os_str().as_encoded_bytes().len() >= 104 {
        return Err(io::Error::other("socket path exceeds 103 bytes"));
    }
    Ok(())
}
fn check_peer(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid() != uid() {
        return Err(io::Error::other("popup peer belongs to another user"));
    }
    Ok(())
}
fn validate(text: &str, context: &str) -> io::Result<()> {
    if text.trim().is_empty() || text.len() > MAX_STDIN_BYTES || context.len() > MAX_CONTEXT {
        return Err(io::Error::other(
            "empty selection or selection/context too large",
        ));
    }
    Ok(())
}
pub async fn send(path: &Path, text: &str, context: &str) -> io::Result<()> {
    validate(text, context)?;
    check_path(path)?;
    timeout(LIMIT, async {
        let mut stream = UnixStream::connect(path).await?;
        check_peer(&stream)?;
        stream.write_all(b"KYS1").await?;
        stream.write_u32(text.len() as u32).await?;
        stream.write_u32(context.len() as u32).await?;
        stream.write_all(text.as_bytes()).await?;
        stream.write_all(context.as_bytes()).await?;
        match stream.read_u8().await? {
            1 => Ok(()),
            0 => Err(io::Error::other(
                "popup full; close a session with q and retry",
            )),
            _ => Err(io::Error::other("invalid popup response")),
        }
    })
    .await?
}

async fn receive(mut stream: UnixStream, tx: &mpsc::Sender<Selection>) -> io::Result<()> {
    check_peer(&stream)?;
    let mut header = [0; 4];
    stream.read_exact(&mut header).await?;
    if &header != b"KYS1" {
        return Err(io::Error::other("invalid popup message"));
    }
    let n = stream.read_u32().await? as usize;
    let m = stream.read_u32().await? as usize;
    if n == 0 || n > MAX_STDIN_BYTES || m > MAX_CONTEXT {
        return Err(io::Error::other("invalid selection length"));
    }
    let mut payload = vec![0; n + m];
    stream.read_exact(&mut payload).await?;
    let decode = |v| String::from_utf8(v).map_err(|_| io::Error::other("invalid UTF-8"));
    let context = decode(payload.split_off(n))?;
    let text = decode(payload)?;
    validate(&text, &context)?;
    let (admitted, ack) = oneshot::channel();
    tx.send(Selection {
        text,
        context: (!context.is_empty()).then_some(context),
        admitted,
    })
    .await
    .map_err(|_| io::Error::other("popup shutting down"))?;
    let accepted = ack
        .await
        .map_err(|_| io::Error::other("popup shutting down"))?;
    stream.write_u8(u8::from(accepted)).await
}

struct Socket {
    path: PathBuf,
    meta: Metadata,
    _lock: File,
}
fn same_file(path: &Path, meta: &Metadata) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.dev() == meta.dev() && m.ino() == meta.ino())
}
impl Drop for Socket {
    fn drop(&mut self) {
        if same_file(&self.path, &self.meta) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub async fn listen(
    path: &Path,
    tx: mpsc::Sender<Selection>,
) -> io::Result<tokio::task::JoinHandle<()>> {
    check_path(path)?;
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(lock_name)?;
    if !lock.metadata()?.is_file() || lock.metadata()?.uid() != uid() {
        return Err(io::Error::other("unsafe popup lock"));
    }
    lock.try_lock().map_err(io::Error::from)?;
    match path.symlink_metadata() {
        Ok(meta) => {
            if !meta.file_type().is_socket()
                || meta.uid() != uid()
                || !matches!(timeout(LIMIT,UnixStream::connect(path)).await,Ok(Err(e)) if e.kind()==ErrorKind::ConnectionRefused)
                || !same_file(path, &meta)
            {
                return Err(io::Error::other("popup path in use"));
            }
            fs::remove_file(path)?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    let guard = Socket {
        path: path.into(),
        meta: path.symlink_metadata()?,
        _lock: lock,
    };
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(tokio::spawn(async move {
        let _guard = guard;
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                result=listener.accept()=>match result {
                    Ok((stream,_))=> {let _=timeout(LIMIT,receive(stream,&tx)).await;}
                    Err(_)=>tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn directory() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    #[tokio::test]
    async fn ipc_preserves_utf8_and_reports_admission_without_a_tty() {
        let dir = directory();
        let path = dir.path().join("popup.sock");
        let (tx, mut rx) = mpsc::channel(1);
        let listener = listen(&path, tx.clone()).await.unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(listen(&path, tx).await.is_err());
        assert!(send(&path, " \t\n", "").await.is_err());
        let mut bad = UnixStream::connect(&path).await.unwrap();
        bad.write_all(b"KYS1\xff\xff\xff\xff\0\0\0\0")
            .await
            .unwrap();
        drop(bad);
        for accept in [true, false] {
            let text = "测试 \n --popup\n又一行🦀  ";
            let context = "Browser: page";
            let (result, ()) = tokio::join!(send(&path, text, context), async {
                let req = timeout(LIMIT, rx.recv()).await.unwrap().unwrap();
                assert_eq!(req.text, text);
                assert_eq!(req.context.as_deref(), Some(context));
                req.admitted.send(accept).unwrap();
            });
            assert_eq!(result.is_ok(), accept);
        }
        drop(rx);
        listener.await.unwrap();
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn private_socket_refuses_foreign_paths_and_recovers_stale_socket() {
        let dir = directory();
        let file = dir.path().join("keep");
        fs::write(&file, b"unchanged").unwrap();
        let sock = dir.path().join("socket");
        let (tx, _rx) = mpsc::channel(1);
        assert!(listen(&file, tx.clone()).await.is_err());
        symlink(&file, &sock).unwrap();
        assert!(listen(&sock, tx.clone()).await.is_err());
        assert_eq!(fs::read(&file).unwrap(), b"unchanged");
        fs::remove_file(&sock).unwrap();
        drop(UnixListener::bind(&sock).unwrap());
        let handle = listen(&sock, tx).await.unwrap();
        fs::remove_file(&sock).unwrap();
        fs::write(&sock, b"replacement").unwrap();
        handle.abort();
        let _ = handle.await;
        assert_eq!(fs::read(&sock).unwrap(), b"replacement");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(check_path(&sock).is_err());
    }
}
