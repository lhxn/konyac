use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper_util::rt::TokioIo;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UnixStream;
use vocab_core::VocabdHealth;
use vocab_core::error::ApiErrorBody;
use vocab_core::export::MAX_EXPORT_BYTES;
pub use vocab_core::socket::resolve_socket_path;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct ClientError {
    pub status: Option<u16>,
    pub code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let (Some(status), Some(code)) = (self.status, self.code.as_deref()) {
            write!(f, "HTTP {status} ({code}): {}", self.message)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormatArg {
    AnkiTsv,
    Json,
}

impl ExportFormatArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AnkiTsv => "anki_tsv",
            Self::Json => "json",
        }
    }
}

#[derive(Debug, Clone)]
pub struct VocabdClient {
    socket_path: PathBuf,
    idle: Arc<Mutex<Option<SendRequest<Full<Bytes>>>>>,
}

impl VocabdClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            idle: Arc::default(),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn health(&self) -> Result<VocabdHealth, ClientError> {
        let (status, raw) = self
            .with_response("/health", HEALTH_TIMEOUT, async |status, body| {
                let mut raw = Vec::new();
                stream_body(body, &mut raw).await?;
                Ok((status, raw))
            })
            .await?;
        if !status.is_success() {
            return Err(Self::decode_http_error(status, &raw));
        }
        serde_json::from_slice(&raw)
            .map_err(|e| transport_error(format!("Invalid JSON response from konyac-vocabd: {e}")))
    }

    pub async fn export(
        &self,
        format: ExportFormatArg,
        output: &mut impl Write,
    ) -> Result<usize, ClientError> {
        let target = format!("/v1/export?format={}", format.as_str());
        self.with_response(&target, EXPORT_TIMEOUT, async |status, body| {
            if status.is_success() {
                stream_body(body, output).await.map(Ok)
            } else {
                let mut raw = Vec::new();
                stream_body(body, &mut raw).await?;
                Ok(Err(Self::decode_http_error(status, &raw)))
            }
        })
        .await?
    }

    async fn with_response<T>(
        &self,
        target: &str,
        timeout: Duration,
        consume: impl AsyncFnOnce(StatusCode, Incoming) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        let request = Request::builder()
            .method(Method::GET)
            .uri(target)
            .header(header::HOST, "vocabd.local")
            .body(Full::new(Bytes::new()))
            .map_err(|e| transport_error(format!("Failed building HTTP request: {e}")))?;

        let idle = self
            .idle
            .lock()
            .unwrap()
            .take()
            .filter(|sender| !sender.is_closed());
        let reused = idle.is_some();
        let mut sender = match idle {
            Some(sender) => sender,
            None => self.connect().await?,
        };
        tokio::time::timeout(timeout, async {
            let response = match send(&mut sender, request.clone()).await {
                Err(err) if reused && connection_lost(&err) => {
                    sender = self.connect().await?;
                    send(&mut sender, request).await
                }
                result => result,
            }
            .map_err(|e| transport_error(format!("konyac-vocabd request failed: {e}")))?;
            let result = consume(response.status(), response.into_body()).await;
            if result.is_ok() && !sender.is_closed() {
                self.idle.lock().unwrap().replace(sender);
            }
            result
        })
        .await
        .map_err(|_| {
            transport_error(format!(
                "Timed out waiting for konyac-vocabd at {}",
                self.socket_path.display()
            ))
        })?
    }

    // Authenticate the peer on the exact stream handed to Hyper.
    async fn connect(&self) -> Result<SendRequest<Full<Bytes>>, ClientError> {
        let meta = std::fs::symlink_metadata(&self.socket_path).map_err(|e| ClientError {
            status: None,
            code: None,
            message: format!(
                "Cannot connect to konyac-vocabd at {} ({e}). Start daemon with `konyac-vocabd` or `systemctl --user start konyac-vocabd`.",
                self.socket_path.display()
            ),
        })?;
        if meta.file_type().is_symlink() {
            return Err(ClientError {
                status: None,
                code: None,
                message: format!(
                    "Refusing symlink konyac-vocabd socket: {}",
                    self.socket_path.display()
                ),
            });
        }

        let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&self.socket_path))
            .await
            .map_err(|_| ClientError {
                status: None,
                code: None,
                message: format!("Timed out connecting to {}", self.socket_path.display()),
            })?
            .map_err(|e| ClientError {
                status: None,
                code: None,
                message: format!(
                    "Cannot connect to konyac-vocabd at {} ({e}). Start daemon with `konyac-vocabd` or `systemctl --user start konyac-vocabd`.",
                    self.socket_path.display()
                ),
            })?;

        let cred = stream.peer_cred().map_err(|e| ClientError {
            status: None,
            code: None,
            message: format!("Failed inspecting UDS peer credentials: {e}"),
        })?;
        let expected_uid = unsafe { libc::geteuid() };
        if cred.uid() != expected_uid {
            return Err(ClientError {
                status: None,
                code: None,
                message: format!(
                    "Refusing konyac-vocabd socket served by unexpected UID {} (expected {expected_uid})",
                    cred.uid()
                ),
            });
        }

        handshake(stream).await
    }

    fn decode_http_error(status: StatusCode, raw: &[u8]) -> ClientError {
        let text = String::from_utf8_lossy(raw).into_owned();
        if let Ok(body) = serde_json::from_slice::<ApiErrorBody>(raw) {
            ClientError {
                status: Some(status.as_u16()),
                code: Some(body.code),
                message: body.error,
            }
        } else {
            ClientError {
                status: Some(status.as_u16()),
                code: None,
                message: if text.trim().is_empty() {
                    format!("konyac-vocabd returned {status}")
                } else {
                    text
                },
            }
        }
    }
}

async fn handshake(stream: UnixStream) -> Result<SendRequest<Full<Bytes>>, ClientError> {
    let (sender, conn) = http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| transport_error(format!("HTTP handshake over UDS failed: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(sender)
}

fn connection_lost(error: &hyper::Error) -> bool {
    use std::error::Error;
    use std::io::{Error as IoError, ErrorKind};
    error.is_closed()
        || error.is_canceled()
        || error.is_incomplete_message()
        || error.is_shutdown()
        || error
            .source()
            .and_then(|source| source.downcast_ref::<IoError>())
            .is_some_and(|io| {
                matches!(
                    io.kind(),
                    ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::BrokenPipe
                        | ErrorKind::UnexpectedEof
                )
            })
}

async fn send(
    sender: &mut SendRequest<Full<Bytes>>,
    request: Request<Full<Bytes>>,
) -> Result<http::Response<Incoming>, hyper::Error> {
    sender.ready().await?;
    sender.send_request(request).await
}

async fn stream_body(mut body: Incoming, output: &mut impl Write) -> Result<usize, ClientError> {
    let mut received = 0;
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|e| transport_error(format!("Failed reading response body: {e}")))?;
        if let Ok(data) = frame.into_data() {
            if data.len() > MAX_EXPORT_BYTES - received {
                return Err(transport_error(format!(
                    "Response exceeded {MAX_EXPORT_BYTES} byte limit"
                )));
            }
            output
                .write_all(&data)
                .map_err(|e| transport_error(format!("Failed writing response body: {e}")))?;
            received += data.len();
        }
    }
    Ok(received)
}

fn transport_error(message: String) -> ClientError {
    ClientError {
        status: None,
        code: None,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream as StdUnixStream;

    async fn connected_client() -> (VocabdClient, StdUnixStream) {
        let (client_stream, daemon_stream) = StdUnixStream::pair().unwrap();
        client_stream.set_nonblocking(true).unwrap();
        let sender = handshake(UnixStream::from_std(client_stream).unwrap())
            .await
            .unwrap();
        let client = VocabdClient::new(PathBuf::new());
        client.idle.lock().unwrap().replace(sender);
        (client, daemon_stream)
    }

    fn read_request(socket: &mut impl BufRead) -> String {
        let mut request = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(socket.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                return request;
            }
            request.push_str(&line);
        }
    }

    #[tokio::test]
    async fn health_requests_reuse_the_same_socket() {
        let (client, socket) = connected_client().await;
        let daemon = std::thread::spawn(move || {
            let mut socket = BufReader::new(socket);
            let body = r#"{"status":"ok","version":"0.1.0","api_version":1,"schema_manifest_etag":"test","due_count":0}"#;
            for _ in 0..3 {
                let request = read_request(&mut socket);
                assert!(request.starts_with("GET /health HTTP/1.1"));
                assert!(!request.contains("connection: close"));
                write!(
                    socket.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });

        assert_eq!(client.health().await.unwrap().status, "ok");
        assert_eq!(client.clone().health().await.unwrap().status, "ok");
        assert_eq!(client.health().await.unwrap().status, "ok");
        daemon.join().unwrap();
    }

    #[tokio::test]
    async fn streaming_export_enforces_the_shared_cap_on_chunked_frames() {
        struct Counter(usize);

        impl Write for Counter {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                assert!(data.len() < MAX_EXPORT_BYTES);
                self.0 += data.len();
                Ok(data.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let (client, socket) = connected_client().await;
        let daemon = std::thread::spawn(move || {
            let mut socket = BufReader::new(socket);
            let chunk = vec![b'x'; 64 * 1024];
            for end in [b"0\r\n\r\n".as_slice(), b"1\r\nx\r\n0\r\n\r\n"] {
                assert!(read_request(&mut socket).starts_with("GET /v1/export?format=json "));
                let writer = socket.get_mut();
                writer
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .unwrap();
                for _ in 0..MAX_EXPORT_BYTES / chunk.len() {
                    writer.write_all(b"10000\r\n").unwrap();
                    writer.write_all(&chunk).unwrap();
                    writer.write_all(b"\r\n").unwrap();
                }
                writer.write_all(end).unwrap();
            }
        });

        let mut output = Counter(0);
        assert_eq!(
            client
                .export(ExportFormatArg::Json, &mut output)
                .await
                .unwrap(),
            MAX_EXPORT_BYTES
        );
        assert_eq!(output.0, MAX_EXPORT_BYTES);
        let mut output = Counter(0);
        let err = client
            .export(ExportFormatArg::Json, &mut output)
            .await
            .unwrap_err();
        assert!(err.message.contains(&MAX_EXPORT_BYTES.to_string()));
        assert_eq!(output.0, MAX_EXPORT_BYTES);
        daemon.join().unwrap();
    }
}
