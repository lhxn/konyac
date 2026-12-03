pub mod migrations;
pub mod repo;

use crate::db::migrations::{configure_connection, run_migrations};
use rusqlite::{Connection, InterruptHandle};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use vocab_core::{ApiErrorBody, ApiErrorCode};

const WRITER_QUEUE_CAP: usize = 64;
const READER_POOL_SIZE: usize = 4;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub code: ApiErrorCode,
    pub message: String,
}

impl ApiError {
    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::InvalidRequest,
            message: msg.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::NotFound,
            message: msg.into(),
        }
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::Conflict,
            message: msg.into(),
        }
    }

    pub fn unprocessable(msg: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::UnprocessableEntity,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            code: ApiErrorCode::InternalError,
            message: msg.into(),
        }
    }

    pub fn into_body(self) -> ApiErrorBody {
        ApiErrorBody::new(self.code, self.message)
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

type WriteTask = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteLifecycle {
    Queued,
    Started,
    Expired,
}

struct WriteEnvelope {
    op_id: u64,
    lifecycle: Arc<Mutex<WriteLifecycle>>,
    task: WriteTask,
}

struct ReaderSlotGuard {
    idx: usize,
    free_readers: Arc<Mutex<Vec<usize>>>,
    // Fields drop after the slot is returned by Drop.
    _permit: OwnedSemaphorePermit,
}

impl Drop for ReaderSlotGuard {
    fn drop(&mut self) {
        self.free_readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.idx);
    }
}

#[derive(Clone)]
pub struct DbPool {
    writer_tx: mpsc::SyncSender<WriteEnvelope>,
    writer_interrupt: Arc<InterruptHandle>,
    active_write_op: Arc<Mutex<Option<u64>>>,
    next_write_op: Arc<AtomicU64>,
    readers: Arc<Vec<Arc<Mutex<Connection>>>>,
    reader_interrupts: Arc<Vec<Arc<InterruptHandle>>>,
    free_readers: Arc<Mutex<Vec<usize>>>,
    read_sem: Arc<Semaphore>,
    writer_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl DbPool {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        let mut writer_conn = Connection::open(db_path)
            .map_err(|e| format!("Failed opening SQLite DB '{}': {e}", db_path.display()))?;
        configure_connection(&writer_conn, false)?;
        run_migrations(&writer_conn, now_ms())?;
        let writer_interrupt = Arc::new(writer_conn.get_interrupt_handle());

        let mut readers = Vec::with_capacity(READER_POOL_SIZE);
        let mut reader_interrupts = Vec::with_capacity(READER_POOL_SIZE);
        let mut free_indices = Vec::with_capacity(READER_POOL_SIZE);
        for idx in 0..READER_POOL_SIZE {
            let rconn = Connection::open(db_path)
                .map_err(|e| format!("Failed opening SQLite reader connection: {e}"))?;
            configure_connection(&rconn, true)?;
            reader_interrupts.push(Arc::new(rconn.get_interrupt_handle()));
            readers.push(Arc::new(Mutex::new(rconn)));
            free_indices.push(idx);
        }

        let active_write_op = Arc::new(Mutex::new(None));
        let active_write_op_bg = Arc::clone(&active_write_op);
        let (writer_tx, writer_rx) = mpsc::sync_channel::<WriteEnvelope>(WRITER_QUEUE_CAP);
        let handle = std::thread::Builder::new()
            .name("vocabd-sqlite-writer".into())
            .spawn(move || {
                while let Ok(env) = writer_rx.recv() {
                    let should_run = {
                        let mut state = env.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                        if *state == WriteLifecycle::Queued {
                            *state = WriteLifecycle::Started;
                            true
                        } else {
                            false
                        }
                    };
                    if !should_run {
                        continue;
                    }
                    {
                        let mut guard =
                            active_write_op_bg.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = Some(env.op_id);
                    }
                    (env.task)(&mut writer_conn);
                    {
                        let mut guard =
                            active_write_op_bg.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = None;
                    }
                }
                let _ = writer_conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            })
            .map_err(|e| format!("Failed spawning SQLite writer thread: {e}"))?;

        Ok(Self {
            writer_tx,
            writer_interrupt,
            active_write_op,
            next_write_op: Arc::new(AtomicU64::new(1)),
            readers: Arc::new(readers),
            reader_interrupts: Arc::new(reader_interrupts),
            free_readers: Arc::new(Mutex::new(free_indices)),
            read_sem: Arc::new(Semaphore::new(READER_POOL_SIZE)),
            writer_handle: Arc::new(Mutex::new(Some(handle))),
        })
    }

    pub async fn read<F, T>(&self, timeout: Duration, f: F) -> Result<T, ApiError>
    where
        F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
        T: Send + 'static,
    {
        let deadline = Instant::now() + timeout;
        let permit =
            match tokio::time::timeout(timeout, self.read_sem.clone().acquire_owned()).await {
                Ok(Ok(p)) => p,
                Ok(Err(_)) => return Err(ApiError::internal("Read pool closed")),
                Err(_) => return Err(ApiError::internal("Database read queue timed out")),
            };

        let chosen_idx = self
            .free_readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .ok_or_else(|| ApiError::internal("No free reader connection available"))?;

        // Keep the slot reserved through worker completion and the timeout decision, even if
        // the request is dropped while its blocking worker is running.
        let slot = Arc::new(ReaderSlotGuard {
            idx: chosen_idx,
            free_readers: Arc::clone(&self.free_readers),
            _permit: permit,
        });
        let reader_conn = Arc::clone(&self.readers[chosen_idx]);
        let reader_interrupt = Arc::clone(&self.reader_interrupts[chosen_idx]);

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ApiError::internal("Database read deadline expired"));
        }

        let worker_slot = Arc::clone(&slot);
        let mut handle = tokio::task::spawn_blocking(move || {
            let _slot = worker_slot;
            let mut guard = reader_conn.lock().unwrap_or_else(|e| e.into_inner());
            if Instant::now() > deadline {
                return Err(ApiError::internal("Database read deadline expired"));
            }
            f(&mut guard)
        });

        tokio::select! {
            res = &mut handle => {
                res.map_err(|e| ApiError::internal(format!("Database read task panicked: {e}")))?
            }
            () = tokio::time::sleep(remaining) => {
                reader_interrupt.interrupt();
                let _ = handle.await;
                Err(ApiError::internal("Database read execution timed out"))
            }
        }
    }

    pub async fn write<F, T>(&self, timeout: Duration, f: F) -> Result<T, ApiError>
    where
        F: FnOnce(&mut Connection) -> Result<T, ApiError> + Send + 'static,
        T: Send + 'static,
    {
        let (tx, mut rx) = oneshot::channel::<Result<T, ApiError>>();
        let lifecycle = Arc::new(Mutex::new(WriteLifecycle::Queued));
        let op_id = self.next_write_op.fetch_add(1, Ordering::Relaxed).max(1);
        let deadline = Instant::now() + timeout;

        let env = WriteEnvelope {
            op_id,
            lifecycle: Arc::clone(&lifecycle),
            task: Box::new(move |conn| {
                let res = f(conn);
                let _ = tx.send(res);
            }),
        };

        match self.writer_tx.try_send(env) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                return Err(ApiError::internal("Database write queue is full"));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(ApiError::internal("Database writer thread exited"));
            }
        }

        tokio::select! {
            res = &mut rx => {
                res.unwrap_or_else(|_| Err(ApiError::internal("Database write channel dropped")))
            }
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                let started = {
                    let mut state = lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                    match *state {
                        WriteLifecycle::Queued => {
                            *state = WriteLifecycle::Expired;
                            false
                        }
                        WriteLifecycle::Started => true,
                        WriteLifecycle::Expired => false,
                    }
                };
                if !started {
                    return Err(ApiError::internal(
                        "Database write deadline expired before execution",
                    ));
                }
                {
                    let guard = self.active_write_op.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard == Some(op_id) {
                        self.writer_interrupt.interrupt();
                    }
                }
                rx.await
                    .unwrap_or_else(|_| Err(ApiError::internal("Database write channel dropped")))
            }
        }
    }

    pub fn shutdown_drain(self) {
        drop(self.writer_tx);
        if let Ok(mut guard) = self.writer_handle.lock()
            && let Some(h) = guard.take()
        {
            let _ = h.join();
        }
    }
}
