mod popup;
mod sessions;
use crossterm::event::Event;
use futures_util::{StreamExt, stream};
use konyac_tui::app::{
    Action, App, AppEvent, CardPreviewResult, StructuredTarget, TipAttachTarget, ToastKind,
    WorkbenchMatchResult, add_workbench_card_context, build_card_preview_request,
    build_distill_tip_request, finish_distill_tip, normalize_lemma,
};
use konyac_tui::cli::{Cli, capture_initial_input};
use konyac_tui::client::konyac::{KonyacClient, SseDelta};
use konyac_tui::client::vocabd::{EntryDetail, MatchHit, VocabdClient};
use konyac_tui::clipboard;
use konyac_tui::config::{TuiConfig, default_history_path};
use konyac_tui::history::{
    HistoryMutation, apply_history_mutations, clear_history_on_disk, load_history_result,
};
use konyac_tui::schemas::{
    EntryKind, ParsedCardResult, build_detect_source_lang_request, build_new_lemma_card_request,
    build_workbench_index_request, core_glosses_overlap, infer_unambiguous_source_lang,
    parse_card_result, parse_detect_source_lang_response, parse_new_lemma_card_response,
    parse_workbench_index_response, target_workbench_page_size,
};
use konyac_tui::tty_handoff::{
    TtyEventReader, TtyInputItem, enter_tui_terminal, install_panic_hook,
};
use konyac_tui::ui;
use konyac_tui::ui::state::{HitMap, UiState};
use ratatui::backend::Backend;
use sessions::{Session, Sessions};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::AbortHandle;
use tokio::time::Instant;

type CardSemaphore = Arc<Semaphore>;

#[derive(Default)]
struct ActiveJobs(HashMap<u64, AbortHandle>);

impl ActiveJobs {
    fn remove(&mut self, job_id: &u64) -> Option<AbortHandle> {
        self.0.remove(job_id)
    }

    fn insert(&mut self, job_id: u64, handle: AbortHandle) {
        self.0.insert(job_id, handle);
    }

    fn cancel_all(&mut self) {
        for (_, handle) in self.0.drain() {
            handle.abort();
        }
    }
}

struct HistoryCommand {
    seq: u64,
    mutation: HistoryMutation,
}

fn run_history_worker(
    path: std::path::PathBuf,
    max_entries: usize,
    mut commands: mpsc::UnboundedReceiver<HistoryCommand>,
    events: mpsc::UnboundedSender<AppEvent>,
) {
    let _ = events.send(AppEvent::HistoryLoaded {
        result: load_history_result(&path, max_entries),
    });
    let mut next = commands.blocking_recv();
    while let Some(HistoryCommand { seq, mutation }) = next {
        if mutation == HistoryMutation::Clear {
            // Keep clear as an ordering barrier and preserve the on-disk removal semantics.
            let event = match clear_history_on_disk(&path) {
                Ok(()) => AppEvent::HistoryCleared { seq },
                Err(error) => AppEvent::HistoryError { seq, error },
            };
            let _ = events.send(event);
            next = commands.blocking_recv();
            continue;
        }
        let mut sequences = vec![seq];
        let mut mutations = vec![mutation];
        next = None;
        while mutations.len() < 64 {
            let Ok(command) = commands.try_recv() else {
                break;
            };
            if command.mutation == HistoryMutation::Clear {
                next = Some(command);
                break;
            }
            sequences.push(command.seq);
            mutations.push(command.mutation);
        }
        let result = if max_entries == 0
            && mutations
                .iter()
                .all(|mutation| matches!(mutation, HistoryMutation::Upsert(_)))
        {
            // A session with history disabled must leave any existing file intact.
            Ok(Vec::new())
        } else {
            apply_history_mutations(&path, &mutations, max_entries)
        };
        match result {
            Ok(entries) => {
                let _ = events.send(AppEvent::HistorySynced {
                    seq: *sequences.last().unwrap(),
                    entries,
                });
            }
            Err(error) => {
                for seq in sequences {
                    let _ = events.send(AppEvent::HistoryError {
                        seq,
                        error: error.clone(),
                    });
                }
            }
        }
        if next.is_none() {
            next = commands.blocking_recv();
        }
    }
}

const FRAME_INTERVAL: Duration = Duration::from_millis(20);

struct Redraw {
    deadline: Option<Instant>,
    last_frame: Instant,
}

impl Redraw {
    fn mark(&mut self, now: Instant, streaming_chunk: bool) {
        let deadline = if streaming_chunk {
            now.max(self.last_frame + FRAME_INTERVAL)
        } else {
            now
        };
        self.deadline = Some(
            self.deadline
                .map_or(deadline, |pending| pending.min(deadline)),
        );
    }

    fn due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| deadline <= now)
    }

    fn drawn(&mut self, now: Instant) {
        self.deadline = None;
        self.last_frame = now;
    }
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending().await
    }
}

fn stream_chunk(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::TranslateChunk { .. } | AppEvent::FollowupChunk { .. }
    )
}

/// Merge only adjacent events of the same stream and job.
fn merge_stream_chunk(current: &mut AppEvent, next: AppEvent) -> Option<AppEvent> {
    match (current, &next) {
        (
            AppEvent::TranslateChunk { job_id, chunk },
            AppEvent::TranslateChunk {
                job_id: next_job,
                chunk: tail,
            },
        )
        | (
            AppEvent::FollowupChunk { job_id, chunk },
            AppEvent::FollowupChunk {
                job_id: next_job,
                chunk: tail,
            },
        ) if job_id == next_job => {
            chunk.push_str(tail);
            None
        }
        _ => Some(next),
    }
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("konyac-tui error: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let (cli, socket_override) = Cli::parse_with_socket_override();
    if let Some(path) = &cli.send_selection {
        let capture = capture_initial_input(&cli)?;
        return popup::send(
            path,
            &capture.text,
            cli.context.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(|e| format!("Cannot send selection: {e}"));
    }
    let config = TuiConfig::load(cli.tui_config.as_deref())?;

    let konyac = Arc::new(KonyacClient::from_options(
        cli.config.as_deref(),
        cli.endpoint.as_deref(),
    )?);
    let vocabd = Arc::new(VocabdClient::new(
        socket_override.unwrap_or_else(|| config.effective_vocabd_socket()),
    ));

    // Capture positional text or piped UTF-8 stdin BEFORE entering raw mode
    let capture = capture_initial_input(&cli)?;

    let sigint = signal(SignalKind::interrupt())
        .map_err(|e| format!("Failed to install SIGINT handler: {e}"))?;
    let sigwinch = signal(SignalKind::window_change())
        .map_err(|e| format!("Failed to install SIGWINCH handler: {e}"))?;

    install_panic_hook();
    let (mut terminal, _tty_guard) = enter_tui_terminal(config.mouse)
        .map_err(|e| format!("Failed to initialize controlling TTY (/dev/tty): {e}"))?;

    run_event_loop(
        &mut terminal,
        sigint,
        sigwinch,
        &cli,
        config,
        capture,
        konyac,
        vocabd,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_event_loop(
    terminal: &mut konyac_tui::tty_handoff::TuiTerminal,
    mut sigint: tokio::signal::unix::Signal,
    mut sigwinch: tokio::signal::unix::Signal,
    cli: &Cli,
    config: TuiConfig,
    capture: konyac_tui::cli::InitialCapture,
    konyac: Arc<KonyacClient>,
    vocabd: Arc<VocabdClient>,
) -> Result<(), String> {
    let history_path = default_history_path().ok();
    let max_history = config.history_max_entries;
    let mut sessions = Sessions::new(App::new(cli, config, capture));
    let (selection_tx, mut selection_rx) = mpsc::channel(1);
    let listener = if let Some(path) = &cli.listen {
        Some(
            popup::listen(path, selection_tx)
                .await
                .map_err(|e| format!("Cannot start popup socket: {e}"))?,
        )
    } else {
        None
    };
    let mut ui_state = UiState::default();
    let (history_events, mut history_rx) = mpsc::unbounded_channel();
    let (history_tx, history_worker) = if let Some(path) = history_path {
        let (htx, hrx) = mpsc::unbounded_channel::<HistoryCommand>();
        let worker = tokio::task::spawn_blocking(move || {
            run_history_worker(path, max_history, hrx, history_events)
        });
        (Some(htx), Some(worker))
    } else {
        (None, None)
    };
    let card_semaphore = Arc::new(Semaphore::new(
        sessions.current().app.config.vocab_card_concurrency,
    ));
    let start = |session: &mut Session| {
        spawn_metadata_refresh(session.app.meta_gen, &session.tx, &konyac, &vocabd);
        let actions = session.app.start_initial_translation_if_needed();
        dispatch_actions(
            actions,
            &session.tx,
            &konyac,
            &vocabd,
            &card_semaphore,
            history_tx.as_ref(),
            &mut session.jobs,
        );
    };
    start(sessions.current());

    let (term_tx, mut term_rx) = mpsc::unbounded_channel();
    let mut tty_reader = TtyEventReader::spawn(term_tx.clone());

    let now = Instant::now();
    let mut redraw = Redraw {
        deadline: Some(now),
        last_frame: now,
    };
    let mut spinner_deadline = None;
    let result = 'running: loop {
        let now = Instant::now();
        if redraw.due(now) {
            sessions.sync_tabs(&mut ui_state);
            let app = &mut sessions.current().app;
            if let Err(error) = terminal.draw(|frame| ui::render(frame, app, &mut ui_state)) {
                break Err(format!("Terminal draw failed: {error}"));
            }
            app.sync_ui_metrics(&ui_state.metrics);
            redraw.drawn(now);
        }

        let app = &mut sessions.current().app;
        let toast_deadline = app
            .toast
            .as_ref()
            .and_then(|toast| toast.expires_at)
            .map(Instant::from_std);
        if app.has_active_spinner() || ui_state.session_tabs.iter().any(|tab| tab.busy()) {
            spinner_deadline.get_or_insert_with(|| now + Duration::from_millis(100));
        } else {
            spinner_deadline = None;
        }

        let search_deadline = app.vocab.search_deadline.map(Instant::from_std);
        tokio::select! {
            _ = sigint.recv() => {
                // Raw-mode Ctrl+C is delivered through the TTY reader.
            }
            _ = sigwinch.recv() => {
                let _ = terminal.autoresize();
                redraw.mark(Instant::now(), false);
            }
            _ = wait_for_deadline(redraw.deadline) => {}
            _ = wait_for_deadline(toast_deadline) => {
                sessions.current().app.clear_expired_toast(std::time::Instant::now());
                redraw.mark(Instant::now(), false);
            }
            _ = wait_for_deadline(search_deadline) => {
                let session = sessions.current();
                dispatch_actions(
                    session.app.run_vocab_search(), &session.tx, &konyac, &vocabd,
                    &card_semaphore, history_tx.as_ref(), &mut session.jobs,
                );
                redraw.mark(Instant::now(), false);
            }
            _ = wait_for_deadline(spinner_deadline) => {
                spinner_deadline = None;
                let app = &mut sessions.current().app;
                app.spinner_tick = app.spinner_tick.wrapping_add(1);
                redraw.mark(Instant::now(), false);
            }
            Some(selection) = selection_rx.recv() => {
                if selection.admitted.is_closed() {
                    continue;
                }
                let accepted = sessions.open(cli, selection.text, selection.context);
                if accepted {
                    ui_state = UiState::default();
                    start(sessions.current());
                    redraw.mark(Instant::now(), false);
                }
                let _ = selection.admitted.send(accepted);
            }
            Some(event) = history_rx.recv() => {
                let session = sessions.current();
                let actions = session.app.handle_app_event(event);
                dispatch_actions(
                    actions, &session.tx, &konyac, &vocabd, &card_semaphore,
                    history_tx.as_ref(), &mut session.jobs,
                );
                redraw.mark(Instant::now(), false);
            }
            maybe_ev = term_rx.recv() => {
                let Some(first) = maybe_ev else { break Ok(()); };
                let mut current = Some(first);
                for count in 1..=64 {
                    let Some(ev) = current else { break; };
                    if ev.as_ref().is_ok_and(|item| sessions.switch_input(item, &ui_state.hit_map)) {
                        ui_state = UiState::default();
                        break;
                    }
                    let session = sessions.current();
                    let actions = match tty_item_actions(ev, &mut session.app, &ui_state.hit_map) {
                        Ok(actions) => actions,
                        Err(error) => break 'running Err(error),
                    };
                    if let LoopControl::Quit = handle_loop_actions(
                        actions, &mut session.app, terminal, &session.tx, &konyac, &vocabd,
                        &card_semaphore, history_tx.as_ref(), &mut session.jobs,
                    ) {
                        if !sessions.close(sessions.index()) {
                            break 'running Ok(());
                        }
                        ui_state = UiState::default();
                        break;
                    }
                    if count == 64 {
                        break;
                    }
                    current = term_rx.try_recv().ok();
                }
                redraw.mark(Instant::now(), false);
            }
            (index, first) = sessions.next_event() => {
                // Route responses to their owner without stealing keyboard focus.
                let focused = sessions.index();
                sessions.activate(index);
                let session = sessions.current();
                let mut close = false;
                for event in session.batch(first) {
                    cleanup_finished_job(&event, &mut session.jobs);
                    let chunk = stream_chunk(&event);
                    let actions = session.app.handle_app_event(event);
                    if focused == index || !chunk {
                        redraw.mark(Instant::now(), chunk);
                    }
                    if let LoopControl::Quit = handle_loop_actions(
                        actions, &mut session.app, terminal, &session.tx, &konyac, &vocabd,
                        &card_semaphore, history_tx.as_ref(), &mut session.jobs,
                    ) {
                        close = true;
                        break;
                    }
                }
                sessions.activate(focused);
                if close {
                    if !sessions.close(index) {
                        break 'running Ok(());
                    }
                    ui_state = UiState::default();
                    redraw.mark(Instant::now(), false);
                }
            }
        }
    };
    if let Some(listener) = listener {
        listener.abort();
        let _ = listener.await;
    }
    drop(sessions);
    tty_reader.stop_and_join().await;
    drop(history_tx);
    if let Some(worker) = history_worker {
        let _ = worker.await;
    }
    result
}

fn tty_item_actions(
    ev: std::io::Result<TtyInputItem>,
    app: &mut App,
    hit_map: &HitMap,
) -> Result<Vec<Action>, String> {
    Ok(
        match ev.map_err(|error| format!("Terminal event error: {error}"))? {
            TtyInputItem::Event(Event::Key(key)) => app.handle_key(key),
            TtyInputItem::KeyWithFallback { primary, fallback } => {
                app.handle_key_with_fallback(primary, Some(fallback))
            }
            TtyInputItem::Event(Event::Paste(text)) => app.handle_paste(text),
            TtyInputItem::Event(Event::Mouse(mouse)) => app.handle_mouse(mouse, hit_map),
            TtyInputItem::TextInput(text) => app.handle_text_input(text),
            TtyInputItem::KittyEnhanced(enhanced) => {
                app.kitty_enhanced = enhanced;
                Vec::new()
            }
            TtyInputItem::Warning(msg) => {
                app.set_global_toast(ToastKind::Error, msg);
                Vec::new()
            }
            TtyInputItem::Event(_) => Vec::new(),
        },
    )
}

fn cleanup_finished_job(ev: &AppEvent, active_jobs: &mut ActiveJobs) {
    match ev {
        AppEvent::TranslateDone { job_id }
        | AppEvent::TranslateUntranslatable { job_id, .. }
        | AppEvent::TranslateError { job_id, .. }
        | AppEvent::FollowupDone { job_id }
        | AppEvent::FollowupError { job_id, .. }
        | AppEvent::WorkbenchIndexLoaded { job_id, .. }
        | AppEvent::WorkbenchCardLoaded { job_id, .. }
        | AppEvent::WorkbenchRowSaved { job_id, .. }
        | AppEvent::CardPreviewLoaded { job_id, .. }
        | AppEvent::TipDistilled { job_id, .. }
        | AppEvent::TipFallbackGenerated { job_id, .. }
        | AppEvent::EntrySaved { job_id, .. }
        | AppEvent::TipSaved { job_id, .. } => {
            active_jobs.remove(job_id);
        }
        AppEvent::WorkbenchMatchesLoaded { match_gen, .. } => {
            active_jobs.remove(match_gen);
        }
        _ => {}
    }
}

enum LoopControl {
    Continue,
    Quit,
}

#[allow(clippy::too_many_arguments)]
fn handle_loop_actions(
    actions: Vec<Action>,
    app: &mut App,
    terminal: &mut konyac_tui::tty_handoff::TuiTerminal,
    tx: &mpsc::UnboundedSender<AppEvent>,
    konyac: &Arc<KonyacClient>,
    vocabd: &Arc<VocabdClient>,
    card_semaphore: &CardSemaphore,
    history_tx: Option<&mpsc::UnboundedSender<HistoryCommand>>,
    active_jobs: &mut ActiveJobs,
) -> LoopControl {
    let mut normal_actions = Vec::new();
    for action in actions {
        match action {
            Action::Quit => return LoopControl::Quit,
            Action::WriteOutputAndQuit { path, text } => {
                if let Err(err) = clipboard::write_output_file(&path, &text) {
                    app.set_global_toast(
                        konyac_tui::app::ToastKind::Error,
                        format!("Copy failed: {err}"),
                    );
                } else {
                    return LoopControl::Quit;
                }
            }
            Action::WriteClipboard {
                op_id,
                text,
                quit_after,
            } => {
                if let Some(ref cmd) = app.config.copy_cmd {
                    let cmd = cmd.clone();
                    let tx_c = tx.clone();
                    tokio::spawn(async move {
                        let result = clipboard::write_via_command(&cmd, &text).await;
                        let _ = tx_c.send(AppEvent::ClipboardWritten {
                            op_id,
                            quit_after,
                            result,
                        });
                    });
                } else {
                    let backend = terminal.backend_mut();
                    let result = backend
                        .flush()
                        .map_err(|error| format!("Failed flushing terminal: {error}"))
                        .and_then(|()| clipboard::write_osc52(backend.tty_mut(), &text));
                    let _ = tx.send(AppEvent::ClipboardWritten {
                        op_id,
                        quit_after,
                        result,
                    });
                }
            }
            other => normal_actions.push(other),
        }
    }
    dispatch_actions(
        normal_actions,
        tx,
        konyac,
        vocabd,
        card_semaphore,
        history_tx,
        active_jobs,
    );
    LoopControl::Continue
}

fn spawn_metadata_refresh(
    meta_gen: u64,
    tx: &mpsc::UnboundedSender<AppEvent>,
    konyac: &Arc<KonyacClient>,
    vocabd: &Arc<VocabdClient>,
) {
    let tx_k = tx.clone();
    let k = Arc::clone(konyac);
    tokio::spawn(async move {
        let result = k.health().await.map_err(|e| e.to_string());
        let _ = tx_k.send(AppEvent::KonyacHealth { meta_gen, result });
    });

    let tx_v = tx.clone();
    let v = Arc::clone(vocabd);
    tokio::spawn(async move {
        let health = v.health().await.map_err(|e| e.to_string());
        let schema = if health.is_ok() {
            Some(v.fetch_schema_manifest().await.map_err(|e| e.to_string()))
        } else {
            None
        };
        let _ = tx_v.send(AppEvent::VocabdSnapshot {
            meta_gen,
            health,
            schema,
        });
    });
}

async fn lookup_preview_entry(
    vocabd: &VocabdClient,
    source_lang: &str,
    expression: &str,
) -> Result<Option<(MatchHit, EntryDetail)>, String> {
    let hits = vocabd
        .match_text(source_lang, expression, 10)
        .await
        .unwrap_or_default();
    let norm = normalize_lemma(expression);
    let mut exact = hits
        .iter()
        .filter(|hit| normalize_lemma(&hit.lemma) == norm);
    let candidate = match (exact.next(), exact.next(), hits.as_slice()) {
        (Some(hit), None, _) | (None, None, [hit]) => hit,
        _ => return Ok(None),
    };
    let entry = vocabd
        .get_entry(&candidate.entry_id)
        .await
        .map_err(|err| err.to_string())?;
    let matches = normalize_lemma(&entry.lemma) == norm
        || entry.forms.iter().any(|form| normalize_lemma(form) == norm);
    Ok(matches.then(|| (candidate.clone(), entry)))
}

fn dispatch_actions(
    actions: Vec<Action>,
    tx: &mpsc::UnboundedSender<AppEvent>,
    konyac: &Arc<KonyacClient>,
    vocabd: &Arc<VocabdClient>,
    card_semaphore: &CardSemaphore,
    history_tx: Option<&mpsc::UnboundedSender<HistoryCommand>>,
    active_jobs: &mut ActiveJobs,
) {
    for action in actions {
        match action {
            Action::CancelJob(job_id) => {
                if let Some(handle) = active_jobs.remove(&job_id) {
                    handle.abort();
                }
            }
            Action::StartTranslate { job_id, req } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                // Single task directly owning the HTTP SSE response so `handle.abort()` drops it immediately!
                let handle = tokio::spawn(async move {
                    k.stream_translate_with(req, |delta| {
                        forward_translate_delta(job_id, delta, &tx_c)
                    })
                    .await;
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::StartFollowup { job_id, req } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let handle = tokio::spawn(async move {
                    k.stream_translate_with(req, |delta| {
                        forward_followup_delta(job_id, delta, &tx_c)
                    })
                    .await;
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                source_text,
                translation_text,
                target_lang,
                already_shown,
                existing_source_lang,
                service,
                model,
                thinking,
                structured_thinking,
                cefr,
                bypass_cache,
            } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let handle = tokio::spawn(async move {
                    let inferred = konyac_tui::schemas::infer_entry_source_lang(&source_text);
                    let initial_lang = existing_source_lang
                        .as_deref()
                        .filter(|lang| *lang != "und")
                        .or((inferred != "und").then_some(inferred));
                    let target = StructuredTarget {
                        target_lang: &target_lang,
                        service: service.as_deref(),
                        model: model.as_deref(),
                        thinking: structured_thinking.resolve(thinking),
                        cefr,
                    };
                    let count = target_workbench_page_size(&source_text);
                    let mut req = build_workbench_index_request(
                        &source_text,
                        &translation_text,
                        &already_shown,
                        &target,
                        count,
                    );
                    req.no_cache = bypass_cache;
                    let result = async {
                        let raw = k
                            .complete_structured(&req)
                            .await
                            .map_err(|err| err.to_string())?;
                        let mut index =
                            parse_workbench_index_response(&raw, cefr, count, &already_shown)?;
                        if index.source_lang == "und" {
                            index.source_lang = match initial_lang {
                                Some(lang) => lang.to_string(),
                                None => {
                                    let sample = index
                                        .items
                                        .first()
                                        .map_or(source_text.as_str(), |item| item.lemma.as_str());
                                    resolve_entry_source_lang(
                                        &k,
                                        sample,
                                        &source_text,
                                        target.service,
                                        target.model,
                                    )
                                    .await
                                }
                            };
                        }
                        Ok(index)
                    }
                    .await;
                    let _ = tx_c.send(AppEvent::WorkbenchIndexLoaded {
                        job_id,
                        snapshot_id,
                        result,
                    });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::FetchWorkbenchCard {
                job_id,
                snapshot_id,
                row_id,
                lemma,
                preview_gloss,
                source_lang,
                context,
                new_lemma,
                existing_senses,
                bypass_cache,
            } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let semaphore = Arc::clone(card_semaphore);
                let handle = tokio::spawn(async move {
                    let result = async {
                        // Build the request only once a bounded card slot is available.
                        let _permit = semaphore.acquire().await.map_err(|err| err.to_string())?;
                        let target = StructuredTarget {
                            target_lang: &context.target_lang,
                            service: context.service.as_deref(),
                            model: context.model.as_deref(),
                            thinking: context.structured_thinking.resolve(context.thinking),
                            cefr: context.cefr,
                        };
                        let mut req = if new_lemma {
                            build_new_lemma_card_request(
                                &lemma,
                                &context.source_text,
                                &context.translation_text,
                                &target,
                            )
                        } else {
                            build_card_preview_request(
                                &lemma,
                                &context.source_text,
                                &context.translation_text,
                                &target,
                                context.card_schema.clone(),
                                &existing_senses,
                            )
                        };
                        add_workbench_card_context(&mut req, &preview_gloss);
                        if source_lang != "und" {
                            req.extra
                                .get_or_insert_with(String::new)
                                .push_str(&format!(" Source language: {source_lang}."));
                        }
                        req.no_cache = bypass_cache;
                        let raw = k
                            .complete_structured(&req)
                            .await
                            .map_err(|err| err.to_string())?;
                        let parsed = if new_lemma {
                            ParsedCardResult {
                                card: parse_new_lemma_card_response(&raw)?,
                                matched_sense_id: None,
                            }
                        } else {
                            parse_card_result(&raw, &existing_senses)?
                        };
                        if parsed.matched_sense_id.is_none()
                            && normalize_lemma(&lemma) != normalize_lemma(&parsed.card.lemma)
                        {
                            return Err(format!(
                                "Generated card lemma '{}' did not match candidate '{}'",
                                parsed.card.lemma, lemma
                            ));
                        }
                        Ok(parsed)
                    }
                    .await;
                    let _ = tx_c.send(AppEvent::WorkbenchCardLoaded {
                        job_id,
                        snapshot_id,
                        row_id,
                        result,
                    });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::MatchWorkbenchRows {
                snapshot_id,
                match_gen,
                source_lang,
                rows,
            } => {
                let tx = tx.clone();
                let vocabd = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let source_lang = if source_lang == "und" {
                        "auto".into()
                    } else {
                        source_lang
                    };
                    let results: Vec<WorkbenchMatchResult> = stream::iter(rows)
                        .map(|(row_id, lemma)| {
                            let vocabd = &vocabd;
                            let source_lang = &source_lang;
                            async move {
                                let norm = normalize_lemma(&lemma);
                                let hit = vocabd
                                    .match_text(source_lang, &lemma, 10)
                                    .await
                                    .map(|hits| {
                                        hits.into_iter()
                                            .find(|hit| normalize_lemma(&hit.lemma) == norm)
                                    })
                                    .map_err(|_| ());
                                let entry = match hit {
                                    Ok(Some(hit)) => vocabd
                                        .get_entry(&hit.entry_id)
                                        .await
                                        .map(Some)
                                        .map_err(|_| ()),
                                    Ok(None) => Ok(None),
                                    Err(()) => Err(()),
                                };
                                (row_id, entry)
                            }
                        })
                        .buffer_unordered(4)
                        .collect()
                        .await;
                    let _ = tx.send(AppEvent::WorkbenchMatchesLoaded {
                        snapshot_id,
                        match_gen,
                        results,
                    });
                })
                .abort_handle();
                active_jobs.insert(match_gen, handle);
            }
            Action::SaveWorkbenchRow {
                job_id,
                snapshot_id,
                row_id,
                idempotency_key,
                req,
            } => {
                let tx_c = tx.clone();
                let v = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let result = v.create_or_merge_entry(&idempotency_key, &req).await;
                    let _ = tx_c.send(AppEvent::WorkbenchRowSaved {
                        job_id,
                        snapshot_id,
                        row_id,
                        result,
                    });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::UpsertHistory { seq, entry, .. } => {
                if let Some(htx) = history_tx {
                    let _ = htx.send(HistoryCommand {
                        seq,
                        mutation: HistoryMutation::Upsert(entry),
                    });
                }
            }
            Action::DeleteHistory { seq, id, .. } => {
                if let Some(htx) = history_tx {
                    let _ = htx.send(HistoryCommand {
                        seq,
                        mutation: HistoryMutation::Delete(id),
                    });
                }
            }
            Action::ClearHistory { seq } => {
                if let Some(htx) = history_tx {
                    let _ = htx.send(HistoryCommand {
                        seq,
                        mutation: HistoryMutation::Clear,
                    });
                }
            }
            Action::StartCardPreview {
                job_id,
                structured_thinking,
                expression,
                preview_gloss,
                source_text,
                translation_text,
                target_lang,
                service,
                model,
                thinking,
                cefr,
                card_schema,
            } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let v = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let target = StructuredTarget {
                        target_lang: &target_lang,
                        service: service.as_deref(),
                        model: model.as_deref(),
                        thinking: structured_thinking.resolve(thinking),
                        cefr,
                    };
                    let result = async {
                        let script_lang = infer_unambiguous_source_lang(&expression)
                            .or_else(|| infer_unambiguous_source_lang(&source_text));
                        let initial_lang = script_lang.unwrap_or("auto");
                        let norm = normalize_lemma(&expression);
                        let mut matched =
                            lookup_preview_entry(&v, initial_lang, &expression).await?;
                        let local_lang = matched
                            .as_ref()
                            .map(|(_, entry)| entry.source_lang.as_str())
                            .filter(|lang| !lang.is_empty() && *lang != "und");
                        let source_lang = match local_lang.or(script_lang) {
                            Some(lang) => lang.to_string(),
                            None => {
                                resolve_entry_source_lang(
                                    &k,
                                    &expression,
                                    &source_text,
                                    target.service,
                                    target.model,
                                )
                                .await
                            }
                        };
                        if initial_lang == "auto"
                            && source_lang != "und"
                            && local_lang.is_none()
                            && let Some(hit) =
                                lookup_preview_entry(&v, &source_lang, &expression).await?
                        {
                            matched = Some(hit);
                        }

                        let mut matches = Vec::new();
                        let mut existing_senses = Vec::new();
                        let parsed = if let Some((hit, entry)) = matched {
                            matches.push(hit);
                            existing_senses = entry.sense_summaries();
                            let covered = if let Some(gloss) = preview_gloss.as_deref() {
                                existing_senses
                                    .iter()
                                    .find(|(_, _, saved)| core_glosses_overlap(saved, gloss))
                            } else if source_text.trim().is_empty()
                                || normalize_lemma(&source_text) == norm
                            {
                                existing_senses.first()
                            } else {
                                None
                            };
                            let stored = || entry.to_card(EntryKind::Word);
                            if let Some((id, _, _)) = covered
                                && let Some(card) = stored()
                            {
                                ParsedCardResult {
                                    card,
                                    matched_sense_id: Some(id.clone()),
                                }
                            } else {
                                let req = build_card_preview_request(
                                    &expression,
                                    &source_text,
                                    &translation_text,
                                    &target,
                                    card_schema,
                                    &existing_senses,
                                );
                                let raw = k
                                    .complete_structured(&req)
                                    .await
                                    .map_err(|err| err.to_string())?;
                                let mut parsed = parse_card_result(&raw, &existing_senses)?;
                                if normalize_lemma(&entry.lemma)
                                    != normalize_lemma(&parsed.card.lemma)
                                {
                                    return Err(format!(
                                        "Generated card did not match wordbook lemma '{}'",
                                        entry.lemma
                                    ));
                                }
                                if parsed.matched_sense_id.is_some()
                                    && let Some(card) = stored()
                                {
                                    parsed.card = card;
                                }
                                parsed
                            }
                        } else {
                            let req = build_new_lemma_card_request(
                                &expression,
                                &source_text,
                                &translation_text,
                                &target,
                            );
                            let raw = k
                                .complete_structured(&req)
                                .await
                                .map_err(|err| err.to_string())?;
                            ParsedCardResult {
                                card: parse_new_lemma_card_response(&raw)?,
                                matched_sense_id: None,
                            }
                        };
                        Ok(CardPreviewResult {
                            parsed,
                            matches,
                            existing_senses,
                            source_lang,
                        })
                    }
                    .await;
                    let _ = tx_c.send(AppEvent::CardPreviewLoaded { job_id, result });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::StartDistillTip {
                job_id,
                word_entry,
                question,
                reply,
                source_text,
                target_lang,
                service,
                model,
                thinking,
                tip_schema,
            } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let v = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let req = build_distill_tip_request(
                        &question,
                        &reply,
                        &target_lang,
                        service.as_deref(),
                        model.as_deref(),
                        thinking,
                        tip_schema,
                    );
                    let result = match k.complete_structured(&req).await {
                        Ok(raw) => match finish_distill_tip(&raw) {
                            Ok(tip) => {
                                if let Some(entry) = word_entry {
                                    let source_lang = entry.source_lang.clone();
                                    let targets = word_tip_targets(&entry, &tip.target_lemma);
                                    let _ = tx_c.send(AppEvent::TipDistilled {
                                        job_id,
                                        result: Ok((tip, targets, source_lang, false)),
                                    });
                                    return;
                                }
                                let ctx = if source_text.trim().is_empty() {
                                    question.as_str()
                                } else {
                                    source_text.as_str()
                                };
                                let source_lang = if tip.target_lemma.trim().is_empty() {
                                    "und".to_string()
                                } else {
                                    resolve_entry_source_lang(
                                        &k,
                                        &tip.target_lemma,
                                        ctx,
                                        service.as_deref(),
                                        model.as_deref(),
                                    )
                                    .await
                                };
                                let (match_lang, match_limit) = if source_lang == "und" {
                                    ("auto", 20)
                                } else {
                                    (source_lang.as_str(), 5)
                                };
                                let (mut matches, match_lookup_failed) =
                                    if tip.target_lemma.is_empty() {
                                        (Vec::new(), false)
                                    } else {
                                        match v
                                            .match_text(match_lang, &tip.target_lemma, match_limit)
                                            .await
                                        {
                                            Ok(m) => (m, false),
                                            Err(_) => (Vec::new(), true),
                                        }
                                    };
                                let norm_target = normalize_lemma(&tip.target_lemma);
                                matches.sort_by_key(|h| normalize_lemma(&h.lemma) != norm_target);
                                let details = futures_util::future::join_all(
                                    matches.iter().take(5).map(|hit| v.get_entry(&hit.entry_id)),
                                )
                                .await;
                                let mut details = details.into_iter();
                                let mut targets = Vec::new();
                                for hit in matches {
                                    let detail = details.next().and_then(Result::ok);
                                    let entry_source_lang = detail
                                        .as_ref()
                                        .map(|d| d.source_lang.clone())
                                        .unwrap_or_default();
                                    targets.push(TipAttachTarget::ExistingEntry {
                                        entry_id: hit.entry_id.clone(),
                                        lemma: hit.lemma.clone(),
                                        status: hit.status.clone(),
                                        source_lang: entry_source_lang,
                                        glosses: hit.glosses.clone(),
                                    });
                                    if let Some(d) = detail {
                                        for sense in d.senses {
                                            targets.push(TipAttachTarget::ExistingSense {
                                                entry_id: hit.entry_id.clone(),
                                                lemma: hit.lemma.clone(),
                                                sense_id: sense.id,
                                                pos: sense.pos,
                                                gloss: sense.gloss,
                                            });
                                        }
                                    }
                                }
                                targets.push(TipAttachTarget::CreateWithFallbackCard {
                                    lemma: tip.target_lemma.clone(),
                                    source_lang: source_lang.clone(),
                                });
                                Ok((tip, targets, source_lang, match_lookup_failed))
                            }
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e.to_string()),
                    };
                    let _ = tx_c.send(AppEvent::TipDistilled { job_id, result });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::GenerateTipFallback { job_id, req } => {
                let tx_c = tx.clone();
                let k = Arc::clone(konyac);
                let handle = tokio::spawn(async move {
                    let result = k
                        .complete_structured(&req)
                        .await
                        .map_err(|err| err.to_string())
                        .and_then(|raw| parse_new_lemma_card_response(&raw));
                    let _ = tx_c.send(AppEvent::TipFallbackGenerated { job_id, result });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::SaveEntry {
                job_id,
                idempotency_key,
                req,
            } => {
                let tx_c = tx.clone();
                let v = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let result = v.create_or_merge_entry(&idempotency_key, &req).await;
                    let _ = tx_c.send(AppEvent::EntrySaved { job_id, result });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::SaveTipAttach {
                job_id,
                idempotency_key,
                entry_id,
                req,
            } => {
                let tx_c = tx.clone();
                let v = Arc::clone(vocabd);
                let handle = tokio::spawn(async move {
                    let result = v.attach_tip(&entry_id, &idempotency_key, &req).await;
                    let _ = tx_c.send(AppEvent::TipSaved { job_id, result });
                })
                .abort_handle();
                active_jobs.insert(job_id, handle);
            }
            Action::Vocab(request) => {
                let vocabd = Arc::clone(vocabd);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let result = request.run(&vocabd).await;
                    let _ = tx.send(AppEvent::Vocab(Box::new(result)));
                });
            }
            Action::RefreshMetadata { meta_gen } => {
                spawn_metadata_refresh(meta_gen, tx, konyac, vocabd);
            }
            Action::WriteClipboard { .. } | Action::WriteOutputAndQuit { .. } | Action::Quit => {}
        }
    }
}

fn word_tip_targets(entry: &EntryDetail, fallback_lemma: &str) -> Vec<TipAttachTarget> {
    let mut targets = vec![TipAttachTarget::ExistingEntry {
        entry_id: entry.id.clone(),
        lemma: entry.lemma.clone(),
        status: entry.status.clone(),
        source_lang: entry.source_lang.clone(),
        glosses: entry
            .senses
            .iter()
            .map(|sense| sense.gloss.clone())
            .collect(),
    }];
    targets.extend(
        entry
            .senses
            .iter()
            .map(|sense| TipAttachTarget::ExistingSense {
                entry_id: entry.id.clone(),
                lemma: entry.lemma.clone(),
                sense_id: sense.id.clone(),
                pos: sense.pos.clone(),
                gloss: sense.gloss.clone(),
            }),
    );
    let lemma = if fallback_lemma.trim().is_empty() {
        &entry.lemma
    } else {
        fallback_lemma
    };
    targets.push(TipAttachTarget::CreateWithFallbackCard {
        lemma: lemma.to_owned(),
        source_lang: entry.source_lang.clone(),
    });
    targets
}

async fn resolve_entry_source_lang(
    konyac: &KonyacClient,
    target_text: &str,
    surrounding_context: &str,
    service: Option<&str>,
    model: Option<&str>,
) -> String {
    if target_text.trim().is_empty() && surrounding_context.trim().is_empty() {
        return "und".to_string();
    }
    if let Some(lang) = infer_unambiguous_source_lang(target_text)
        .or_else(|| infer_unambiguous_source_lang(surrounding_context))
    {
        return lang.to_string();
    }
    let req = build_detect_source_lang_request(target_text, surrounding_context, service, model);
    match konyac.complete_structured(&req).await {
        Ok(raw) => parse_detect_source_lang_response(&raw),
        Err(_) => "und".to_string(),
    }
}

fn forward_translate_delta(
    job_id: u64,
    delta: SseDelta,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> bool {
    match delta {
        SseDelta::Chunk(chunk) => tx.send(AppEvent::TranslateChunk { job_id, chunk }).is_ok(),
        SseDelta::Done => tx.send(AppEvent::TranslateDone { job_id }).is_ok(),
        SseDelta::Untranslatable(message) => tx
            .send(AppEvent::TranslateUntranslatable { job_id, message })
            .is_ok(),
        SseDelta::Error(err) => tx
            .send(AppEvent::TranslateError {
                job_id,
                error: err.to_string(),
            })
            .is_ok(),
    }
}

fn forward_followup_delta(
    job_id: u64,
    delta: SseDelta,
    tx: &mpsc::UnboundedSender<AppEvent>,
) -> bool {
    match delta {
        SseDelta::Chunk(chunk) => tx.send(AppEvent::FollowupChunk { job_id, chunk }).is_ok(),
        SseDelta::Done => tx.send(AppEvent::FollowupDone { job_id }).is_ok(),
        SseDelta::Untranslatable(error) => {
            tx.send(AppEvent::FollowupError { job_id, error }).is_ok()
        }
        SseDelta::Error(err) => tx
            .send(AppEvent::FollowupError {
                job_id,
                error: err.to_string(),
            })
            .is_ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_merging_preserves_stream_kind_job_and_event_order() {
        let translate = |job_id, chunk: &str| AppEvent::TranslateChunk {
            job_id,
            chunk: chunk.into(),
        };
        let mut current = translate(1, "one");
        assert!(merge_stream_chunk(&mut current, translate(1, " two")).is_none());
        assert!(
            matches!(merge_stream_chunk(&mut current, translate(2, "later")),
            Some(AppEvent::TranslateChunk { job_id: 2, chunk }) if chunk == "later")
        );
        assert!(matches!(
            merge_stream_chunk(
                &mut current,
                AppEvent::FollowupChunk {
                    job_id: 1,
                    chunk: "follow".into()
                }
            ),
            Some(AppEvent::FollowupChunk { .. })
        ));
        assert!(matches!(
            merge_stream_chunk(&mut current, AppEvent::TranslateDone { job_id: 1 }),
            Some(AppEvent::TranslateDone { job_id: 1 })
        ));
        assert!(
            matches!(current, AppEvent::TranslateChunk { job_id: 1, chunk } if chunk == "one two")
        );
    }

    #[test]
    fn stream_frames_coalesce_and_immediate_events_override_the_deadline() {
        let now = Instant::now();
        let mut redraw = Redraw {
            deadline: None,
            last_frame: now,
        };
        redraw.mark(now + Duration::from_millis(2), true);
        redraw.mark(now + Duration::from_millis(5), true);
        assert_eq!(redraw.deadline, Some(now + FRAME_INTERVAL));
        assert!(!redraw.due(now + Duration::from_millis(5)));

        let immediate = now + Duration::from_millis(6);
        redraw.mark(immediate, false);
        redraw.mark(immediate, true);
        assert!(redraw.due(immediate));
        redraw.drawn(immediate);
        assert!(!redraw.due(immediate + FRAME_INTERVAL));
        redraw.mark(immediate + FRAME_INTERVAL, true);
        assert!(redraw.due(immediate + FRAME_INTERVAL));
    }

    #[test]
    fn history_worker_batches_upserts_and_preserves_clear_order() {
        use konyac_tui::history::HistoryEntry;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let (tx, rx) = mpsc::unbounded_channel();
        let (events, mut received) = mpsc::unbounded_channel();
        let entry = |id: &str| HistoryEntry {
            id: id.into(),
            timestamp_secs: 0,
            source_text: id.into(),
            translation_text: id.into(),
            target_lang: "en".into(),
            model: None,
            followup_turns: Vec::new(),
            translation_complete: true,
        };
        for (seq, mutation) in [
            (1, HistoryMutation::Upsert(entry("first"))),
            (2, HistoryMutation::Delete("first".into())),
            (3, HistoryMutation::Clear),
            (4, HistoryMutation::Upsert(entry("last"))),
        ] {
            tx.send(HistoryCommand { seq, mutation }).unwrap();
        }
        drop(tx);
        run_history_worker(path.clone(), 10, rx, events);
        assert!(
            matches!(received.try_recv(), Ok(AppEvent::HistoryLoaded { result: Ok(entries) }) if entries.is_empty())
        );
        assert!(
            matches!(received.try_recv(), Ok(AppEvent::HistorySynced { seq: 2, entries }) if entries.is_empty())
        );
        assert!(matches!(
            received.try_recv(),
            Ok(AppEvent::HistoryCleared { seq: 3 })
        ));
        assert!(
            matches!(received.try_recv(), Ok(AppEvent::HistorySynced { seq: 4, entries }) if entries == [entry("last")])
        );
        assert!(received.try_recv().is_err());
        assert_eq!(load_history_result(&path, 10).unwrap(), vec![entry("last")]);
    }

    #[test]
    fn disabled_history_preserves_existing_disk_entries() {
        use konyac_tui::history::HistoryEntry;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let existing = HistoryEntry {
            id: "existing".into(),
            timestamp_secs: 0,
            source_text: "saved source".into(),
            translation_text: "saved output".into(),
            target_lang: "en".into(),
            model: None,
            followup_turns: Vec::new(),
            translation_complete: true,
        };
        apply_history_mutations(&path, &[HistoryMutation::Upsert(existing.clone())], 10).unwrap();

        let (tx, rx) = mpsc::unbounded_channel();
        let (events, mut received) = mpsc::unbounded_channel();
        tx.send(HistoryCommand {
            seq: 1,
            mutation: HistoryMutation::Upsert(HistoryEntry {
                id: "new".into(),
                ..existing.clone()
            }),
        })
        .unwrap();
        drop(tx);
        run_history_worker(path.clone(), 0, rx, events);
        assert!(
            matches!(received.try_recv(), Ok(AppEvent::HistoryLoaded { result: Ok(entries) }) if entries.is_empty())
        );
        assert!(
            matches!(received.try_recv(), Ok(AppEvent::HistorySynced { seq: 1, entries }) if entries.is_empty())
        );
        assert_eq!(load_history_result(&path, 10).unwrap(), vec![existing]);
    }
}
