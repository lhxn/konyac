#![cfg(unix)]

use konyac_vocab::client::{ExportFormatArg, VocabdClient};
use konyac_vocabd::{DbPool, router};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use uuid::Uuid;
use vocab_core::model::{
    BilingualExample, CreateEntryRequest, CreateEntrySense, EntryKind, EntryStatus,
    InitialTipPayload, SavedEntryResponse, TipKind, TipSource,
};

struct TestDaemon {
    _dir: TempDir,
    socket_path: PathBuf,
    rt: tokio::runtime::Runtime,
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl TestDaemon {
    fn start() -> Self {
        let dir = tempfile::tempdir_in("/tmp").expect("tempdir");
        let db_path = dir.path().join("vocab.db");
        let socket_path = dir.path().join("vocabd.sock");

        let db = DbPool::open(&db_path).expect("open test db");

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build tokio runtime");

        let listener = {
            let _enter = rt.enter();
            UnixListener::bind(&socket_path).expect("bind tokio unix listener")
        };

        let (stop, rx) = oneshot::channel::<()>();
        let handle = rt.handle().clone();
        let join = thread::spawn(move || {
            handle.block_on(async move {
                let app = router(db);
                axum::serve(listener, app)
                    .with_graceful_shutdown(async move {
                        let _ = rx.await;
                    })
                    .await
                    .expect("serve router");
            });
        });

        Self {
            _dir: dir,
            socket_path,
            rt,
            stop: Some(stop),
            join: Some(join),
        }
    }

    fn seed_entry(&self, lemma: &str) -> SavedEntryResponse {
        let socket_path = self.socket_path.clone();
        let lemma = lemma.to_string();
        self.rt.block_on(async move {
            let client = reqwest::Client::builder()
                .unix_socket(socket_path)
                .no_proxy()
                .http1_only()
                .build()
                .unwrap();
            let req = CreateEntryRequest {
                source_lang: "en".to_string(),
                target_lang: "zh-CN".to_string(),
                lemma: lemma.clone(),
                kind: EntryKind::Word,
                phonetic: Some("/ɪˈfɛm.ər.əl/".to_string()),
                forms: vec![format!("{lemma}ly")],
                status: EntryStatus::Learning,
                extra_senses: vec![],
                attach_to_sense_id: None,
                sense: Some(CreateEntrySense {
                    pos: "adj.".to_string(),
                    gloss: "短暂的".to_string(),
                    definition: "Lasting for a very short time.".to_string(),
                    usage_note: None,
                    collocations: vec!["ephemeral beauty".to_string()],
                    examples: vec![BilingualExample {
                        source: format!("Fame can be {lemma}."),
                        translation: "名声可能是短暂的。".to_string(),
                    }],
                }),
                tips: vec![InitialTipPayload {
                    kind: TipKind::Mnemonic,
                    title: Some("root".to_string()),
                    content: "epi- + hemera (day)".to_string(),
                    source: TipSource::Manual,
                }],
            };
            let resp = client
                .post("http://vocabd.local/v1/entries")
                .header("Idempotency-Key", Uuid::now_v7().to_string())
                .json(&req)
                .send()
                .await
                .unwrap();
            assert!(
                resp.status().is_success(),
                "seed failed: {:?}",
                resp.status()
            );
            resp.json::<SavedEntryResponse>().await.unwrap()
        })
    }

    fn client(&self) -> VocabdClient {
        VocabdClient::new(self.socket_path.clone())
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn vocab_bin() -> &'static str {
    env!("CARGO_BIN_EXE_konyac-vocab")
}

#[test]
fn cli_status_stats_and_export_work_without_tty() {
    let daemon = TestDaemon::start();
    let saved = daemon.seed_entry("ephemeral");

    // 1. status --json (piped stdio, no TTY)
    let out = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "status",
            "--json",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run status");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let health: vocab_core::VocabdHealth =
        serde_json::from_slice(&out.stdout).expect("parse status json");
    assert_eq!(health.total_entries, 1);
    assert_eq!(health.due_count, 1);

    // 2. stats alias via KONYAC_VOCABD_SOCKET env
    let out_stats = Command::new(vocab_bin())
        .arg("stats")
        .env("KONYAC_VOCABD_SOCKET", &daemon.socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run stats");
    assert!(out_stats.status.success());
    let stdout_s = String::from_utf8_lossy(&out_stats.stdout);
    assert!(stdout_s.contains("total_entries: 1"), "{stdout_s}");
    assert!(stdout_s.contains("due_count: 1"), "{stdout_s}");

    // 3. Export both formats to stdout and publish Anki TSV to a private file.
    let export_dir = tempfile::tempdir().unwrap();
    let tsv_path = export_dir.path().join("cards.tsv");
    let out_tsv = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "export",
            "--format",
            "anki_tsv",
            "--output",
            tsv_path.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run tsv export");
    assert!(out_tsv.status.success());
    let mode = tsv_path.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let tsv_content = std::fs::read_to_string(&tsv_path).unwrap();
    assert!(tsv_content.contains(&saved.id), "{tsv_content}");
    assert!(tsv_content.contains("ephemeral"), "{tsv_content}");

    let out_tsv_stdout = Command::new(vocab_bin())
        .args(["export", "--format", "anki_tsv", "--output", "-"])
        .env("KONYAC_VOCABD_SOCKET", &daemon.socket_path)
        .stdin(Stdio::null())
        .output()
        .expect("run tsv export to stdout");
    assert!(out_tsv_stdout.status.success());
    assert_eq!(out_tsv_stdout.stdout, tsv_content.as_bytes());

    let out_json = Command::new(vocab_bin())
        .args(["export", "--format", "json", "--output", "-"])
        .env("KONYAC_VOCABD_SOCKET", &daemon.socket_path)
        .stdin(Stdio::null())
        .output()
        .expect("run json export");
    assert!(out_json.status.success());
    let snap: vocab_core::ExportSnapshot = serde_json::from_slice(&out_json.stdout).unwrap();
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].entry.lemma, "ephemeral");

    // Verify client.export agrees too
    let mut direct_tsv = Vec::new();
    daemon
        .rt
        .block_on(
            daemon
                .client()
                .export(ExportFormatArg::AnkiTsv, &mut direct_tsv),
        )
        .unwrap();
    assert_eq!(direct_tsv, tsv_content.as_bytes());

    // 4. Default no-clobber refuses overwriting existing file unless --force, and always refuses SQLite DB names
    std::fs::write(&tsv_path, "existing content").unwrap();
    let noclobber = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "export",
            "--format",
            "anki_tsv",
            "--output",
            tsv_path.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run no-clobber export");
    assert!(!noclobber.status.success());
    assert_eq!(
        std::fs::read_to_string(&tsv_path).unwrap(),
        "existing content"
    );

    let forced = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "export",
            "--format",
            "anki_tsv",
            "--output",
            tsv_path.to_str().unwrap(),
            "--force",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run forced export");
    assert!(forced.status.success());
    assert_eq!(std::fs::read_to_string(&tsv_path).unwrap(), tsv_content);

    let db_path = export_dir.path().join("vocab.db");
    let db_guard = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "export",
            "--format",
            "anki_tsv",
            "--output",
            db_path.to_str().unwrap(),
            "--force",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run db guard export");
    assert!(!db_guard.status.success());
    assert!(!db_path.exists());

    // Arbitrary non-.db filename containing SQLite magic header is also refused by --force
    let arbitrary_db = export_dir.path().join("vocab.store");
    std::fs::write(&arbitrary_db, b"SQLite format 3\0padding").unwrap();
    let magic_guard = Command::new(vocab_bin())
        .args([
            "--socket",
            daemon.socket_path.to_str().unwrap(),
            "export",
            "--format",
            "anki_tsv",
            "--output",
            arbitrary_db.to_str().unwrap(),
            "--force",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run magic guard export");
    assert!(!magic_guard.status.success());
    assert_eq!(
        std::fs::read(arbitrary_db).unwrap(),
        b"SQLite format 3\0padding"
    );
}

#[test]
fn cli_requires_a_subcommand() {
    let output = Command::new(vocab_bin())
        .env_remove("KONYAC_VOCABD_SOCKET")
        .stdin(Stdio::null())
        .output()
        .expect("run without a subcommand");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Usage:") && stderr.contains("<COMMAND>"),
        "{stderr}"
    );
}
