use super::*;
use crate::cli::{Cli, InitialCapture};
use crate::client::konyac::ServiceInfo;
use crate::client::vocabd::{
    EntryDetail, EntryStatus, ReviewRating, SavedEntryResponse, VocabClientError, VocabdHealth,
};
use crate::config::{CefrLevel, TuiConfig};
use crate::history::HistoryEntry;
use crate::keymap::{KeySpec, Scope};
use crate::schemas::{
    EntryKind, ExtractTipOutput, ParsedCardResult, SUPPORTED_VOCABD_API_VERSION, SchemaManifest,
    TipKind, VocabCardOutput, WorkbenchCandidateItem, WorkbenchIndexOutput,
};
use crate::ui::state::{HitMap, ListHitArea};
use crate::vocab::{
    Mutation, Request as VocabRequest, Response as VocabResponse, ReviewUiState, VocabModal,
};
use clap::Parser;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

fn test_app(capture: InitialCapture) -> App {
    let cli = Cli::parse_from(["konyac-tui"]);
    App::new(&cli, TuiConfig::default(), capture)
}

fn vocab_key(app: &mut App, code: KeyCode) -> Vec<Action> {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn word_entry(senses: usize) -> EntryDetail {
    use crate::client::vocabd::EntrySenseDetail;
    EntryDetail {
        id: "entry-1".into(),
        revision: 7,
        lemma: "ring".into(),
        kind: "word".into(),
        status: "learning".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        senses: (1..=senses)
            .map(|index| EntrySenseDetail {
                id: format!("sense-{index}"),
                pos: "noun".into(),
                gloss: format!("meaning {index}"),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

#[test]
fn standalone_wordbook_and_review_start_without_konyac() {
    for (flag, view) in [("--vocab", View::Wordbook), ("--review", View::Review)] {
        let cli = Cli::parse_from(["konyac-tui", flag]);
        let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
        assert_eq!((app.view, app.mode), (view, Mode::Normal));
        assert!(app.standalone_vocab_mode && !app.konyac_online);
        assert!(app.start_initial_translation_if_needed().is_empty());
        let manifest = SchemaManifest::bundled();
        let actions = app.handle_app_event(AppEvent::VocabdSnapshot {
            meta_gen: app.meta_gen,
            health: Ok(VocabdHealth {
                api_version: 1,
                schema_manifest_etag: manifest.manifest_etag.clone(),
                language_pairs: vec![crate::client::vocabd::LanguagePairSummary {
                    source_lang: "en".into(),
                    target_lang: "zh-cn".into(),
                    total_entries: 1,
                    due_count: 1,
                    last_updated_at: 20,
                }],
                ..Default::default()
            }),
            schema: Some(Ok(SchemaManifest {
                from_daemon: true,
                ..manifest
            })),
        });
        assert!(matches!(&actions[0], Action::Vocab(request)
            if matches!(request.as_ref(), VocabRequest::Entries(_, params)
                if params.source_lang.as_deref() == Some("en") && params.target_lang.as_deref() == Some("zh-cn"))));
        assert!(matches!(&actions[1], Action::Vocab(request)
            if matches!(request.as_ref(), VocabRequest::Due(_, Some(source), Some(target))
                if source == "en" && target == "zh-cn")));
        assert!(vocab_key(&mut app, KeyCode::Esc).is_empty());
        assert_eq!(app.view, view);
    }
}

#[test]
fn wordbook_delete_uses_frozen_entry_or_selected_sense_and_guards_last_sense() {
    use crate::client::vocabd::PatchSenseOp;
    let mut app = test_app(InitialCapture::default());
    mark_vocabd_ready(&mut app);
    app.mode = Mode::Normal;
    app.view = View::Wordbook;
    app.vocab.selected_detail = Some(word_entry(2));

    let repeated =
        KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
    assert!(app.handle_key(repeated).is_empty());
    assert!(app.overlay.is_none());
    assert!(vocab_key(&mut app, KeyCode::Char('d')).is_empty());
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::Vocab(modal)) if matches!(modal.as_ref(), VocabModal::ConfirmDeleteEntry { .. })
    ));
    assert!(vocab_key(&mut app, KeyCode::Char('q')).is_empty());
    let actions = vocab_key(&mut app, KeyCode::Enter);
    assert!(matches!(actions.as_slice(), [Action::Vocab(request)]
        if matches!(request.as_ref(), VocabRequest::Mutate(Mutation::DeleteEntry(id, 7)) if id == "entry-1")));

    app.handle_app_event(AppEvent::Vocab(Box::new(VocabResponse::Mutated(Ok(())))));
    mark_vocabd_ready(&mut app);
    app.vocab.selected_detail = Some(word_entry(2));
    assert!(vocab_key(&mut app, KeyCode::Char('D')).is_empty());
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::Vocab(modal)) if matches!(modal.as_ref(), VocabModal::ConfirmDeleteSense { selected: 0, .. })
    ));
    vocab_key(&mut app, KeyCode::Down);
    let actions = vocab_key(&mut app, KeyCode::Enter);
    assert!(matches!(actions.as_slice(), [Action::Vocab(request)]
        if matches!(request.as_ref(), VocabRequest::Mutate(Mutation::PatchEntry(id, patch))
            if id == "entry-1" && patch.expected_revision == 7
                && patch.senses == [PatchSenseOp::Delete { sense_id: "sense-2".into() }])));

    app.handle_app_event(AppEvent::Vocab(Box::new(VocabResponse::Mutated(Ok(())))));
    app.vocab.selected_detail = Some(word_entry(1));
    app.toast = None;
    assert!(vocab_key(&mut app, KeyCode::Char('D')).is_empty());
    assert!(app.overlay.is_none());
    let toast = app.active_toast().unwrap();
    assert_eq!(toast.kind, ToastKind::Warning);
    assert_eq!(
        toast.text,
        "Cannot delete the last sense; press d to delete the entry"
    );
}

#[test]
fn word_followup_keeps_translation_session_and_returns_to_wordbook() {
    let mut app = test_app(InitialCapture::default());
    app.view = View::Wordbook;
    app.mode = Mode::Normal;
    app.vocab.selected_detail = Some(word_entry(1));
    app.konyac_online = true;
    app.services.push(ServiceInfo {
        name: "test".into(),
        protocol: "anthropic".into(),
        models: vec!["model".into()],
        thinking: None,
    });
    app.translation_text = "Translation".into();
    app.translate_followup.input = "Translation draft".into();
    app.translate_followup.turns.push(FollowupTurn {
        question: "Translate question".into(),
        answer: "Translate answer".into(),
        complete: true,
        error: None,
        rev: 0,
    });

    vocab_key(&mut app, KeyCode::Char('f'));
    assert_eq!((app.view, app.mode), (View::Followup, Mode::Insert));
    app.handle_text_input("Word question".into());
    let actions = vocab_key(&mut app, KeyCode::Enter);
    let [Action::StartFollowup { job_id, req }] = actions.as_slice() else {
        panic!("missing word follow-up request");
    };
    let history = req.history.as_ref().unwrap();
    assert_eq!(history[0].role, "user");
    let context: Value = serde_json::from_str(&history[0].content).unwrap();
    assert_eq!(context["wordbook_entry"]["lemma"], "ring");
    assert_eq!(context["wordbook_entry"]["senses"][0]["gloss"], "meaning 1");
    assert_eq!(req.target_lang.as_deref(), Some("zh-CN"));
    app.handle_app_event(AppEvent::FollowupChunk {
        job_id: *job_id,
        chunk: "Word answer".into(),
    });
    assert!(
        app.handle_app_event(AppEvent::FollowupDone { job_id: *job_id })
            .is_empty()
    );
    assert_eq!(app.translate_followup.turns[0].answer, "Translate answer");
    assert_eq!(app.translate_followup.input, "Translation draft");
    assert_eq!(app.word_followup.session.turns[0].answer, "Word answer");

    let actions = vocab_key(&mut app, KeyCode::Char('t'));
    let [
        Action::StartDistillTip {
            job_id,
            word_entry: Some(entry),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("missing word tip request");
    };
    assert_eq!(entry.id, "entry-1");
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: *job_id,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "different".into(),
                kind: TipKind::Note,
                title: String::new(),
                content: "Tip".into(),
            },
            vec![
                TipAttachTarget::CreateWithFallbackCard {
                    lemma: "different".into(),
                    source_lang: "en".into(),
                },
                TipAttachTarget::ExistingEntry {
                    entry_id: entry.id.clone(),
                    lemma: entry.lemma.clone(),
                    status: entry.status.clone(),
                    source_lang: entry.source_lang.clone(),
                    glosses: vec![],
                },
            ],
            "en".into(),
            false,
        )),
    });
    assert!(
        matches!(app.overlay.as_ref(), Some(Overlay::TipPreview(preview))
        if matches!(preview.as_ref(), TipPreviewState::Ready { selected_target: 1, .. }))
    );
    vocab_key(&mut app, KeyCode::Esc);
    vocab_key(&mut app, KeyCode::Esc);
    assert_eq!(app.view, View::Wordbook);
    assert_eq!(app.vocab.selected_detail.as_ref().unwrap().id, "entry-1");
    vocab_key(&mut app, KeyCode::Char('f'));
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(app.followup_session().turns[0].answer, "Word answer");
}

#[test]
fn review_retry_preserves_rating_and_refreshes_after_revision_conflict() {
    use crate::client::vocabd::{
        DueCard, DueReviewsResponse, RatingPreview, RatingPreviews, ReviewPhase,
    };
    let cli = Cli::parse_from(["konyac-tui", "--review"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    mark_vocabd_ready(&mut app);
    let preview = |rating| RatingPreview {
        rating,
        next_state: ReviewPhase::Learning,
        next_due_at: 0,
        interval_days: 0,
    };
    let due = DueCard {
        entry: word_entry(1),
        previews: RatingPreviews {
            again: preview(ReviewRating::Again),
            hard: preview(ReviewRating::Hard),
            good: preview(ReviewRating::Good),
            easy: preview(ReviewRating::Easy),
        },
    };
    app.handle_app_event(AppEvent::Vocab(Box::new(VocabResponse::Due(
        app.vocab.due_gen,
        Ok(DueReviewsResponse {
            as_of: 0,
            scheduler_policy_version: "fsrs5-v1".into(),
            items: vec![due],
            total_due: 1,
        }),
    ))));
    vocab_key(&mut app, KeyCode::Char(' '));
    let rate = vocab_key(&mut app, KeyCode::Char('3'));
    let [Action::Vocab(request)] = rate.as_slice() else {
        panic!("expected rating request")
    };
    let VocabRequest::Rate(first) = request.as_ref() else {
        panic!("expected rating payload")
    };
    assert_eq!(first.request.expected_revision, 7);
    assert_eq!(Uuid::parse_str(&first.key).unwrap().get_version_num(), 7);
    assert!(vocab_key(&mut app, KeyCode::Char('q')).is_empty());
    app.handle_app_event(AppEvent::Vocab(Box::new(VocabResponse::Rated(
        first.key.clone(),
        Err(VocabClientError::AmbiguousWrite("timed out".into())),
    ))));

    let retry = vocab_key(&mut app, KeyCode::Enter);
    let [Action::Vocab(request)] = retry.as_slice() else {
        panic!("expected retry request")
    };
    let VocabRequest::Rate(second) = request.as_ref() else {
        panic!("expected retry payload")
    };
    assert_eq!(first.key, second.key);
    assert_eq!(first.request, second.request);
    let actions = app.handle_app_event(AppEvent::Vocab(Box::new(VocabResponse::Rated(
        second.key.clone(),
        Err(VocabClientError::Conflict("stale revision".into())),
    ))));
    assert!(matches!(
        actions.as_slice(),
        [Action::RefreshMetadata { .. }]
    ));
    assert!(matches!(app.vocab.review, ReviewUiState::Empty));
}

#[test]
fn tab_and_shift_tab_cycle_primary_views_and_escape_stays_in_place() {
    let mut app = test_app(InitialCapture::default());
    app.mode = Mode::Normal;
    mark_vocabd_ready(&mut app);
    assert_eq!(app.view, View::Translate);
    assert!(!app.vocab.visited);

    let actions = vocab_key(&mut app, KeyCode::Tab);
    assert_eq!(app.view, View::Wordbook);
    assert!(app.vocab.visited);
    assert_eq!(actions.len(), 2);

    // Esc never jumps from Wordbook back to Translate.
    assert!(vocab_key(&mut app, KeyCode::Esc).is_empty());
    assert_eq!(app.view, View::Wordbook);

    assert!(vocab_key(&mut app, KeyCode::Tab).is_empty());
    assert_eq!(app.view, View::Review);

    // Esc never jumps from Review back to Translate.
    assert!(vocab_key(&mut app, KeyCode::Esc).is_empty());
    assert_eq!(app.view, View::Review);

    assert!(vocab_key(&mut app, KeyCode::Tab).is_empty());
    assert_eq!(app.view, View::Translate);

    // BackTab reverses the cycle: Translate -> Review -> Wordbook -> Translate.
    assert!(vocab_key(&mut app, KeyCode::BackTab).is_empty());
    assert_eq!(app.view, View::Review);
    assert!(vocab_key(&mut app, KeyCode::BackTab).is_empty());
    assert_eq!(app.view, View::Wordbook);
    assert!(vocab_key(&mut app, KeyCode::BackTab).is_empty());
    assert_eq!(app.view, View::Translate);

    // Standalone launch also cycles to Translate via Tab.
    let cli = Cli::parse_from(["konyac-tui", "--vocab"]);
    let mut standalone = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    assert_eq!(standalone.view, View::Wordbook);
    vocab_key(&mut standalone, KeyCode::Tab);
    assert_eq!(standalone.view, View::Review);
    vocab_key(&mut standalone, KeyCode::Tab);
    assert_eq!(standalone.view, View::Translate);

    // Switching tabs while a Review rating is submitting is blocked.
    standalone.view = View::Review;
    standalone.vocab.review = ReviewUiState::Submitting(crate::vocab::InFlight {
        key: "k".into(),
        request: crate::client::vocabd::SubmitReviewRequest {
            entry_id: "e".into(),
            expected_revision: 1,
            rating: ReviewRating::Good,
            as_of: None,
        },
    });
    vocab_key(&mut standalone, KeyCode::Tab);
    assert_eq!(standalone.view, View::Review);
    assert_eq!(
        standalone.active_toast().map(|t| t.text.as_str()),
        Some("Rating in progress — wait before switching")
    );
}

fn mark_vocabd_ready(app: &mut App) {
    let bundled = SchemaManifest::bundled();
    let etag = bundled.manifest_etag.clone();
    app.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: app.meta_gen,
        health: Ok(VocabdHealth {
            status: "ok".into(),
            version: "0.1.0".into(),
            api_version: 1,
            schema_manifest_etag: etag,
            due_count: 0,
            ..Default::default()
        }),
        schema: Some(Ok(SchemaManifest {
            from_daemon: true,
            ..bundled
        })),
    });
}

fn load_test_workbench(
    app: &mut App,
    job_id: u64,
    snapshot_id: u64,
    has_more: bool,
    fixtures: Vec<VocabCardOutput>,
) {
    let items = fixtures
        .iter()
        .map(|card| WorkbenchCandidateItem {
            lemma: card.lemma.clone(),
            gloss: card.gloss.clone(),
            kind: card.kind.clone(),
            cefr: app.config.cefr_level,
        })
        .collect();
    let actions = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id,
        snapshot_id,
        result: Ok(WorkbenchIndexOutput {
            source_lang: "en".into(),
            has_more,
            items,
            skipped_invalid: 0,
        }),
    });
    if let [
        Action::MatchWorkbenchRows {
            match_gen, rows, ..
        },
    ] = actions.as_slice()
    {
        app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
            snapshot_id,
            match_gen: *match_gen,
            results: rows.iter().map(|(row_id, _)| (*row_id, Ok(None))).collect(),
        });
    }
    for card in fixtures {
        let row_id = app
            .workbench_cache
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|row| row.lemma == card.lemma)
            .unwrap()
            .row_id;
        let action = app.fetch_workbench_card(row_id);
        let row = app
            .workbench_cache
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .find(|row| row.row_id == row_id)
            .unwrap();
        if let CardLoadState::Loading { job_id } = row.card_state {
            app.handle_app_event(AppEvent::WorkbenchCardLoaded {
                job_id,
                snapshot_id,
                row_id,
                result: Ok(ParsedCardResult {
                    card,
                    matched_sense_id: None,
                }),
            });
        } else {
            assert!(action.is_none());
        }
    }
}

#[test]
fn streamed_markdown_preserves_fences_and_materializes_snapshots_on_demand() {
    let mut app = test_app(InitialCapture {
        text: "source with code".into(),
        ..Default::default()
    });
    app.trigger_translation();
    let job_id = app.active_translate_job().unwrap();
    let mut md_cache = crate::markdown::IncrementalMarkdownCache::default();
    for chunk in ["Heading\n``", "`rust\n*literal*", "\n```\n**tail**"] {
        app.handle_app_event(AppEvent::TranslateChunk {
            job_id,
            chunk: chunk.into(),
        });
        let reference = crate::markdown::render_markdown(
            &app.translation_text,
            32,
            ratatui::style::Color::Cyan,
        );
        assert_eq!(
            md_cache.update_and_render(&app.translation_text, 32, ratatui::style::Color::Cyan),
            &reference
        );
        assert!(
            app.latest_snapshot
                .as_ref()
                .unwrap()
                .translation_text
                .is_empty()
        );
    }

    app.open_vocab_workbench();
    let opened = app.translation_text.clone();
    assert_eq!(
        app.workbench_cache
            .as_ref()
            .unwrap()
            .snapshot
            .translation_text,
        opened
    );
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id,
        chunk: " plus more".into(),
    });
    assert_eq!(
        app.latest_snapshot.as_ref().unwrap().translation_text,
        opened
    );
    app.cancel_active_translation();
    assert_eq!(
        app.latest_snapshot.as_ref().unwrap().translation_text,
        app.translation_text
    );
    assert_eq!(
        app.workbench_cache
            .as_ref()
            .unwrap()
            .snapshot
            .translation_text,
        app.translation_text
    );
}

#[test]
fn startup_history_replays_optimistic_upserts_with_disk_dedup() {
    let mut app = test_app(InitialCapture::default());
    let old = HistoryEntry {
        id: "old".into(),
        timestamp_secs: 1,
        source_text: "same source".into(),
        translation_text: "old output".into(),
        target_lang: "zh-CN".into(),
        model: None,
        followup_turns: Vec::new(),
        translation_complete: true,
    };
    let mut new = old.clone();
    new.id = "new".into();
    new.timestamp_secs = 2;
    new.translation_text = "new output".into();
    let max_entries = app.config.history_max_entries;
    app.pending_history_ops.push_back(PendingHistoryOp::Upsert {
        seq: 1,
        entry: new.clone(),
        max_entries,
    });
    app.upsert_history_in_memory(new.clone());
    app.handle_app_event(AppEvent::HistoryLoaded {
        result: Ok(vec![old.clone()]),
    });

    use crate::history::{HistoryMutation, apply_history_mutations};
    let dir = tempfile::tempdir().unwrap();
    let disk = apply_history_mutations(
        &dir.path().join("history.jsonl"),
        &[
            HistoryMutation::Upsert(old),
            HistoryMutation::Upsert(new.clone()),
        ],
        max_entries,
    )
    .unwrap();
    assert_eq!(disk, vec![new]);
    assert_eq!(app.history, disk);
    app.handle_app_event(AppEvent::HistorySynced {
        seq: 1,
        entries: disk,
    });
    assert!(app.pending_history_ops.is_empty());
}

#[test]
fn deferred_card_actions_share_context_and_use_indexed_rows() {
    let mut app = test_app(InitialCapture {
        text: "sample context".into(),
        ..Default::default()
    });
    app.open_vocab_workbench();
    let workbench = app.workbench_cache.as_mut().unwrap();
    let snapshot_id = workbench.snapshot.id;
    for (row_id, lemma) in [(10, "sample"), (30, "context")] {
        workbench.push_row(WorkbenchRow {
            row_id,
            lemma: lemma.into(),
            preview_gloss: "gloss".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::B2,
            card_state: CardLoadState::Idle,
            stored_card: None,
            matched_sense_id: None,
            existing_senses: Vec::new(),
            source_lang: "en".into(),
            selected: false,
            match_gen: None,
            match_state: MatchLookupState::New,
            save_state: RowSaveState::Idle,
        });
    }
    assert_eq!(workbench.row_indices, HashMap::from([(10, 0), (30, 1)]));
    let Some(Action::FetchWorkbenchCard { context: first, .. }) = app.fetch_workbench_card(10)
    else {
        panic!("expected a card load");
    };
    let Some(Action::FetchWorkbenchCard {
        context: second,
        job_id,
        ..
    }) = app.fetch_workbench_card(30)
    else {
        panic!("expected another card load");
    };
    assert!(Arc::ptr_eq(&first, &second));
    let rev_before = app.workbench_rev;
    app.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id,
        snapshot_id,
        row_id: 30,
        result: Ok(ParsedCardResult {
            card: sample_wb_card("context", "gloss"),
            matched_sense_id: None,
        }),
    });
    assert_eq!(app.workbench_rev, rev_before);
    assert!(matches!(
        app.workbench_cache
            .as_ref()
            .unwrap()
            .row_by_id(30)
            .unwrap()
            .card_state,
        CardLoadState::Ready(_)
    ));
}

#[test]
fn overlay_switch_prunes_foreground_toast_and_global_completion_survives_close() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.source_text = "Some text".into();
    app.open_vocab_workbench();
    app.set_toast(ToastKind::Warning, "Workbench warning");
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::ManualPhrase { .. })));
    assert!(app.toast.is_none());

    app.handle_app_event(AppEvent::ClipboardWritten {
        op_id: 1,
        quit_after: false,
        result: Ok(()),
    });
    assert_eq!(app.active_toast().unwrap().scope, ToastScope::Global);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.overlay.is_none());
    assert_eq!(app.active_toast().unwrap().scope, ToastScope::Global);
}

#[test]
fn local_untranslatable_input_cancels_active_jobs() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.source_text = "a sentence".into();
    let translation = app.trigger_translation();
    let [Action::StartTranslate { job_id, .. }] = translation.as_slice() else {
        panic!("expected translation to start");
    };
    let translate_job = *job_id;
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: translate_job,
        chunk: "partial".into(),
    });
    let workbench = app.open_vocab_workbench();
    let [Action::StartWorkbenchIndex { job_id, .. }] = workbench.as_slice() else {
        panic!("expected workbench extraction to start");
    };
    let workbench_job = *job_id;
    app.overlay = None;
    let followup_job = app.alloc_job_id();
    app.translate_followup.active_job = Some(followup_job);
    app.translate_followup.base_translation = Some("previous".into());
    app.source_text = "$±☀".into();
    app.mutate_source();
    app.set_mode(Mode::Insert);

    assert!(matches!(
        app.trigger_translation().as_slice(),
        [Action::CancelJob(t), Action::CancelJob(w), Action::CancelJob(f)]
            if (*t, *w, *f) == (translate_job, workbench_job, followup_job)
    ));
    let rejected = app.translation_stream.clone();
    assert!(matches!(rejected, StreamState::Untranslatable(_)));
    assert_eq!(app.translated_source, app.source_text);
    assert_eq!(app.translated_source_gen, app.source_gen);
    assert_eq!(app.translated_target_lang, app.effective_target_lang());
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.translation_text.is_empty());
    assert!(app.latest_snapshot.is_none());
    assert!(app.translate_followup.base_translation.is_none());
    assert!(app.translate_followup.active_job.is_none());
    assert!(
        app.handle_app_event(AppEvent::TranslateUntranslatable {
            job_id: translate_job,
            message: "stale response".into(),
        })
        .is_empty()
    );
    assert_eq!(app.translation_stream, rejected);
}

#[test]
fn inline_spinner_ticks_without_a_topbar_spinner() {
    let mut app = test_app(InitialCapture::default());
    assert!(!app.has_active_spinner());
    assert!(!app.has_topbar_spinner());

    app.translation_stream = StreamState::Streaming { job_id: 1 };
    assert!(app.has_active_spinner());
    assert!(!app.has_topbar_spinner());

    app.translate_followup.active_job = Some(2);
    assert!(app.has_active_spinner());
    assert!(!app.has_topbar_spinner());
    app.translate_followup.active_job = None;

    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Loading {
        preview_id: 1,
        job_id: 3,
        expression: "offer".into(),
        target_lang: "zh-CN".into(),
        manifest: SchemaManifest::bundled(),
    })));
    assert!(app.has_active_spinner());
    assert!(!app.has_topbar_spinner());
}

#[test]
fn index_retains_covered_entries_and_defers_save_until_new_sense_is_ready() {
    use crate::client::vocabd::EntrySenseDetail;

    let mut app = test_app(InitialCapture {
        text: "ephemeral turn down".into(),
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    app.set_mode(Mode::Normal);
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    let start = app.handle_key(key('v'));
    let [
        Action::StartWorkbenchIndex {
            job_id,
            snapshot_id,
            ..
        },
    ] = start.as_slice()
    else {
        panic!("{start:?}")
    };
    let snapshot_id = *snapshot_id;
    let actions = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: *job_id,
        snapshot_id,
        result: Ok(WorkbenchIndexOutput {
            source_lang: "en".into(),
            has_more: false,
            skipped_invalid: 0,
            items: [("ephemeral", "短暂"), ("turn down", "调低")]
                .into_iter()
                .map(|(lemma, gloss)| WorkbenchCandidateItem {
                    lemma: lemma.into(),
                    gloss: gloss.into(),
                    kind: EntryKind::Word,
                    cefr: CefrLevel::B2,
                })
                .collect(),
        }),
    });
    let [
        Action::MatchWorkbenchRows {
            match_gen, rows, ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert!(app.handle_key(key(' ')).is_empty());
    let entry = |lemma: &str, status: &str, gloss: &str| EntryDetail {
        id: format!("entry-{lemma}"),
        lemma: lemma.into(),
        status: status.into(),
        phonetic: Some("IPA".into()),
        forms: vec!["stored form".into()],
        senses: vec![
            EntrySenseDetail {
                gloss: gloss.into(),
                definition: "stored definition".into(),
                ..Default::default()
            },
            EntrySenseDetail {
                gloss: "another sense".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let actions = app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
        snapshot_id,
        match_gen: *match_gen,
        results: vec![
            (
                rows[0].0,
                Ok(Some(entry("ephemeral", "mastered", "转瞬即逝；短暂"))),
            ),
            (rows[1].0, Ok(Some(entry("turn down", "learning", "拒绝")))),
        ],
    });
    let [
        Action::FetchWorkbenchCard {
            job_id,
            row_id,
            new_lemma: false,
            existing_senses,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    assert_eq!(existing_senses[0].2, "拒绝");
    let covered = &app.workbench_cache.as_ref().unwrap().rows[0];
    assert!(matches!(
        covered.match_state,
        MatchLookupState::Covered { .. }
    ));
    assert!(!covered.selected);
    assert!(matches!(&covered.card_state, CardLoadState::Ready(card)
        if card.definition == "stored definition" && card.extra_senses.len() == 1
            && card.phonetic == "IPA" && card.forms == ["stored form"]));
    assert!(app.handle_key(key(' ')).is_empty());
    assert!(!app.workbench_cache.as_ref().unwrap().rows[0].selected);
    assert!(app.handle_key(key('m')).is_empty());
    assert!(!app.has_pending_save());
    app.handle_key(key('j'));
    assert!(app.handle_key(key('m')).is_empty());
    assert!(app.has_pending_save());
    let actions = app.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: *job_id,
        snapshot_id,
        row_id: *row_id,
        result: Ok(ParsedCardResult {
            card: sample_wb_card("turn down", "调低"),
            matched_sense_id: None,
        }),
    });
    assert!(
        matches!(actions.as_slice(), [Action::SaveWorkbenchRow { req, .. }]
        if req.attach_to_sense_id.is_none() && req.status == "mastered"
            && req.sense.as_ref().is_some_and(|sense| sense.gloss == "调低")
            && req.extra_senses.is_empty())
    );
    assert!(app.pending_save_after_load.is_empty());
}

#[test]
fn changing_cefr_from_palette_invalidates_the_index_and_preserves_base_scope() {
    let mut app = test_app(InitialCapture {
        text: "ephemeral".into(),
        ..Default::default()
    });
    app.set_mode(Mode::Normal);
    app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    app.open_command_palette();
    let Some(Overlay::CommandPalette(palette)) = &mut app.overlay else {
        panic!()
    };
    palette.cursor = 3;
    assert_eq!(app.base_scope(), Scope::TranslateNormal);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(matches!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .as_slice(),
        [Action::CancelJob(_)]
    ));
    assert_eq!(app.config.cefr_level, CefrLevel::C1);
    assert!(app.workbench_cache.is_none());
    assert!(matches!(
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
            .as_slice(),
        [Action::StartWorkbenchIndex {
            cefr: CefrLevel::C1,
            ..
        }]
    ));
}

#[test]
fn bracketed_paste_never_submits_or_opens_cards() {
    let mut app = test_app(InitialCapture::default());
    assert_eq!(app.mode, Mode::Insert);
    let actions = app.handle_paste("hello\n123".into());
    assert!(actions.is_empty());
    assert_eq!(app.source_text, "hello\n123");
    assert!(app.overlay.is_none());

    app.set_mode(Mode::Normal);
    app.translated_source = app.source_text.clone();
    app.translated_source_gen = app.source_gen;
    let actions2 = app.handle_paste("v".into());
    assert!(actions2.is_empty());
    assert!(app.overlay.is_none());
}

fn age_history_clear_arm(app: &mut App) {
    let Some(Overlay::History(hist)) = &mut app.overlay else {
        panic!("expected History");
    };
    assert!(hist.confirm_clear && hist.clear_armed_at.is_some());
    hist.clear_armed_at = Some(Instant::now() - Duration::from_millis(250));
}

#[test]
fn back_and_quit_respect_view_and_overlay_layers_in_popup() {
    let mut app = test_app(InitialCapture {
        popup_mode: true,
        ..Default::default()
    });
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.handle_key(q).is_empty());
    assert_eq!(app.source_text, "q");
    assert!(app.handle_key(esc).is_empty());
    assert!(app.handle_key(esc).is_empty());
    assert!(matches!(app.handle_key(q).as_slice(), [Action::Quit]));

    app.view = View::Followup;
    assert!(matches!(app.handle_key(q).as_slice(), [Action::Quit]));
    app.translate_followup.active_job = Some(21);
    assert!(matches!(
        app.handle_key(esc).as_slice(),
        [Action::CancelJob(21)]
    ));
    assert_eq!(app.view, View::Followup);
    assert!(app.handle_key(esc).is_empty());
    assert_eq!(app.view, View::Translate);

    app.overlay = Some(Overlay::Help { scroll: 0 });
    assert!(app.handle_key(q).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::Help { .. })));
    assert!(app.handle_key(esc).is_empty());
    assert!(app.overlay.is_none());

    for (root_cursor, screen) in [
        (0, PaletteScreen::ServiceModel),
        (1, PaletteScreen::TargetLang),
        (2, PaletteScreen::Thinking),
        (3, PaletteScreen::CefrLevel),
    ] {
        app.open_command_palette();
        let Some(Overlay::CommandPalette(pal)) = &mut app.overlay else {
            panic!()
        };
        pal.cursor = root_cursor;
        assert!(app.handle_key(q).is_empty());
        assert!(
            matches!(&app.overlay, Some(Overlay::CommandPalette(pal)) if pal.cursor == root_cursor)
        );
        app.handle_key(enter);
        assert!(app.handle_key(q).is_empty());
        let Some(Overlay::CommandPalette(pal)) = &app.overlay else {
            panic!()
        };
        assert_eq!(pal.screen, screen);
        assert_eq!(
            pal.custom_lang,
            if screen == PaletteScreen::TargetLang {
                "q"
            } else {
                ""
            }
        );
        assert!(app.handle_key(esc).is_empty());
        assert!(matches!(&app.overlay, Some(Overlay::CommandPalette(pal))
            if pal.screen == PaletteScreen::Root && pal.cursor == root_cursor && pal.custom_lang.is_empty()));
        assert!(app.handle_key(esc).is_empty());
        assert!(app.overlay.is_none());
    }
}

#[test]
fn history_clear_requires_a_fresh_press_after_cooldown_and_back_disarms() {
    let mut app = test_app(InitialCapture::default());
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let clear = key(KeyCode::Char('D'));
    let repeated_clear = KeyEvent::new_with_kind(clear.code, clear.modifiers, KeyEventKind::Repeat);
    app.set_initial_history(vec![HistoryEntry {
        id: "history".into(),
        timestamp_secs: 0,
        source_text: "hello".into(),
        translation_text: "hola".into(),
        target_lang: "es".into(),
        model: None,
        followup_turns: Vec::new(),
        translation_complete: true,
    }]);
    app.open_history_overlay();
    assert!(app.handle_key(key(KeyCode::Char('q'))).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::History(_))));
    assert!(app.handle_key(clear).is_empty());
    assert!(app.handle_key(clear).is_empty());
    assert!(app.handle_key(key(KeyCode::Esc)).is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::History(hist))
        if !hist.confirm_clear && hist.clear_armed_at.is_none()));
    assert!(app.handle_key(key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());

    app.open_history_overlay();
    assert!(app.handle_key(clear).is_empty());
    age_history_clear_arm(&mut app);
    assert!(app.handle_key(repeated_clear).is_empty());
    assert!(matches!(
        app.handle_key(clear).as_slice(),
        [Action::ClearHistory { .. }]
    ));
    assert!(matches!(&app.overlay, Some(Overlay::History(hist))
        if !hist.confirm_clear && hist.clear_armed_at.is_none()));
}

#[test]
fn entry_shortcuts_ignore_repeats_and_do_not_type_into_new_fields() {
    let mut app = test_app(InitialCapture {
        auto_translate: true,
        ..Default::default()
    });
    let key = |ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE);
    let repeat =
        |ch| KeyEvent::new_with_kind(KeyCode::Char(ch), KeyModifiers::NONE, KeyEventKind::Repeat);
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    app.translation_text = "hello".into();

    for ch in ['a', 'f', 'i', ':'] {
        assert!(app.handle_key(repeat(ch)).is_empty());
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.view, View::Translate);
        assert!(app.overlay.is_none());
    }
    app.handle_key(key('a'));
    app.handle_key(repeat('a'));
    app.handle_key(key('q'));
    assert!(matches!(&app.overlay, Some(Overlay::ManualPhrase { input, .. }) if input == "q"));
    app.handle_key(esc);
    app.handle_key(key('i'));
    app.handle_key(repeat('i'));
    assert!(app.source_text.is_empty());
    app.handle_key(esc);
    app.handle_key(key('f'));
    app.handle_key(repeat('f'));
    assert_eq!(app.view, View::Followup);
    assert_eq!(app.mode, Mode::Insert);
    assert!(app.translate_followup.input.is_empty());
    app.handle_key(esc);
    for ch in ['i', ':'] {
        app.handle_key(repeat(ch));
        assert_eq!(app.mode, Mode::Normal);
        assert!(app.overlay.is_none());
    }
    app.handle_key(key('i'));
    app.handle_key(repeat('i'));
    assert!(app.translate_followup.input.is_empty());

    let mut app = test_app(InitialCapture {
        text: "hello".into(),
        ..Default::default()
    });
    app.open_vocab_workbench();
    assert!(matches!(app.overlay, Some(Overlay::VocabWorkbench)));
    app.handle_key(key('a'));
    app.handle_key(repeat('a'));
    assert!(matches!(&app.overlay, Some(Overlay::ManualPhrase { input, .. }) if input.is_empty()));

    app.handle_key(esc);
    app.open_history_overlay();
    app.handle_key(key('/'));
    app.handle_key(repeat('/'));
    assert!(matches!(&app.overlay, Some(Overlay::History(hist))
        if hist.filter_active && hist.filter.is_empty()));
}

#[test]
fn history_and_target_language_edit_whole_graphemes() {
    let mut app = test_app(InitialCapture::default());
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    app.open_history_overlay();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('q')));
    app.handle_paste("e\u{301}".into());
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(KeyEvent::new_with_kind(
        KeyCode::Enter,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    ));
    assert!(
        matches!(&app.overlay, Some(Overlay::History(hist)) if hist.filter_active && hist.filter == "q")
    );
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(&app.overlay, Some(Overlay::History(hist)) if !hist.filter_active));

    app.open_command_palette();
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('q')));
    app.handle_paste("👩‍💻".into());
    app.handle_key(key(KeyCode::Backspace));
    assert!(matches!(&app.overlay, Some(Overlay::CommandPalette(pal)) if pal.custom_lang == "q"));
}

#[test]
fn modal_inputs_edit_at_grapheme_boundaries() {
    let mut app = test_app(InitialCapture::default());
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    for overlay in [
        Overlay::ManualPhrase {
            input: String::new(),
            cursor: 0,
        },
        Overlay::History(HistoryOverlayState {
            filter_active: true,
            ..Default::default()
        }),
        Overlay::CommandPalette(CommandPaletteState {
            screen: PaletteScreen::TargetLang,
            root_cursor: 0,
            cursor: 0,
            custom_lang: String::new(),
            custom_lang_cursor: 0,
        }),
    ] {
        app.overlay = Some(overlay);
        app.handle_text_input("猫🐈".into());
        app.handle_key(ctrl('a'));
        app.handle_key(key(KeyCode::Right));
        app.handle_paste("👩‍💻".into());
        app.handle_key(ctrl('e'));
        app.handle_key(key(KeyCode::Left));
        app.handle_key(key(KeyCode::Backspace));
        app.handle_text_input("e\u{301}".into());
        app.handle_key(key(KeyCode::Delete));
        let (value, cursor) = match app.overlay.as_ref().unwrap() {
            Overlay::ManualPhrase { input, cursor } => (input, cursor),
            Overlay::History(hist) => (&hist.filter, &hist.filter_cursor),
            Overlay::CommandPalette(pal) => (&pal.custom_lang, &pal.custom_lang_cursor),
            _ => unreachable!(),
        };
        assert_eq!(value, "猫e\u{301}");
        assert_eq!(*cursor, 2);
    }
}

#[test]
fn history_back_clears_applied_filter_before_closing() {
    let mut app = test_app(InitialCapture::default());
    app.open_history_overlay();
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_text_input("word".into());
    app.handle_key(key(KeyCode::Esc));
    let Some(Overlay::History(hist)) = &mut app.overlay else {
        panic!()
    };
    assert!(!hist.filter_active);
    assert_eq!(hist.filter, "word");
    hist.cursor = 2;
    hist.scroll = 1;
    hist.preview_scroll = 3;
    app.handle_key(key(KeyCode::Esc));
    let Some(Overlay::History(hist)) = &app.overlay else {
        panic!()
    };
    assert!(hist.filter.is_empty());
    assert_eq!(
        (
            hist.filter_cursor,
            hist.cursor,
            hist.scroll,
            hist.preview_scroll
        ),
        (0, 0, 0, 0)
    );
    app.handle_key(key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn esc_never_quits_and_discards_late_preview_result() {
    let mut app = test_app(InitialCapture {
        text: "turn down".into(),
        auto_translate: true,
        ..Default::default()
    });
    app.translated_source = "turn down".into();
    app.translated_source_gen = app.source_gen;
    app.translation_text = "拒绝".into();
    app.translation_stream = StreamState::Done;

    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::ManualPhrase { .. })));
    let _ = app.handle_paste("turn down".into());
    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let job_id = match actions.as_slice() {
        [Action::StartCardPreview { job_id, .. }] => *job_id,
        other => panic!("unexpected actions: {other:?}"),
    };
    assert!(matches!(app.overlay, Some(Overlay::CardPreview(_))));

    let esc_actions = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(esc_actions.as_slice(), [Action::CancelJob(id)] if *id == job_id));
    assert!(app.overlay.is_none());

    let late_card = VocabCardOutput {
        extra_senses: Vec::new(),
        lemma: "turn down".into(),
        kind: EntryKind::PhrasalVerb,
        phonetic: "".into(),
        pos: "phr. v.".into(),
        gloss: "拒绝".into(),
        definition: "to reject".into(),
        usage_note: "".into(),
        collocations: vec![],
        examples: vec![],
        forms: vec![],
    };
    app.handle_app_event(AppEvent::CardPreviewLoaded {
        job_id,
        result: Ok(CardPreviewResult {
            parsed: ParsedCardResult {
                card: late_card,
                matched_sense_id: None,
            },
            matches: vec![],
            existing_senses: Vec::new(),
            source_lang: "en".into(),
        }),
    });
    assert!(app.overlay.is_none());

    let esc_idle = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(esc_idle.is_empty());
}

#[test]
fn in_flight_save_after_esc_does_not_close_newer_preview() {
    let mut app = test_app(InitialCapture {
        text: "turn down".into(),
        auto_translate: true,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    let mut manifest = SchemaManifest::bundled();
    manifest.from_daemon = true;

    let p1 = app.alloc_preview_id();
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: p1,
        expression: "turn down".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest.clone(),
        card: VocabCardOutput {
            extra_senses: Vec::new(),
            lemma: "turn down".into(),
            kind: EntryKind::PhrasalVerb,
            phonetic: "".into(),
            pos: "phr. v.".into(),
            gloss: "拒绝".into(),
            definition: "to refuse".into(),
            usage_note: "".into(),
            collocations: vec![],
            examples: vec![],
            forms: vec![],
        },
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));

    let actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let save_job = match actions.as_slice() {
        [Action::SaveEntry { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };

    // User presses Esc during in-flight save -> MUST stay open with warning toast
    let esc_saving = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(esc_saving.is_empty());
    assert_eq!(app.overlay.as_ref().and_then(Overlay::preview_id), Some(p1));
    assert!(
        app.active_toast()
            .unwrap()
            .text
            .contains("Save in progress")
    );

    // Save 1 finishes -> closes p1 and clears pending_save
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: save_job,
        result: Ok(SavedEntryResponse {
            id: "1".into(),
            revision: 1,
            lemma: "turn down".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert!(app.overlay.is_none());
    assert!(app.pending_save.is_none());

    // Defense-in-depth: if a newer preview p2 is open and a stale EntrySaved(save_job) arrives, p2 stays open
    let p2 = app.alloc_preview_id();
    let sheet_job2 = app.alloc_job_id();
    app.active_sheet_job = Some(sheet_job2);
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Loading {
        preview_id: p2,
        job_id: sheet_job2,
        expression: "put up with".into(),
        target_lang: "zh-CN".into(),
        manifest,
    })));
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: save_job,
        result: Ok(SavedEntryResponse {
            id: "1".into(),
            revision: 1,
            lemma: "turn down".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert_eq!(app.overlay.as_ref().and_then(Overlay::preview_id), Some(p2));
}

#[test]
fn failed_save_retry_freezes_key_and_payload_even_if_m_pressed() {
    let mut app = test_app(InitialCapture {
        text: "turn down".into(),
        auto_translate: true,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    let mut manifest = SchemaManifest::bundled();
    manifest.from_daemon = true;

    let p1 = app.alloc_preview_id();
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: p1,
        expression: "turn down".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest,
        card: VocabCardOutput {
            extra_senses: Vec::new(),
            lemma: "turn down".into(),
            kind: EntryKind::PhrasalVerb,
            phonetic: "".into(),
            pos: "phr. v.".into(),
            gloss: "拒绝".into(),
            definition: "to refuse".into(),
            usage_note: "".into(),
            collocations: vec![],
            examples: vec![],
            forms: vec![],
        },
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));

    let a1 = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let (job1, key1, req1) = match a1.as_slice() {
        [
            Action::SaveEntry {
                job_id,
                idempotency_key,
                req,
            },
        ] => (*job_id, idempotency_key.clone(), req.clone()),
        other => panic!("expected SaveEntry, got {other:?}"),
    };

    app.handle_app_event(AppEvent::EntrySaved {
        job_id: job1,
        result: Err(VocabClientError::AmbiguousWrite("broken pipe".into())),
    });

    // Pressing 'm' on retry MUST replay exact frozen request (`status: "learning"`) and UUID!
    let a2 = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    let (key2, req2) = match a2.as_slice() {
        [
            Action::SaveEntry {
                idempotency_key,
                req,
                ..
            },
        ] => (idempotency_key.clone(), req.clone()),
        other => panic!("expected retry SaveEntry, got {other:?}"),
    };
    assert_eq!(key1, key2);
    assert_eq!(req1, req2);
}

#[test]
fn empty_source_disables_vocab_extraction_and_guides_to_a() {
    let mut app = test_app(InitialCapture::default());
    app.set_mode(Mode::Normal);
    app.translated_source.clear();
    app.translation_text = "译文".into();
    app.latest_snapshot = Some(TranslationSnapshot {
        id: 1,
        source_text: String::new(),
        translation_text: "译文".into(),
        target_lang: "zh-CN".into(),
        is_partial: false,
        is_complete: true,
    });

    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(actions.is_empty());
    assert!(app.active_toast().unwrap().text.contains("'a'"));
}

#[test]
fn editing_source_marks_workbench_stale() {
    let mut app = test_app(InitialCapture {
        text: "turn down".into(),
        auto_translate: true,
        ..Default::default()
    });
    let _ = app.start_initial_translation_if_needed();
    app.translation_text = "拒绝".into();
    app.translation_stream = StreamState::Done;

    let open_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(matches!(
        open_acts.as_slice(),
        [Action::StartWorkbenchIndex { .. }]
    ));
    assert!(!app.is_workbench_stale());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
    assert!(app.is_workbench_stale());
}

#[test]
fn copy_and_quit_waits_for_clipboard_write_success() {
    let mut app = test_app(InitialCapture::default());
    app.set_mode(Mode::Normal);
    app.translation_text = "你好".into();

    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE));
    let op1 = match actions.as_slice() {
        [
            Action::WriteClipboard {
                op_id,
                quit_after: true,
                ..
            },
        ] => *op_id,
        other => panic!("unexpected: {other:?}"),
    };

    let failed = app.handle_app_event(AppEvent::ClipboardWritten {
        op_id: op1,
        quit_after: true,
        result: Err("clipboard command timed out".into()),
    });
    assert!(failed.is_empty());

    // Y -> Esc -> Y: late completion of first copy MUST NOT quit!
    let a_y1 = app.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE));
    let op_y1 = match a_y1.as_slice() {
        [
            Action::WriteClipboard {
                op_id,
                quit_after: true,
                ..
            },
        ] => *op_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let a_y2 = app.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE));
    let op_y2 = match a_y2.as_slice() {
        [
            Action::WriteClipboard {
                op_id,
                quit_after: true,
                ..
            },
        ] => *op_id,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(op_y1, op_y2);

    let stale_ok = app.handle_app_event(AppEvent::ClipboardWritten {
        op_id: op_y1,
        quit_after: true,
        result: Ok(()),
    });
    assert!(stale_ok.is_empty());

    let ok = app.handle_app_event(AppEvent::ClipboardWritten {
        op_id: op_y2,
        quit_after: true,
        result: Ok(()),
    });
    assert!(matches!(ok.as_slice(), [Action::Quit]));

    // With --output-file set, stale Y MUST NOT commit output, while winning Y emits WriteOutputAndQuit
    let out_cli = Cli::parse_from(["konyac-tui", "--output-file", "/tmp/konyac-test-out.txt"]);
    let mut out_app = App::new(&out_cli, TuiConfig::default(), InitialCapture::default());
    out_app.set_mode(Mode::Normal);
    out_app.translation_text = "旧译文".into();
    let out_op1 = match out_app
        .handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::WriteClipboard {
                op_id,
                quit_after: true,
                ..
            },
        ] => *op_id,
        other => panic!("unexpected: {other:?}"),
    };
    out_app.translation_text = "新译文".into();
    let out_op2 = match out_app
        .handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::WriteClipboard {
                op_id,
                quit_after: true,
                ..
            },
        ] => *op_id,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(
        out_app
            .handle_app_event(AppEvent::ClipboardWritten {
                op_id: out_op1,
                quit_after: true,
                result: Ok(()),
            })
            .is_empty()
    );
    assert!(matches!(
        out_app.handle_app_event(AppEvent::ClipboardWritten {
            op_id: out_op2,
            quit_after: true,
            result: Ok(()),
        }).as_slice(),
        [Action::WriteOutputAndQuit { path, text }] if path == std::path::Path::new("/tmp/konyac-test-out.txt") && text == "新译文"
    ));
}

#[test]
fn combining_char_cursor_and_super_modifier_and_stale_refresh() {
    let mut app = test_app(InitialCapture::default());
    assert_eq!(app.mode, Mode::Insert);

    // Typing 'e' then combining acute accent stays on 1 grapheme so Backspace deletes cleanly
    app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    assert_eq!(app.source_cursor, 1);
    app.handle_key(KeyEvent::new(KeyCode::Char('\u{0301}'), KeyModifiers::NONE));
    assert_eq!(app.source_text, "e\u{0301}");
    assert_eq!(app.source_cursor, 1);
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.source_text, "");
    assert_eq!(app.source_cursor, 0);

    // Super+q never inserts 'q' in Insert and never quits in Normal
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SUPER));
    assert_eq!(app.source_text, "");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Normal);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::SUPER))
            .is_empty()
    );

    // Refresh invalidates vocabd_writable immediately and ignores stale meta_gen snapshots
    mark_vocabd_ready(&mut app);
    assert!(app.vocabd_writable);
    let next_gen = app.begin_metadata_refresh();
    assert_eq!(next_gen, 2);
    assert!(!app.vocabd_writable);

    let bundled = SchemaManifest::bundled();
    app.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: 1, // stale generation!
        health: Ok(VocabdHealth {
            status: "ok".into(),
            version: "0.1.0".into(),
            api_version: 1,
            schema_manifest_etag: bundled.manifest_etag.clone(),
            due_count: 0,
            ..Default::default()
        }),
        schema: Some(Ok(SchemaManifest {
            from_daemon: true,
            ..bundled.clone()
        })),
    });
    assert!(!app.vocabd_writable);
}

#[test]
fn round3_regressions_target_snapshot_homograph_and_extract_esc() {
    // 1. Target language change does not relabel or mis-save existing translation
    let mut app = test_app(InitialCapture {
        text: "hello world".into(),
        auto_translate: true,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    let init = app.start_initial_translation_if_needed();
    assert_eq!(init.len(), 1);
    app.translation_text = "你好世界".into();
    app.translation_stream = StreamState::Done;
    app.explicit_target_lang = Some("fr".into());
    let a_card = app.start_card_preview("unrelated".into());
    match a_card.as_slice() {
        [Action::StartCardPreview { target_lang, .. }] => {
            assert_eq!(target_lang, "zh-CN");
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 2. Saving a manual phrase includes the generated sense
    let mut manifest = SchemaManifest::bundled();
    manifest.from_daemon = true;
    let pid = app.alloc_preview_id();
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: pid,
        expression: "unrelated".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest.clone(),
        card: VocabCardOutput {
            extra_senses: Vec::new(),
            lemma: "unrelated".into(),
            kind: EntryKind::Word,
            phonetic: "".into(),
            pos: "adj.".into(),
            gloss: "无关的".into(),
            definition: "not connected".into(),
            usage_note: "".into(),
            collocations: vec![],
            examples: vec![],
            forms: vec![],
        },
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));
    let save_actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match save_actions.as_slice() {
        [Action::SaveEntry { req, .. }] => assert_eq!(req.sense.as_ref().unwrap().gloss, "无关的"),
        other => panic!("unexpected: {other:?}"),
    }
    app.pending_save = None;
    app.active_sheet_job = None;
    app.overlay = None;

    // 3. TextInput ('q', '中文') never triggers shortcuts in Normal, inserts all chars in Insert
    assert!(app.handle_text_input("q".into()).is_empty());
    app.set_mode(Mode::Insert);
    let _ = app.handle_text_input("中文".into());
    assert!(app.source_text.ends_with("中文"));
    app.set_mode(Mode::Normal);

    // 4. Streaming empty output blocks 'v'; once ready 'v' opens VocabWorkbench and Esc cancels initial load
    app.source_gen = app.translated_source_gen;
    app.translation_text.clear();
    let t_job = app.alloc_job_id();
    app.translation_stream = StreamState::Streaming { job_id: t_job };
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
            .is_empty()
    );
    app.translation_text = "你好世界中文".into();
    app.translation_stream = StreamState::Done;
    let wb_actions = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let wb_job = match wb_actions.as_slice() {
        [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(matches!(app.overlay, Some(Overlay::VocabWorkbench)));
    let esc_wb = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(esc_wb.as_slice(), [Action::CancelJob(id)] if *id == wb_job));
    assert!(app.overlay.is_none());
    app.view = View::Followup;
    app.set_mode(Mode::Insert);
    let esc_fu = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(esc_fu.is_empty());
    assert_eq!(app.view, View::Followup);
    assert_eq!(app.mode, Mode::Normal);

    // 5. Homograph guard: TipDistilled 'gift' (en) must NOT preselect German 'Gift' (de)
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
        preview_id: 99,
        job_id: 500,
        question: "why gift".into(),
        reply: "poison vs present".into(),
        source_text: "a nice gift".into(),
        target_lang: "zh-CN".into(),
        manifest,
    })));
    app.active_sheet_job = Some(500);
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: 500,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "gift".into(),
                kind: TipKind::Contrast,
                title: "False friend".into(),
                content: "German Gift = poison".into(),
            },
            vec![
                TipAttachTarget::ExistingEntry {
                    entry_id: "de-1".into(),
                    lemma: "Gift".into(),
                    status: "learning".into(),
                    source_lang: "de".into(),
                    glosses: vec!["毒药".into()],
                },
                TipAttachTarget::CreateWithFallbackCard {
                    lemma: "gift".into(),
                    source_lang: "en".into(),
                },
            ],
            "en".into(),
            false,
        )),
    });
    if let Some(Overlay::TipPreview(s)) = &app.overlay
        && let TipPreviewState::Ready {
            selected_target, ..
        } = s.as_ref()
    {
        assert_eq!(*selected_target, 1); // CreateWithFallbackCard, NOT de-1!
        assert!(!app.tip_needs_explicit_choice);
    } else {
        panic!("expected TipPreview::Ready");
    }

    // 6. Undetermined source_lang with unique match preserves preselection
    let mut manifest_uniq = SchemaManifest::bundled();
    manifest_uniq.from_daemon = true;
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
        preview_id: 100,
        job_id: 501,
        question: "ephemeral?".into(),
        reply: "unique".into(),
        source_text: "ephemeral".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest_uniq,
    })));
    app.active_sheet_job = Some(501);
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: 501,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "ephemeral".into(),
                kind: TipKind::Note,
                title: "Root".into(),
                content: "epi + hemera".into(),
            },
            vec![
                TipAttachTarget::ExistingEntry {
                    entry_id: "en-eph".into(),
                    lemma: "ephemeral".into(),
                    status: "learning".into(),
                    source_lang: "en".into(),
                    glosses: vec!["短暂的".into()],
                },
                TipAttachTarget::CreateWithFallbackCard {
                    lemma: "ephemeral".into(),
                    source_lang: "und".into(),
                },
            ],
            "und".into(),
            false,
        )),
    });
    if let Some(Overlay::TipPreview(s)) = &app.overlay
        && let TipPreviewState::Ready {
            selected_target, ..
        } = s.as_ref()
    {
        assert_eq!(*selected_target, 0);
        assert!(!app.tip_needs_explicit_choice);
    } else {
        panic!("expected TipPreview::Ready");
    }

    // 7. Undetermined source_lang with >1 matching normalized entries (even with existing und/gift)
    //    must NOT auto-save CreateWithFallbackCard on Enter until user explicitly moves ↑/↓!
    let mut manifest_und = SchemaManifest::bundled();
    manifest_und.from_daemon = true;
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
        preview_id: 101,
        job_id: 502,
        question: "gift?".into(),
        reply: "ambiguous".into(),
        source_text: "gift".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest_und,
    })));
    app.active_sheet_job = Some(502);
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: 502,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "gift".into(),
                kind: TipKind::Contrast,
                title: "Homograph".into(),
                content: "und vs de".into(),
            },
            vec![
                TipAttachTarget::ExistingEntry {
                    entry_id: "und-1".into(),
                    lemma: "gift".into(),
                    status: "learning".into(),
                    source_lang: "und".into(),
                    glosses: vec![],
                },
                TipAttachTarget::ExistingEntry {
                    entry_id: "de-1".into(),
                    lemma: "Gift".into(),
                    status: "learning".into(),
                    source_lang: "de".into(),
                    glosses: vec!["毒药".into()],
                },
                TipAttachTarget::CreateWithFallbackCard {
                    lemma: "gift".into(),
                    source_lang: "und".into(),
                },
            ],
            "und".into(),
            false,
        )),
    });
    if let Some(Overlay::TipPreview(s)) = &app.overlay
        && let TipPreviewState::Ready {
            selected_target, ..
        } = s.as_ref()
    {
        assert_eq!(*selected_target, 2); // CreateWithFallbackCard instead of blind und-1/de-1!
        assert!(app.tip_needs_explicit_choice);
    } else {
        panic!("expected TipPreview::Ready");
    }

    // Immediate Enter refuses silent upsert into und-1; Down selects target 0 cleanly and saves!
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    assert!(app.pending_save.is_none());
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert!(!app.tip_needs_explicit_choice);
    let save_actions = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        save_actions.as_slice(),
        [Action::SaveTipAttach { entry_id, .. }] if entry_id == "und-1"
    ));

    // 8. Truncated und lookup (>=20 ExistingEntry hits even with 1 exact lemma) must require explicit choice
    let mut capped_targets: Vec<TipAttachTarget> = (0..20)
        .map(|i| TipAttachTarget::ExistingEntry {
            entry_id: format!("alias-{i}"),
            lemma: if i == 0 {
                "gift".into()
            } else {
                format!("gifted-{i}")
            },
            status: "learning".into(),
            source_lang: "en".into(),
            glosses: vec!["x".into()],
        })
        .collect();
    capped_targets.push(TipAttachTarget::CreateWithFallbackCard {
        lemma: "gift".into(),
        source_lang: "und".into(),
    });
    let mut manifest_cap = SchemaManifest::bundled();
    manifest_cap.from_daemon = true;
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
        preview_id: 102,
        job_id: 503,
        question: "gift?".into(),
        reply: "capped".into(),
        source_text: "gift".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest_cap,
    })));
    app.active_sheet_job = Some(503);
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: 503,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "gift".into(),
                kind: TipKind::Note,
                title: "T".into(),
                content: "C".into(),
            },
            capped_targets,
            "und".into(),
            false,
        )),
    });
    assert!(app.tip_needs_explicit_choice);

    // 9. Failed match lookup with und against a writable daemon must require explicit confirmation
    app.pending_save = None;
    let mut manifest_err = SchemaManifest::bundled();
    manifest_err.from_daemon = true;
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Loading {
        preview_id: 103,
        job_id: 504,
        question: "gift?".into(),
        reply: "lookup failed".into(),
        source_text: "gift".into(),
        target_lang: "zh-CN".into(),
        manifest: manifest_err,
    })));
    app.active_sheet_job = Some(504);
    app.handle_app_event(AppEvent::TipDistilled {
        job_id: 504,
        result: Ok((
            ExtractTipOutput {
                target_lemma: "gift".into(),
                kind: TipKind::Note,
                title: "T".into(),
                content: "C".into(),
            },
            vec![TipAttachTarget::CreateWithFallbackCard {
                lemma: "gift".into(),
                source_lang: "und".into(),
            }],
            "und".into(),
            true,
        )),
    });
    assert!(app.tip_needs_explicit_choice);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    assert!(app.pending_save.is_none());
}

fn sample_wb_card(lemma: &str, gloss: &str) -> VocabCardOutput {
    VocabCardOutput {
        extra_senses: Vec::new(),
        lemma: lemma.into(),
        kind: EntryKind::Word,
        phonetic: "".into(),
        pos: "n.".into(),
        gloss: gloss.into(),
        definition: format!("definition of {lemma}"),
        usage_note: "".into(),
        collocations: vec![],
        examples: vec![],
        forms: vec![],
    }
}

#[test]
fn mode_transitions_vim_keymap_editing_and_delayed_paste_invalidation() {
    let mut app = test_app(InitialCapture::default());
    assert_eq!(app.mode, Mode::Insert);

    // Empty Enter fails validation -> MUST stay in Mode::Insert with warning toast!
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    assert_eq!(app.mode, Mode::Insert);
    assert!(app.active_toast().is_some());

    // '?' in Insert is literal; F1/Ctrl+Q/Ctrl+P/Ctrl+L no longer trigger system actions
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert_eq!(app.source_text, "?");
    app.handle_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::NONE));
    assert!(app.overlay.is_none());
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL))
            .is_empty()
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert!(app.overlay.is_none());

    // Shift+Enter and Ctrl+J insert newlines; Ctrl+W deletes word; Home/End/Up/Down work cleanly
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(app.source_text, "?\nhi\nx");

    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(app.source_cursor, 2); // start of "hi"
    app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(app.source_text, "?\ni\nx");

    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
    assert_eq!(app.source_text, "?\n\nx");

    // Tab does NOT switch modes; Esc enters Mode::Normal; '?' opens Help, gg/G scroll it
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Insert);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Normal);

    app.help_max_scroll = 5;
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::Help { scroll: 0 })));
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::Help { scroll: 5 })));
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::Help { scroll: 0 })));
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(app.overlay.is_none());
    assert_eq!(app.mode, Mode::Normal);

    // 'gg' and 'G' scroll output in Normal mode; Ctrl+Q does NOT quit
    app.output_max_scroll = 12;
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert_eq!(app.output_scroll, 12);
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(app.output_scroll, 0);
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL))
            .is_empty()
    );

    // ':' opens CommandPalette in Normal mode; auto-extract toggles cleanly
    app.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::CommandPalette(_))));
    assert!(!app.config.auto_extract);
    for _ in 0..4 {
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.config.auto_extract);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.overlay.is_none());

    // 'i' returns to Insert, bracketed paste inserts cleanly at cursor
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Insert);
    let before_len = app.source_text.len();
    let paste_acts = app.handle_paste(" pasted".into());
    assert!(paste_acts.is_empty());
    assert_eq!(app.source_text.len(), before_len + " pasted".len());
    app.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));

    // Valid Enter submit transitions to Mode::Normal
    let sub = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(sub.len(), 1);
    assert_eq!(app.mode, Mode::Normal);
    app.translation_stream = StreamState::Done;
    app.translation_text = "ok".into();

    // Enter Follow-up -> Mode::Insert; Esc -> Mode::Normal; 'q' quits cleanly
    app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert_eq!(app.view, View::Followup);
    assert_eq!(app.mode, Mode::Insert);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Normal);
    assert!(matches!(
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))
            .as_slice(),
        [Action::Quit]
    ));

    // Expired toast clears cleanly
    app.set_toast(ToastKind::Info, "temp");
    assert!(app.active_toast().is_some());
    let future = Instant::now() + Duration::from_secs(10);
    assert!(app.clear_expired_toast(future));
    assert!(app.toast.is_none());

    // Configured CardPreview save = "Down" takes precedence over Down scroll alias
    app.config.keybindings.card_preview.save = KeySpec::new(KeyCode::Down, KeyModifiers::NONE);
    mark_vocabd_ready(&mut app);
    let mut m = SchemaManifest::bundled();
    m.from_daemon = true;
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: 201,
        expression: "w".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: m,
        card: sample_wb_card("w", "词"),
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));
    let acts = app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert!(matches!(acts.as_slice(), [Action::SaveEntry { .. }]));
    app.pending_save = None;
    app.active_sheet_job = None;
    app.overlay = None;

    // Oversized follow-up turn selection anchors at its question header (`start`).
    app.view = View::Followup;
    app.set_mode(Mode::Normal);
    app.translate_followup.viewport_height = 6;
    app.translate_followup.max_scroll = 40;
    app.translate_followup.scroll = 0;
    app.translate_followup.turns = vec![
        FollowupTurn {
            question: "q0".into(),
            answer: "a0".into(),
            complete: true,
            error: None,
            rev: 0,
        },
        FollowupTurn {
            question: "q1".into(),
            answer: "a1".into(),
            complete: true,
            error: None,
            rev: 0,
        },
    ];
    app.translate_followup.turn_ranges = vec![(0, 4), (10, 30)];
    app.translate_followup.selected = 1;
    app.ensure_selected_turn_visible();
    assert_eq!(app.translate_followup.scroll, 10);

    // Modified non-ASCII CSI u preserves layout-specific binding before base_layout fallback.
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut custom_cfg = TuiConfig::default();
    custom_cfg.keybindings.insert.submit = KeySpec::ctrl('\u{043c}');
    let mut custom_app = App::new(&cli, custom_cfg, InitialCapture::default());
    custom_app.source_text = "hello".into();
    let primary = KeyEvent::new(KeyCode::Char('\u{043c}'), KeyModifiers::CONTROL);
    let fallback = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL);
    let submit_acts = custom_app.handle_key_with_fallback(primary, Some(fallback));
    assert!(matches!(
        submit_acts.as_slice(),
        [Action::StartTranslate { .. }]
    ));

    // Normal mode non-ASCII key with base_layout 'q' falls back to Quit.
    let mut plain_app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    plain_app.set_mode(Mode::Normal);
    let non_ascii_q = KeyEvent::new(KeyCode::Char('\u{0439}'), KeyModifiers::NONE);
    let q_fallback = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    let quit_acts = plain_app.handle_key_with_fallback(non_ascii_q, Some(q_fallback));
    assert!(matches!(quit_acts.as_slice(), [Action::Quit]));
}

#[test]
fn vocab_workbench_pagination_dedup_selection_batch_save_frozen_retry_and_auto_extract() {
    let mut app = test_app(InitialCapture {
        text: "ubiquitous ephemera serendipity".into(),
        auto_translate: true,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    app.config.auto_extract = true;

    let init = app.start_initial_translation_if_needed();
    let t_job = match init.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("expected StartTranslate, got {other:?}"),
    };
    let chunk_acts = app.handle_app_event(AppEvent::TranslateChunk {
        job_id: t_job,
        chunk: "无处不在的短暂美好发现".into(),
    });
    assert!(chunk_acts.is_empty());

    // TranslateDone emits UpsertHistory AND auto_extract StartWorkbenchIndex in background (no overlay)
    let done_acts = app.handle_app_event(AppEvent::TranslateDone { job_id: t_job });
    assert!(app.overlay.is_none());
    let mut bg_wb_job = None;
    let mut bg_snap_id = None;
    let mut saw_history_upsert = false;
    for a in done_acts {
        match a {
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            } => {
                bg_wb_job = Some(job_id);
                bg_snap_id = Some(snapshot_id);
            }
            Action::UpsertHistory { .. } => saw_history_upsert = true,
            other => panic!("unexpected action: {other:?}"),
        }
    }
    assert!(saw_history_upsert);
    let bg_job = bg_wb_job.expect("auto_extract should prefetch workbench page");
    let snap_id = bg_snap_id.unwrap();

    // Deliver the index and its card fixtures
    load_test_workbench(
        &mut app,
        bg_job,
        snap_id,
        true,
        vec![
            sample_wb_card("ubiquitous", "无处不在的"),
            sample_wb_card("ephemera", "短暂事物"),
        ],
    );
    // Pressing 'v' now opens cached workbench instantaneously with 0 extra LLM requests
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
            .is_empty()
    );
    assert!(matches!(app.overlay, Some(Overlay::VocabWorkbench)));
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().rows[1].match_state,
        MatchLookupState::New
    );

    // Press 'n' -> loads page 2 with already_shown = ["ubiquitous", "ephemera"]
    let p2_acts = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    let p2_job = match p2_acts.as_slice() {
        [
            Action::StartWorkbenchIndex {
                job_id,
                already_shown,
                ..
            },
        ] => {
            assert_eq!(
                already_shown,
                &vec!["ubiquitous".to_string(), "ephemera".to_string()]
            );
            *job_id
        }
        other => panic!("expected StartWorkbenchIndex, got {other:?}"),
    };
    // Duplicate lemma "ephemera" in page 2 is deduplicated cleanly!
    load_test_workbench(
        &mut app,
        p2_job,
        snap_id,
        false,
        vec![
            sample_wb_card("ephemera", "dup"),
            sample_wb_card("serendipity", "意外发现珍宝的运气"),
        ],
    );
    assert_eq!(app.workbench_cache.as_ref().unwrap().rows.len(), 3);

    // Multi-select rows 0 & 2 via Space -> press Enter -> sequential save queue runs 1 at a time!
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    assert_eq!(app.workbench_cache.as_ref().unwrap().cursor, 2);
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));

    let batch_acts = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let (s1_job, s1_row, s1_key, s1_req) = match batch_acts.as_slice() {
        [
            Action::SaveWorkbenchRow {
                job_id,
                row_id,
                idempotency_key,
                req,
                ..
            },
        ] => (*job_id, *row_id, idempotency_key.clone(), req.clone()),
        other => panic!("expected 1 queued SaveWorkbenchRow, got {other:?}"),
    };
    assert_eq!(app.save_queue.len(), 1);

    // First row fails -> transitions to Failed AND immediately kicks item 2!
    let next_acts = app.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: s1_job,
        snapshot_id: snap_id,
        row_id: s1_row,
        result: Err(VocabClientError::AmbiguousWrite("timeout".into())),
    });
    let (s2_job, s2_row) = match next_acts.as_slice() {
        [Action::SaveWorkbenchRow { job_id, row_id, .. }] => (*job_id, *row_id),
        other => panic!("expected next queued save, got {other:?}"),
    };
    let done2 = app.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: s2_job,
        snapshot_id: snap_id,
        row_id: s2_row,
        result: Ok(SavedEntryResponse {
            id: "e-ser".into(),
            revision: 1,
            lemma: "serendipity".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert!(done2.is_empty());
    assert!(app.in_flight_wb_save.is_none());

    // Nothing selected on failed row 0 ('gg') -> press 'm' -> single-saves focused row and replays frozen UUID + payload!
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    let retry_acts = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    match retry_acts.as_slice() {
        [
            Action::SaveWorkbenchRow {
                idempotency_key,
                req,
                ..
            },
        ] => {
            assert_eq!(idempotency_key, &s1_key);
            assert_eq!(req, &s1_req);
        }
        other => panic!("expected frozen retry SaveWorkbenchRow, got {other:?}"),
    }

    // Complete row 0 save, then test multi-select with 'm' ("mastered") on unselected/idle row 1!
    let [
        Action::SaveWorkbenchRow {
            job_id: retry_job, ..
        },
    ] = retry_acts.as_slice()
    else {
        panic!("expected retry SaveWorkbenchRow");
    };
    let _ = app.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: *retry_job,
        snapshot_id: snap_id,
        row_id: s1_row,
        result: Ok(SavedEntryResponse {
            id: "e-ubiq".into(),
            revision: 1,
            lemma: "ubiquitous".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    let m_batch = app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    match m_batch.as_slice() {
        [Action::SaveWorkbenchRow { req, .. }] => {
            assert_eq!(req.status, "mastered");
            assert!(!app.workbench_cache.as_ref().unwrap().rows[1].selected);
        }
        other => panic!("expected mastered SaveWorkbenchRow, got {other:?}"),
    }
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::SHIFT))
            .is_empty()
    );

    // 'a' inside VocabWorkbench switches smoothly to ManualPhrase
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::ManualPhrase { .. })));
}

#[test]
fn translation_history_filter_restore_delete_clear_and_render_caches() {
    let mut app = test_app(InitialCapture {
        text: "alpha phrase".into(),
        auto_translate: true,
        ..Default::default()
    });
    let init = app.start_initial_translation_if_needed();
    let job1 = match init.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job1,
        chunk: "阿尔法短语".into(),
    });
    let _ = app.handle_app_event(AppEvent::TranslateDone { job_id: job1 });
    assert_eq!(app.history.len(), 1);

    // Warm translation revision and editor layout cache, then verify invalidation on mutation!
    let rev_before_clear = app.translation_rev;
    let _ = app.source_editor_layout(60);
    assert!(app.editor_source_cache.is_some());

    // Add follow-up turn -> updates history entry with turn
    app.view = View::Followup;
    app.set_mode(Mode::Insert);
    let _ = app.handle_text_input("nuance?".into());
    let fu_acts = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let fu_job = match fu_acts.as_slice() {
        [Action::StartFollowup { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::FollowupChunk {
        job_id: fu_job,
        chunk: "subtle meaning".into(),
    });
    let fu_done = app.handle_app_event(AppEvent::FollowupDone { job_id: fu_job });
    assert!(matches!(fu_done.as_slice(), [Action::UpsertHistory { .. }]));
    assert_eq!(app.history[0].followup_turns.len(), 1);

    // Second translation becomes newest entry
    app.view = View::Translate;
    app.set_mode(Mode::Insert);
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert!(app.editor_source_cache.is_none());
    let _ = app.handle_text_input("beta text".into());
    let job2_acts = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_ne!(app.translation_rev, rev_before_clear);
    let job2 = match job2_acts.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job2,
        chunk: "贝塔文本".into(),
    });
    let _ = app.handle_app_event(AppEvent::TranslateDone { job_id: job2 });
    assert_eq!(app.history.len(), 2);

    // Open History ('H'), filter with '/', exit filter on first Esc, Enter restores "alpha phrase"
    app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::History(_))));
    app.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let _ = app.handle_text_input("alpha".into());
    if let Some(Overlay::History(ref h)) = app.overlay {
        assert!(h.filter_active);
        assert_eq!(app.history_filtered_indices(&h.filter), vec![1]);
    } else {
        panic!("expected History overlay");
    }
    // First Esc only leaves search input bar
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    if let Some(Overlay::History(ref h)) = app.overlay {
        assert!(!h.filter_active);
    } else {
        panic!("expected History overlay still open");
    }
    // Enter restores with ZERO LLM calls!
    let restore_acts = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(restore_acts.is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.source_text, "alpha phrase");
    assert_eq!(app.translation_text, "阿尔法短语");
    assert_eq!(app.translate_followup.turns.len(), 1);

    // Reopen History, test 'd' single delete + 'D' x2 confirm clear
    app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    let del_acts = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(matches!(
        del_acts.as_slice(),
        [Action::DeleteHistory { .. }]
    ));
    assert_eq!(app.history.len(), 1);

    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE))
            .is_empty()
    );
    age_history_clear_arm(&mut app);
    let clr_acts = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE));
    let clr_seq = match clr_acts.as_slice() {
        [Action::ClearHistory { seq }] => *seq,
        other => panic!("expected ClearHistory, got {other:?}"),
    };
    // Memory stays intact until the disk clear worker confirms completion
    assert_eq!(app.history.len(), 1);
    app.handle_app_event(AppEvent::HistoryError {
        seq: clr_seq,
        error: "disk read-only".into(),
    });
    assert_eq!(app.history.len(), 1);
    assert!(app.active_toast().unwrap().text.contains("disk read-only"));

    let clr2_acts = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE));
    assert!(clr2_acts.is_empty());
    age_history_clear_arm(&mut app);
    let clr2_acts = app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE));
    let clr2_seq = match clr2_acts.as_slice() {
        [Action::ClearHistory { seq }] => *seq,
        other => panic!("expected ClearHistory #2, got {other:?}"),
    };
    app.handle_app_event(AppEvent::HistoryCleared { seq: clr2_seq });
    assert!(app.history.is_empty());
}

#[test]
fn rev_tui_v2_workbench_save_manifest_partial_and_match_gen_guards() {
    let mut app = test_app(InitialCapture {
        text: "turn down ephemeral".into(),
        auto_translate: true,
        ..Default::default()
    });
    app.schema_manifest.from_daemon = false;

    // 1. Mid-stream partial snapshot blocks saving until TranslateDone reconciles it
    let tr_acts = app.start_initial_translation_if_needed();
    let tr_job = match tr_acts.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("expected StartTranslate, got {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: tr_job,
        chunk: "拒绝短暂".into(),
    });
    app.set_mode(Mode::Normal);
    let open_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let (wb_job1, snap_id) = match open_acts.as_slice() {
        [
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            },
        ] => (*job_id, *snapshot_id),
        other => panic!("expected StartWorkbenchIndex, got {other:?}"),
    };
    assert!(app.workbench_cache.as_ref().unwrap().snapshot.is_partial);
    load_test_workbench(
        &mut app,
        wb_job1,
        snap_id,
        true,
        vec![sample_wb_card("turn down", "拒绝")],
    );
    mark_vocabd_ready(&mut app);
    if let Some(ref mut wb) = app.workbench_cache {
        wb.manifest.from_daemon = true;
    }
    // Save attempt while stream is still partial must refuse
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    assert!(
        app.active_toast()
            .unwrap()
            .text
            .contains("Wait for translation")
    );

    // Finish translation -> reconciles snapshot in workbench
    let _ = app.handle_app_event(AppEvent::TranslateDone { job_id: tr_job });
    let wb = app.workbench_cache.as_ref().unwrap();
    assert!(!wb.snapshot.is_partial);
    assert_eq!(wb.snapshot.translation_text, "拒绝短暂");

    // 2. Reopen after offline -> daemon schema change rebuilds Idle rows but preserves Saved rows
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    if let Some(ref mut wb) = app.workbench_cache {
        wb.manifest.from_daemon = false;
        wb.rows[0].save_state = RowSaveState::Saved {
            merged: false,
            status: "learning".into(),
        };
        wb.push_row(WorkbenchRow {
            row_id: 99,
            lemma: "stale".into(),
            preview_gloss: "旧".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::B2,
            card_state: CardLoadState::Ready(Box::new(sample_wb_card("stale", "旧"))),
            stored_card: None,
            matched_sense_id: None,
            existing_senses: Vec::new(),
            source_lang: "en".into(),
            selected: false,
            match_state: MatchLookupState::New,
            save_state: RowSaveState::Idle,
            match_gen: None,
        });
    }
    let mut daemon_manifest = SchemaManifest::bundled();
    daemon_manifest.from_daemon = true;
    daemon_manifest.manifest_etag = "v2-etag".into();
    daemon_manifest.schemas.vocab_card_v1 = serde_json::json!({"type": "object", "v": 2});
    app.schema_manifest = daemon_manifest;
    let reopen_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let wb_job2 = match reopen_acts.as_slice() {
        [
            Action::CancelJob(_),
            Action::StartWorkbenchIndex { job_id, .. },
        ]
        | [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        other => panic!("expected rebuild StartWorkbenchIndex, got {other:?}"),
    };
    let wb = app.workbench_cache.as_ref().unwrap();
    let wb_rows = &wb.rows;
    assert_eq!(wb.row_indices, HashMap::from([(wb_rows[0].row_id, 0)]));
    assert_eq!(wb_rows.len(), 1);
    assert_eq!(wb_rows[0].lemma, "turn down");

    // 3. Overlapping match_gen pages update independently without clobbering Saved badge
    load_test_workbench(
        &mut app,
        wb_job2,
        snap_id,
        true,
        vec![sample_wb_card("ephemeral", "短暂的")],
    );
    let more_acts = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    let wb_job3 = match more_acts.as_slice() {
        [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        other => panic!("expected page 3 StartWorkbenchIndex, got {other:?}"),
    };
    load_test_workbench(
        &mut app,
        wb_job3,
        snap_id,
        false,
        vec![sample_wb_card("serendipity", "幸运")],
    );
    let wb = app.workbench_cache.as_mut().unwrap();
    let ephem_id = wb.rows[1].row_id;
    let seren_id = wb.rows[2].row_id;
    wb.rows[1].match_gen = Some(20);
    wb.rows[2].match_gen = Some(21);
    app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
        snapshot_id: snap_id,
        match_gen: 20,
        results: vec![(ephem_id, Ok(None)), (seren_id, Ok(None))],
    });
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().rows[2].match_gen,
        Some(21)
    );
    app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
        snapshot_id: snap_id,
        match_gen: 21,
        results: vec![(
            seren_id,
            Ok(Some(EntryDetail {
                id: "e-s".into(),
                lemma: "serendipity".into(),
                status: "learning".into(),
                ..Default::default()
            })),
        )],
    });
    assert!(matches!(
        app.workbench_cache.as_ref().unwrap().rows[2].match_state,
        MatchLookupState::InWordbook { .. }
    ));

    // 4. Queued saves are revalidated mid-queue + Y copy&quit is blocked while saving
    app.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    let save_acts = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let (s1_job, s1_row) = match save_acts.as_slice() {
        [Action::SaveWorkbenchRow { job_id, row_id, .. }] => (*job_id, *row_id),
        other => panic!("expected 1 in-flight SaveWorkbenchRow, got {other:?}"),
    };
    let wb = app.workbench_cache.as_ref().unwrap();
    assert_eq!(
        wb.row_by_id(s1_row).unwrap().save_state,
        RowSaveState::Saving
    );
    let queued = app.save_queue.front().unwrap();
    assert_eq!(
        wb.row_by_id(queued.row_id).unwrap().save_state,
        RowSaveState::Queued
    );
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE))
            .is_empty()
    );
    assert!(
        app.active_toast()
            .unwrap()
            .text
            .contains("Save in progress")
    );
    let copy_op = app.alloc_job_id();
    app.pending_copy_quit_op = Some(copy_op);
    let cw_acts = app.handle_app_event(AppEvent::ClipboardWritten {
        op_id: copy_op,
        quit_after: true,
        result: Ok(()),
    });
    assert!(cw_acts.is_empty());

    // Daemon goes offline before queued row #2 starts -> row #2 becomes Failed with frozen key
    app.vocabd_online = false;
    let next_after_offline = app.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: s1_job,
        snapshot_id: snap_id,
        row_id: s1_row,
        result: Ok(SavedEntryResponse {
            id: "e-ephem".into(),
            revision: 1,
            lemma: "ephemeral".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert!(next_after_offline.is_empty());
    assert!(app.save_queue.is_empty());
    let rows_after = &app.workbench_cache.as_ref().unwrap().rows;
    assert!(matches!(
        rows_after[1].save_state,
        RowSaveState::Saved { .. }
    ));
    assert!(matches!(
        rows_after[2].save_state,
        RowSaveState::Failed { .. }
    ));

    // 5. Esc during initial load restarts initial fetch on reopen (!completed_initial_fetch)
    app.workbench_cache = None;
    let first_open = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(matches!(
        first_open.as_slice(),
        [Action::StartWorkbenchIndex { .. }]
    ));
    assert!(
        !app.workbench_cache
            .as_ref()
            .unwrap()
            .completed_initial_fetch
    );
    let esc_acts = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(esc_acts.as_slice(), [Action::CancelJob(_)]));
    let second_open = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(matches!(
        second_open.as_slice(),
        [Action::StartWorkbenchIndex { .. }]
    ));
}

#[test]
fn rev_tui_v2_round2_history_seq_attachments_blocked_resume_and_stream_error_recovery() {
    // A. Stale HistorySynced seq and HistoryCleared seq replay newer optimistic ops (B preserved)
    let mut app = test_app(InitialCapture {
        text: "first".into(),
        auto_translate: true,
        ..Default::default()
    });
    let a_job = match app.start_initial_translation_if_needed().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: a_job,
        chunk: "第一".into(),
    });
    let (seq_a, entry_a) = match app
        .handle_app_event(AppEvent::TranslateDone { job_id: a_job })
        .as_slice()
    {
        [Action::UpsertHistory { seq, entry, .. }] => (*seq, entry.clone()),
        other => panic!("unexpected: {other:?}"),
    };

    // Trigger translation B cleanly and verify optimistic history ordering
    app.source_text = "second".into();
    app.source_gen += 1;
    app.set_mode(Mode::Normal);
    let b_acts = app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let b_job = match b_acts.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: b_job,
        chunk: "第二".into(),
    });
    let (seq_b, entry_b) = match app
        .handle_app_event(AppEvent::TranslateDone { job_id: b_job })
        .as_slice()
    {
        [Action::UpsertHistory { seq, entry, .. }] => (*seq, entry.clone()),
        other => panic!("unexpected: {other:?}"),
    };

    // Older seq_a ack arrives before seq_b -> B MUST remain visible at index 0!
    app.handle_app_event(AppEvent::HistorySynced {
        seq: seq_a,
        entries: vec![entry_a.clone()],
    });
    assert_eq!(app.history.len(), 2);
    assert_eq!(app.history[0].id, entry_b.id);

    // Acknowledge seq_b, then restore entry_b and complete a follow-up!
    app.handle_app_event(AppEvent::HistorySynced {
        seq: seq_b,
        entries: vec![entry_b.clone(), entry_a.clone()],
    });
    let _ = app.restore_history_entry(entry_b.clone());
    app.view = View::Followup;
    app.set_mode(Mode::Insert);
    let _ = app.handle_text_input("detail?".into());
    let fu_job = match app
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .as_slice()
    {
        [Action::StartFollowup { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::FollowupChunk {
        job_id: fu_job,
        chunk: "answer".into(),
    });
    let entry_b_fu = match app
        .handle_app_event(AppEvent::FollowupDone { job_id: fu_job })
        .as_slice()
    {
        [Action::UpsertHistory { entry, .. }] => entry.clone(),
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(entry_b_fu.source_text, "second");
    assert_eq!(entry_b_fu.followup_turns.len(), 1);

    // B. Blocked queued save survives history restore (workbench_cache = None) and resumes with frozen UUID!
    let mut app2 = test_app(InitialCapture {
        text: "turn down ephemeral".into(),
        auto_translate: false,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app2);
    let tr2 = match app2.trigger_translation().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app2.handle_app_event(AppEvent::TranslateChunk {
        job_id: tr2,
        chunk: "拒绝短暂".into(),
    });
    let _ = app2.handle_app_event(AppEvent::TranslateDone { job_id: tr2 });
    app2.set_mode(Mode::Normal);
    let (wb_job, snap_id) = match app2
        .handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            },
        ] => (*job_id, *snapshot_id),
        other => panic!("unexpected: {other:?}"),
    };
    load_test_workbench(
        &mut app2,
        wb_job,
        snap_id,
        false,
        vec![
            sample_wb_card("turn down", "拒绝"),
            sample_wb_card("ephemeral", "短暂的"),
        ],
    );
    let r0_id = app2.workbench_cache.as_ref().unwrap().rows[0].row_id;
    let r1_id = app2.workbench_cache.as_ref().unwrap().rows[1].row_id;

    // Select both rows & start batch save (r0 saving, r1 queued)
    app2.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app2.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    app2.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    let (s0_job, _s0_key) = match app2
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::SaveWorkbenchRow {
                job_id,
                idempotency_key,
                ..
            },
        ] => (*job_id, idempotency_key.clone()),
        other => panic!("unexpected: {other:?}"),
    };
    let queued_r1_key = app2
        .save_queue
        .front()
        .unwrap()
        .frozen
        .idempotency_key
        .clone();

    // User restores another translation (clears workbench_cache) AND daemon temporarily disconnects!
    app2.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let _ = app2.restore_history_entry(entry_a);
    assert!(app2.workbench_cache.is_none());
    let mg_off = app2.begin_metadata_refresh();
    app2.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: mg_off,
        health: Err("restarting".into()),
        schema: None,
    });

    // Row 0 completes while offline -> row 1 moves to blocked_wb_saves (with frozen UUID preserved!)
    let blocked_next = app2.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: s0_job,
        snapshot_id: snap_id,
        row_id: r0_id,
        result: Ok(SavedEntryResponse {
            id: "e-0".into(),
            revision: 1,
            lemma: "turn down".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert!(blocked_next.is_empty());
    assert_eq!(app2.blocked_wb_saves.len(), 1);
    assert_eq!(
        app2.blocked_wb_saves[0].frozen.idempotency_key,
        queued_r1_key
    );

    // Matching VocabdSnapshot comes back online -> resumes blocked row with exact frozen UUID!
    let mut restored_manifest = SchemaManifest::bundled();
    restored_manifest.from_daemon = true;
    restored_manifest.manifest_etag = app2.schema_manifest.manifest_etag.clone();
    restored_manifest.schemas = app2.schema_manifest.schemas.clone();
    let mg_on = app2.begin_metadata_refresh();
    let resumed = app2.handle_app_event(AppEvent::VocabdSnapshot {
        meta_gen: mg_on,
        health: Ok(crate::client::vocabd::VocabdHealth {
            status: "ok".into(),
            version: "0.1.0".into(),
            api_version: SUPPORTED_VOCABD_API_VERSION,
            schema_manifest_etag: restored_manifest.manifest_etag.clone(),
            due_count: 0,
            ..Default::default()
        }),
        schema: Some(Ok(restored_manifest)),
    });
    match resumed.as_slice() {
        [
            Action::SaveWorkbenchRow {
                row_id,
                idempotency_key,
                ..
            },
        ] => {
            assert_eq!(*row_id, r1_id);
            assert_eq!(idempotency_key, &queued_r1_key);
        }
        other => panic!("expected resumed SaveWorkbenchRow, got {other:?}"),
    }

    // C. TranslateError reconciles latest output to wb.snapshot and allows saving the card.
    let mut app3 = test_app(InitialCapture {
        text: "ephemeral".into(),
        auto_translate: false,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app3);
    let tr3 = match app3.trigger_translation().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app3.handle_app_event(AppEvent::TranslateChunk {
        job_id: tr3,
        chunk: "短暂".into(),
    });
    app3.set_mode(Mode::Normal);
    let (wb3_job, snap3) = match app3
        .handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            },
        ] => (*job_id, *snapshot_id),
        other => panic!("unexpected: {other:?}"),
    };
    // More chunks arrive AFTER workbench opened, then translation errors!
    app3.handle_app_event(AppEvent::TranslateChunk {
        job_id: tr3,
        chunk: "的尾巴".into(),
    });
    app3.handle_app_event(AppEvent::TranslateError {
        job_id: tr3,
        error: "stream aborted".into(),
    });
    {
        let wb3 = app3.workbench_cache.as_ref().unwrap();
        assert!(!wb3.snapshot.is_partial);
        assert!(!wb3.snapshot.is_complete);
        assert_eq!(wb3.snapshot.translation_text, "短暂的尾巴");
    }
    load_test_workbench(
        &mut app3,
        wb3_job,
        snap3,
        false,
        vec![sample_wb_card("ephemeral", "短暂的")],
    );
    let save_err_acts = app3.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match save_err_acts.as_slice() {
        [Action::SaveWorkbenchRow { req, .. }] => {
            assert_eq!(req.sense.as_ref().unwrap().gloss, "短暂的");
        }
        other => panic!("expected SaveWorkbenchRow, got {other:?}"),
    }
}

#[test]
fn rev_tui_v2_round3_clear_recovery_followup_incomplete_independent_queue_and_orphan_retry() {
    // 1. Pending Clear does NOT wipe history on an earlier HistorySynced or on HistoryError,
    //    and a failed Delete restores the entry from acknowledged_history!
    let mut app = test_app(InitialCapture {
        text: "one".into(),
        auto_translate: true,
        ..Default::default()
    });
    let j1 = match app.start_initial_translation_if_needed().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: j1,
        chunk: "一".into(),
    });
    let (seq1, entry1) = match app
        .handle_app_event(AppEvent::TranslateDone { job_id: j1 })
        .as_slice()
    {
        [Action::UpsertHistory { seq, entry, .. }] => (*seq, entry.clone()),
        other => panic!("unexpected: {other:?}"),
    };
    app.set_mode(Mode::Normal);
    app.handle_key(KeyEvent::new(KeyCode::Char('H'), KeyModifiers::NONE));
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE))
            .is_empty()
    );
    age_history_clear_arm(&mut app);
    let clr_seq = match app
        .handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE))
        .as_slice()
    {
        [Action::ClearHistory { seq }] => *seq,
        other => panic!("expected ClearHistory, got {other:?}"),
    };
    // Earlier seq1 ack arrives while ClearHistory is pending -> visible list stays intact!
    app.handle_app_event(AppEvent::HistorySynced {
        seq: seq1,
        entries: vec![entry1.clone()],
    });
    assert_eq!(app.history.len(), 1);
    // ClearHistory fails on disk -> rebuilds from acknowledged_history, still 1 entry!
    app.handle_app_event(AppEvent::HistoryError {
        seq: clr_seq,
        error: "clear failed".into(),
    });
    assert_eq!(app.history.len(), 1);
    // Delete item optimistically, then fail on disk -> restored from acknowledged_history!
    let del_seq = match app
        .handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE))
        .as_slice()
    {
        [Action::DeleteHistory { seq, .. }] => *seq,
        other => panic!("expected DeleteHistory, got {other:?}"),
    };
    assert!(app.history.is_empty());
    app.handle_app_event(AppEvent::HistoryError {
        seq: del_seq,
        error: "delete failed".into(),
    });
    assert_eq!(app.history.len(), 1);

    // 2. Follow-up after cancelled/errored partial translation stores translation_complete=false,
    //    so restoring it keeps is_complete=false.
    let mut app_fu = test_app(InitialCapture {
        text: "ephemeral".into(),
        auto_translate: false,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app_fu);
    let j_err = match app_fu.trigger_translation().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app_fu.handle_app_event(AppEvent::TranslateChunk {
        job_id: j_err,
        chunk: "半截译文".into(),
    });
    app_fu.handle_app_event(AppEvent::TranslateError {
        job_id: j_err,
        error: "aborted".into(),
    });
    app_fu.view = View::Followup;
    app_fu.set_mode(Mode::Insert);
    let _ = app_fu.handle_text_input("why?".into());
    let fu_job = match app_fu
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .as_slice()
    {
        [Action::StartFollowup { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app_fu.handle_app_event(AppEvent::FollowupChunk {
        job_id: fu_job,
        chunk: "explanation".into(),
    });
    let fu_entry = match app_fu
        .handle_app_event(AppEvent::FollowupDone { job_id: fu_job })
        .as_slice()
    {
        [Action::UpsertHistory { entry, .. }] => entry.clone(),
        other => panic!("unexpected: {other:?}"),
    };
    assert!(!fu_entry.translation_complete);
    let _ = app_fu.restore_history_entry(fu_entry);
    assert_ne!(app_fu.translation_stream, StreamState::Done);
    assert!(!app_fu.latest_snapshot.as_ref().unwrap().is_complete);
    let (wb_job, snap_id) = match app_fu
        .handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE))
        .as_slice()
    {
        [
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            },
        ] => (*job_id, *snapshot_id),
        other => panic!("unexpected: {other:?}"),
    };
    load_test_workbench(
        &mut app_fu,
        wb_job,
        snap_id,
        false,
        vec![sample_wb_card("ephemeral", "短暂的")],
    );
    match app_fu
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .as_slice()
    {
        [Action::SaveWorkbenchRow { req, .. }] => {
            assert_eq!(req.sense.as_ref().unwrap().gloss, "短暂的");
        }
        other => panic!("expected SaveWorkbenchRow, got {other:?}"),
    }

    // 3. Stale-manifest queued item at front does NOT block fresh-manifest item behind it,
    //    AND failed resumed in-flight save retains frozen key when workbench_cache is None!
    let mut stale_manifest = SchemaManifest::bundled();
    stale_manifest.from_daemon = true;
    stale_manifest.manifest_etag = "old-etag".into();
    let mut fresh_manifest = SchemaManifest::bundled();
    fresh_manifest.from_daemon = true;
    fresh_manifest.manifest_etag = "new-etag".into();

    let mut app_q = test_app(InitialCapture::default());
    mark_vocabd_ready(&mut app_q);
    app_q.schema_manifest = fresh_manifest.clone();

    let dummy_card = sample_wb_card("ephemeral", "短暂的");
    let stale_req = build_create_entry_request(&dummy_card, "en", "zh-CN", "learning");
    let fresh_req = stale_req.clone();
    app_q.save_queue.push_back(SaveQueueItem {
        snapshot_id: 10,
        row_id: 1,
        manifest: stale_manifest,
        frozen: WorkbenchSaveFrozen {
            idempotency_key: "stale-key".into(),
            req: stale_req,
            status: "learning".into(),
        },
    });
    app_q.save_queue.push_back(SaveQueueItem {
        snapshot_id: 10,
        row_id: 2,
        manifest: fresh_manifest,
        frozen: WorkbenchSaveFrozen {
            idempotency_key: "fresh-key".into(),
            req: fresh_req,
            status: "learning".into(),
        },
    });
    let dispatched = app_q.kick_save_queue(ToastScope::Base);
    let (job_fresh, key_fresh) = match dispatched.as_slice() {
        [
            Action::SaveWorkbenchRow {
                job_id,
                row_id: 2,
                idempotency_key,
                ..
            },
        ] => (*job_id, idempotency_key.clone()),
        other => panic!("expected fresh item #2 to dispatch past stale item #1, got {other:?}"),
    };
    assert_eq!(key_fresh, "fresh-key");
    assert_eq!(app_q.blocked_wb_saves.len(), 1);
    assert_eq!(
        app_q.blocked_wb_saves[0].frozen.idempotency_key,
        "stale-key"
    );

    // Fresh item times out while workbench_cache is None -> retained in blocked_wb_saves!
    let _ = app_q.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: job_fresh,
        snapshot_id: 10,
        row_id: 2,
        result: Err(VocabClientError::AmbiguousWrite("timeout".into())),
    });
    assert_eq!(app_q.blocked_wb_saves.len(), 2);
    let retained_fresh = app_q
        .blocked_wb_saves
        .iter()
        .find(|b| b.row_id == 2)
        .expect("failed item #2 must remain in blocked_wb_saves");
    assert_eq!(retained_fresh.frozen.idempotency_key, "fresh-key");
    assert!(!retained_fresh.auto_resume);

    // Explicit retry via ':' Command Palette PendingSaves dispatches exact frozen UUIDv7 key;
    // 'Ok' removes it, and 'd' inside PendingSaves discards remaining item #1!
    app_q.set_mode(Mode::Normal);
    app_q.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
    for _ in 0..7 {
        app_q.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    }
    app_q.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        app_q.overlay,
        Some(Overlay::CommandPalette(ref p)) if p.screen == PaletteScreen::PendingSaves
    ));
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    assert!(app_q.handle_key(esc).is_empty());
    assert!(matches!(&app_q.overlay, Some(Overlay::CommandPalette(pal))
        if pal.screen == PaletteScreen::Root && pal.cursor == 7));
    app_q.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    // Move cursor to item #2 ("fresh-key") in PendingSaves and press Enter
    app_q.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    let retry_acts = app_q.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let retry_job = match retry_acts.as_slice() {
        [
            Action::SaveWorkbenchRow {
                job_id,
                row_id: 2,
                idempotency_key,
                ..
            },
        ] => {
            assert_eq!(idempotency_key, "fresh-key");
            *job_id
        }
        other => panic!("expected retry SaveWorkbenchRow for row 2 via UI, got {other:?}"),
    };
    let _ = app_q.handle_app_event(AppEvent::WorkbenchRowSaved {
        job_id: retry_job,
        snapshot_id: 10,
        row_id: 2,
        result: Ok(SavedEntryResponse {
            id: "e-2".into(),
            revision: 1,
            lemma: "ephemeral".into(),
            status: "learning".into(),
            merged: false,
        }),
    });
    assert_eq!(app_q.blocked_wb_saves.len(), 1);
    // Discard remaining item #1 via 'd' key in PendingSaves
    app_q.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert!(app_q.blocked_wb_saves.is_empty());
    assert!(app_q.overlay.is_none());

    // 4. Preserved Failed row inside reopened workbench keeps original stale manifest on manual retry
    let mut old_m = SchemaManifest::bundled();
    old_m.from_daemon = true;
    old_m.manifest_etag = "v1-etag".into();
    let mut new_m = SchemaManifest::bundled();
    new_m.from_daemon = true;
    new_m.manifest_etag = "v2-etag".into();
    new_m.schemas.vocab_card_v1 = serde_json::json!({"type": "object", "v": 2});
    let mut app_m = test_app(InitialCapture {
        text: "ephemeral".into(),
        auto_translate: false,
        ..Default::default()
    });
    mark_vocabd_ready(&mut app_m);
    app_m.schema_manifest = old_m.clone();
    let snap_m = app_m.alloc_preview_id();
    app_m.latest_snapshot = Some(TranslationSnapshot {
        id: snap_m,
        source_text: "ephemeral".into(),
        translation_text: "短暂的".into(),
        target_lang: "zh-CN".into(),
        is_partial: false,
        is_complete: true,
    });
    let req_old = build_create_entry_request(
        &sample_wb_card("ephemeral", "短暂的"),
        "en",
        "zh-CN",
        "learning",
    );
    app_m.workbench_cache = Some(VocabWorkbenchState {
        cefr: CefrLevel::B2,
        shown_lemmas: vec!["ephemeral".into()],
        snapshot: app_m.latest_snapshot.clone().unwrap(),
        source_lang: Some("en".into()),
        manifest: old_m.clone(),
        row_indices: HashMap::from([(1, 0)]),
        rows: vec![WorkbenchRow {
            row_id: 1,
            lemma: "ephemeral".into(),
            preview_gloss: "短暂的".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::B2,
            card_state: CardLoadState::Ready(Box::new(sample_wb_card("ephemeral", "短暂的"))),
            stored_card: None,
            matched_sense_id: None,
            existing_senses: Vec::new(),
            source_lang: "en".into(),
            selected: false,
            match_gen: None,
            match_state: MatchLookupState::New,
            save_state: RowSaveState::Failed {
                manifest: Box::new(old_m.clone()),
                frozen: Box::new(WorkbenchSaveFrozen {
                    idempotency_key: "old-frozen-key".into(),
                    req: req_old.clone(),
                    status: "learning".into(),
                }),
                error: "timeout".into(),
            },
        }],
        cursor: 0,
        list_scroll: 0,
        detail_scroll: 0,
        detail_max_scroll: 0,
        narrow_focus: WorkbenchFocus::List,
        has_more: false,
        skipped_invalid: 0,
        page_status: WorkbenchPageStatus::Idle,
        active_page_job: None,
        completed_initial_fetch: true,
    });
    app_m.blocked_wb_saves.push(BlockedWbSave {
        snapshot_id: snap_m,
        row_id: 1,
        manifest: old_m,
        frozen: WorkbenchSaveFrozen {
            idempotency_key: "old-frozen-key".into(),
            req: req_old,
            status: "learning".into(),
        },
        error: "timeout".into(),
        auto_resume: false,
    });
    app_m.schema_manifest = new_m;
    app_m.set_mode(Mode::Normal);
    let _ = app_m.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let retry_stale = app_m.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(retry_stale.is_empty());
    assert_eq!(app_m.blocked_wb_saves.len(), 1);
    assert_eq!(
        app_m.blocked_wb_saves[0].frozen.idempotency_key,
        "old-frozen-key"
    );
}

#[test]
fn rev_tui_v3_delta_guards_reopen_lookup_target_lang_partial_preview_and_save_priority() {
    // 1. Reopening Workbench restarts cancelled match lookups before prefetching (Major 2)
    //    + LoadingInitial inline on Translate view does NOT trigger topbar spinner (Minor 3)
    let mut app = test_app(InitialCapture {
        text: "ephemeral serendipity".into(),
        ..Default::default()
    });
    mark_vocabd_ready(&mut app);
    app.set_mode(Mode::Normal);
    let open_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let (idx_job, snap_id) = match open_acts.as_slice() {
        [
            Action::StartWorkbenchIndex {
                job_id,
                snapshot_id,
                ..
            },
        ] => (*job_id, *snapshot_id),
        other => panic!("expected StartWorkbenchIndex, got {other:?}"),
    };
    let after_idx = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: idx_job,
        snapshot_id: snap_id,
        result: Ok(WorkbenchIndexOutput {
            source_lang: "en".into(),
            has_more: false,
            skipped_invalid: 0,
            items: vec![WorkbenchCandidateItem {
                lemma: "ephemeral".into(),
                gloss: "短暂的".into(),
                kind: EntryKind::Word,
                cefr: CefrLevel::B2,
            }],
        }),
    });
    assert!(matches!(
        after_idx.as_slice(),
        [Action::MatchWorkbenchRows { .. }]
    ));
    // Closing cancels the in-flight lookup -> Cancelled
    let cancel_acts = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!cancel_acts.is_empty());
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().rows[0].match_state,
        MatchLookupState::Cancelled
    );
    // Reopening restarts MatchWorkbenchRows and does NOT prefetch Checking rows yet
    let reopen_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(matches!(
        reopen_acts.as_slice(),
        [Action::MatchWorkbenchRows { rows, .. }] if rows.len() == 1 && rows[0].1 == "ephemeral"
    ));
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().rows[0].match_state,
        MatchLookupState::Checking
    );

    // 2. Source-only Workbench invalidates on target language change
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.translated_source_gen = 1;
    app.latest_snapshot = Some(TranslationSnapshot {
        id: app.alloc_preview_id(),
        source_text: "ephemeral serendipity".into(),
        translation_text: String::new(),
        target_lang: "en".into(),
        is_partial: false,
        is_complete: false,
    });
    app.explicit_target_lang = Some("en".into());
    app.workbench_cache.as_mut().unwrap().snapshot = app.latest_snapshot.clone().unwrap();
    app.workbench_cache.as_mut().unwrap().rows[0].match_state = MatchLookupState::New;
    app.workbench_cache.as_mut().unwrap().rows[0].match_gen = None;
    app.explicit_target_lang = Some("ja".into());
    assert!(app.is_workbench_stale());
    let after_lang_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(matches!(
        after_lang_acts.as_slice(),
        [Action::StartWorkbenchIndex { target_lang, .. }] if target_lang == "ja"
    ));
    // Close workbench and confirm LoadingInitial shows inline strip without topbar spinner on Translate view
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    if let Some(ref mut wb) = app.workbench_cache {
        wb.page_status = WorkbenchPageStatus::LoadingInitial;
    }
    assert!(app.has_active_spinner());
    assert!(!app.has_topbar_spinner());

    // Workbench uses the configured save keys and Tab only switches narrow panes.
    app.config.keybindings.card_preview.save = KeySpec::char('w');
    app.config.keybindings.card_preview.save_mastered = KeySpec::char('W');
    app.config.keybindings.validate().unwrap();
    app.workbench_cache.as_mut().unwrap().page_status = WorkbenchPageStatus::Idle;
    app.workbench_cache.as_mut().unwrap().rows = vec![
        WorkbenchRow {
            row_id: 1,
            lemma: "ephemeral".into(),
            preview_gloss: "短暂的".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::B2,
            card_state: CardLoadState::Ready(Box::new(sample_wb_card("ephemeral", "短暂的"))),
            stored_card: None,
            matched_sense_id: None,
            existing_senses: vec![],
            source_lang: "en".into(),
            selected: false,
            match_gen: None,
            match_state: MatchLookupState::New,
            save_state: RowSaveState::Idle,
        },
        WorkbenchRow {
            row_id: 2,
            lemma: "serendipity".into(),
            preview_gloss: "意外收获".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::B2,
            card_state: CardLoadState::Ready(Box::new(sample_wb_card("serendipity", "意外收获"))),
            stored_card: None,
            matched_sense_id: None,
            existing_senses: vec![],
            source_lang: "en".into(),
            selected: false,
            match_gen: None,
            match_state: MatchLookupState::New,
            save_state: RowSaveState::Idle,
        },
    ];
    app.workbench_cache.as_mut().unwrap().reindex_rows();
    app.overlay = Some(Overlay::VocabWorkbench);
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    app.workbench_wide = true;
    assert!(app.handle_key(tab).is_empty());
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().narrow_focus,
        WorkbenchFocus::List
    );
    app.workbench_wide = false;
    assert!(app.handle_key(tab).is_empty());
    assert_eq!(
        app.workbench_cache.as_ref().unwrap().narrow_focus,
        WorkbenchFocus::Detail
    );

    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    assert!(!app.has_pending_save());
    let save = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
    assert!(
        matches!(save.as_slice(), [Action::SaveWorkbenchRow { row_id: 1, req, .. }] if req.status == "learning")
    );
    app.in_flight_wb_save = None;
    app.workbench_cache.as_mut().unwrap().cursor = 1;
    let master = app.handle_key(KeyEvent::new(KeyCode::Char('W'), KeyModifiers::SHIFT));
    assert!(
        matches!(master.as_slice(), [Action::SaveWorkbenchRow { row_id: 2, req, .. }] if req.status == "mastered")
    );
    app.in_flight_wb_save = None;

    // 4. Manual card saves use the preview language and sense.
    let mut m = SchemaManifest::bundled();
    m.from_daemon = true;
    app.schema_manifest = m.clone();
    app.config.keybindings.card_preview.save = KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
    app.config.keybindings.card_preview.save_mastered = KeySpec::char('m');
    app.translated_source = "old source".into();
    app.translation_text = "partial...".into();
    app.translated_target_lang = "ja".into();
    app.translation_stream = StreamState::Streaming { job_id: 1 };
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: 901,
        expression: "old".into(),
        source_lang: "en".into(),
        target_lang: "ja".into(),
        manifest: m,
        card: sample_wb_card("old", "旧"),
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));
    // The active translation changes after the preview was generated.
    app.translated_source = "other source".into();
    app.translation_text = "other full".into();
    app.translation_stream = StreamState::Done;
    let save_partial = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match save_partial.as_slice() {
        [Action::SaveEntry { req, .. }] => {
            assert_eq!(req.target_lang, "ja");
            assert_eq!(req.sense.as_ref().unwrap().gloss, "旧");
        }
        other => panic!("expected SaveEntry, got {other:?}"),
    }
}

#[test]
fn rev_tui_v4_delta_guards_prefix_gate_untranslatable_and_toast_isolation() {
    // 1. Streaming sentinel chunks held in PrefixParser are NEVER exposed to y/v/Esc
    let mut app = test_app(InitialCapture {
        text: "asdkjhg".into(),
        auto_translate: true,
        ..Default::default()
    });
    let acts = app.start_initial_translation_if_needed();
    let job1 = match acts.as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("expected StartTranslate, got {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job1,
        chunk: "[[KONYAC_UNTRANSLATABLE]] ".into(),
    });
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job1,
        chunk: "输入为无意义乱码".into(),
    });
    assert!(app.translation_text.is_empty());
    // Pressing 'y' mid-stream warns "No translation to copy" without copying sentinel
    let copy_acts = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(copy_acts.is_empty());
    assert_eq!(app.active_toast().unwrap().text, "No translation to copy");

    // Pressing Esc cancels even a partial sentinel prefix (`[[KONYAC_`) without exposing it
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let job_partial = app.active_translate_job().unwrap();
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job_partial,
        chunk: "[[KONYAC_".into(),
    });
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.translation_text.is_empty());

    // Interrupting after full marker stays Untranslatable and keeps Follow-up blocked
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let job_esc_full = app.active_translate_job().unwrap();
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job_esc_full,
        chunk: "[[KONYAC_UNTRANSLATABLE]] blocked".into(),
    });
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(
        app.translation_stream,
        StreamState::Untranslatable("blocked".into())
    );
    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE))
            .is_empty()
    );
    assert_eq!(app.view, View::Translate);

    // No-space sentinel reason (`]]No recognizable language`) rejects, while literal path passes through
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let job_nospace = app.active_translate_job().unwrap();
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job_nospace,
        chunk: "[[KONYAC_UNTRANSLATABLE]]No recognizable language".into(),
    });
    app.handle_app_event(AppEvent::TranslateDone {
        job_id: job_nospace,
    });
    assert_eq!(
        app.translation_stream,
        StreamState::Untranslatable("No recognizable language".into())
    );
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let job_path = app.active_translate_job().unwrap();
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job_path,
        chunk: "[[KONYAC_UNTRANSLATABLE]]/README.md".into(),
    });
    app.handle_app_event(AppEvent::TranslateDone { job_id: job_path });
    assert_eq!(app.translation_text, "[[KONYAC_UNTRANSLATABLE]]/README.md");
    assert_eq!(app.translation_stream, StreamState::Done);
    app.history.clear();

    // Restart and let Done complete -> transitions cleanly to StreamState::Untranslatable without history
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let job2 = app.active_translate_job().unwrap();
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: job2,
        chunk: "  [[KONYAC_UNTRANSLATABLE]] 输入为乱码".into(),
    });
    app.handle_app_event(AppEvent::TranslateDone { job_id: job2 });
    assert_eq!(
        app.translation_stream,
        StreamState::Untranslatable("输入为乱码".into())
    );
    assert!(app.history.is_empty());

    // 2. Editing draft after rejection keeps Follow-up blocked AND blocks symbol-only Workbench
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('!'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let fu_acts = app.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
    assert!(fu_acts.is_empty());
    assert_eq!(app.view, View::Translate);
    assert_eq!(
        app.active_toast().unwrap().text,
        "Cannot start follow-up for untranslatable input"
    );
    app.source_text = "!!!!".into();
    let wb_acts = app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(wb_acts.is_empty());
    assert!(app.overlay.is_none());

    // Closing Workbench cancels queued card loads and prunes the cancellation toast.
    let mut app_q = test_app(InitialCapture {
        text: "ephemeral".into(),
        ..Default::default()
    });
    mark_vocabd_ready(&mut app_q);
    app_q.set_mode(Mode::Normal);
    app_q.toast = None;
    let _ = app_q.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    let wb = app_q.workbench_cache.as_mut().unwrap();
    let snap_id = wb.snapshot.id;
    wb.snapshot.is_partial = false;
    wb.snapshot.is_complete = true;
    wb.snapshot.translation_text = "短暂的".into();
    wb.push_row(WorkbenchRow {
        row_id: 10,
        lemma: "ephemeral".into(),
        preview_gloss: "短暂的".into(),
        kind: EntryKind::Word,
        cefr: CefrLevel::B2,
        card_state: CardLoadState::Loading { job_id: 777 },
        stored_card: None,
        matched_sense_id: None,
        existing_senses: vec![],
        source_lang: "en".into(),
        selected: false,
        match_gen: None,
        match_state: MatchLookupState::New,
        save_state: RowSaveState::Idle,
    });
    app_q.pending_save_after_load.insert(
        (snap_id, 10),
        (app_q.schema_manifest.clone(), "learning".into()),
    );
    assert!(
        app_q
            .handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))
            .is_empty()
    );
    assert!(matches!(app_q.overlay, Some(Overlay::VocabWorkbench)));
    let close = app_q.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(close.iter().any(|a| matches!(a, Action::CancelJob(777))));
    assert!(app_q.overlay.is_none());
    assert!(app_q.active_toast().is_none());

    // Deferred save write-block while ManualPhrase is open does NOT appear in ManualPhrase
    app_q.latest_snapshot.as_mut().unwrap().is_partial = true;
    app_q.workbench_cache.as_mut().unwrap().snapshot.is_partial = true;
    app_q.workbench_cache.as_mut().unwrap().rows[0].card_state =
        CardLoadState::Loading { job_id: 778 };
    app_q.pending_save_after_load.insert(
        (snap_id, 10),
        (app_q.schema_manifest.clone(), "learning".into()),
    );
    app_q.overlay = Some(Overlay::ManualPhrase {
        input: "test".into(),
        cursor: 4,
    });
    app_q.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: 778,
        snapshot_id: snap_id,
        row_id: 10,
        result: Ok(ParsedCardResult {
            card: sample_wb_card("ephemeral", "短暂的"),
            matched_sense_id: None,
        }),
    });
    assert!(matches!(app_q.overlay, Some(Overlay::ManualPhrase { .. })));
    assert!(app_q.active_toast().is_none());

    // Deferred save fetch failure while ManualPhrase is open also does NOT leak into ManualPhrase
    app_q.workbench_cache.as_mut().unwrap().rows[0].card_state =
        CardLoadState::Loading { job_id: 779 };
    app_q.pending_save_after_load.insert(
        (snap_id, 10),
        (app_q.schema_manifest.clone(), "learning".into()),
    );
    app_q.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: 779,
        snapshot_id: snap_id,
        row_id: 10,
        result: Err("upstream failure".into()),
    });
    assert!(matches!(app_q.overlay, Some(Overlay::ManualPhrase { .. })));
    assert!(app_q.active_toast().is_none());

    // Active ManualPhrase toast is NOT erased when deferred Workbench fetch fails
    app_q.workbench_cache.as_mut().unwrap().rows[0].card_state =
        CardLoadState::Loading { job_id: 780 };
    app_q.pending_save_after_load.insert(
        (snap_id, 10),
        (app_q.schema_manifest.clone(), "learning".into()),
    );
    app_q.set_toast(ToastKind::Warning, "Enter a word or phrase to preview");
    app_q.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: 780,
        snapshot_id: snap_id,
        row_id: 10,
        result: Err("upstream failure".into()),
    });
    assert_eq!(
        app_q.active_toast().unwrap().text,
        "Enter a word or phrase to preview"
    );
}

#[test]
fn errors_do_not_duplicate_between_inline_surface_and_toast() {
    // 1. Empty Result card TranslateError stays inline only; mid-stream TranslateError triggers toast.
    let mut app = test_app(InitialCapture {
        text: "hello".into(),
        auto_translate: true,
        ..Default::default()
    });
    let j1 = match app.start_initial_translation_if_needed().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateError {
        job_id: j1,
        error: "daemon offline".into(),
    });
    assert_eq!(
        app.translation_stream,
        StreamState::Error("daemon offline".into())
    );
    assert!(app.active_toast().is_none());

    let j2 = match app.trigger_translation().as_slice() {
        [Action::StartTranslate { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::TranslateChunk {
        job_id: j2,
        chunk: "你好".into(),
    });
    app.handle_app_event(AppEvent::TranslateError {
        job_id: j2,
        error: "stream broke".into(),
    });
    assert_eq!(app.active_toast().unwrap().text, "stream broke");
    app.toast = None;

    // 2. Active Followup view error attaches inline to the turn without a duplicate toast.
    app.view = View::Followup;
    app.translate_followup.turns.push(FollowupTurn {
        question: "why?".into(),
        answer: String::new(),
        complete: false,
        error: None,
        rev: 0,
    });
    app.translate_followup.active_job = Some(55);
    app.handle_app_event(AppEvent::FollowupError {
        job_id: 55,
        error: "followup timeout".into(),
    });
    assert_eq!(
        app.translate_followup.turns[0].error.as_deref(),
        Some("followup timeout")
    );
    assert!(app.active_toast().is_none());

    // 3. Empty Workbench extraction failure renders inline without a modal toast.
    app.view = View::Translate;
    app.translated_source = "hello world".into();
    app.latest_snapshot = Some(TranslationSnapshot {
        id: 7,
        source_text: "hello world".into(),
        translation_text: "你好世界".into(),
        target_lang: "zh-CN".into(),
        is_partial: false,
        is_complete: true,
    });
    let wb_job = match app.open_vocab_workbench().as_slice() {
        [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: wb_job,
        snapshot_id: 7,
        result: Err("extract timed out".into()),
    });
    assert!(app.active_toast().is_none());

    // 4. Focused Workbench card failure renders in detail pane without a duplicate modal toast.
    app.workbench_cache = None;
    let wb_job2 = match app.open_vocab_workbench().as_slice() {
        [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        other => panic!("unexpected: {other:?}"),
    };
    let actions = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: wb_job2,
        snapshot_id: 7,
        result: Ok(WorkbenchIndexOutput {
            source_lang: "en".into(),
            has_more: false,
            items: vec![WorkbenchCandidateItem {
                lemma: "hello".into(),
                gloss: "你好".into(),
                kind: EntryKind::Word,
                cefr: CefrLevel::A1,
            }],
            skipped_invalid: 0,
        }),
    });
    let [
        Action::MatchWorkbenchRows {
            match_gen, rows, ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}")
    };
    app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
        snapshot_id: 7,
        match_gen: *match_gen,
        results: vec![(rows[0].0, Ok(None))],
    });
    let card_job = match app.workbench_cache.as_ref().unwrap().rows[0].card_state {
        CardLoadState::Loading { job_id } => job_id,
        ref other => panic!("expected loading card, got {other:?}"),
    };
    let row_id = app.workbench_cache.as_ref().unwrap().rows[0].row_id;
    app.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: card_job,
        snapshot_id: 7,
        row_id,
        result: Err("card error".into()),
    });
    assert!(app.active_toast().is_none());

    // 5. Open CardPreview save failure shows inline without toast; closed CardPreview falls back to toast.
    let save_target = SaveTarget::Entry(build_create_entry_request(
        &sample_wb_card("hello", "你好"),
        "en",
        "zh-CN",
        "learning",
    ));
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: 301,
        expression: "hello".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: SchemaManifest::bundled(),
        card: sample_wb_card("hello", "你好"),
        matched_sense_id: None,
        existing_matches: Vec::new(),
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Saving {
            idempotency_key: "k-inline".into(),
            target: save_target.clone(),
        },
    })));
    app.pending_save = Some(PendingSave {
        job_id: 901,
        preview_id: 301,
        idempotency_key: "k-inline".into(),
        target: save_target.clone(),
    });
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: 901,
        result: Err(VocabClientError::AmbiguousWrite("save timeout".into())),
    });
    assert!(app.active_toast().is_none());

    app.overlay = None;
    app.pending_save = Some(PendingSave {
        job_id: 902,
        preview_id: 302,
        idempotency_key: "k-closed".into(),
        target: save_target,
    });
    app.handle_app_event(AppEvent::EntrySaved {
        job_id: 902,
        result: Err(VocabClientError::AmbiguousWrite("bg save timeout".into())),
    });
    assert!(app.active_toast().unwrap().text.contains("bg save timeout"));
}

#[test]
fn mouse_scroll_and_click_interactions_cover_views_and_overlays() {
    use crate::client::vocabd::{
        DueCard, EntrySummary, RatingPreview, RatingPreviews, ReviewPhase,
    };

    let mouse_click = |column, row| MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let mouse_scroll = |down, column, row| MouseEvent {
        kind: if down {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        },
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };

    let mut app = test_app(InitialCapture::default());
    mark_vocabd_ready(&mut app);
    app.output_max_scroll = 10;

    let hit_map = HitMap {
        tabs: vec![
            (Rect::new(0, 0, 10, 1), View::Translate),
            (Rect::new(11, 0, 10, 1), View::Wordbook),
            (Rect::new(22, 0, 10, 1), View::Review),
        ],
        translate_source: Some(Rect::new(0, 2, 40, 10)),
        translate_output: Some(Rect::new(41, 2, 40, 10)),
        wordbook_search: Some(Rect::new(0, 2, 30, 1)),
        wordbook_list: Some(ListHitArea {
            rect: Rect::new(0, 3, 30, 5),
            first_row: 0,
            row_count: 2,
        }),
        wordbook_detail: Some(Rect::new(31, 2, 50, 12)),
        review_card: Some(Rect::new(0, 2, 80, 12)),
        review_ratings: vec![(Rect::new(2, 12, 12, 1), 1), (Rect::new(16, 12, 12, 1), 3)],
        overlay_scroll: Some(Rect::new(10, 4, 60, 10)),
        overlay_list: Some(ListHitArea {
            rect: Rect::new(10, 4, 40, 6),
            first_row: 0,
            row_count: 3,
        }),
        ..Default::default()
    };

    // Translate: click output switches to Normal; scroll clamps; click source returns to Insert.
    assert_eq!(app.mode, Mode::Insert);
    app.handle_mouse(mouse_click(45, 5), &hit_map);
    assert_eq!(app.mode, Mode::Normal);
    app.handle_mouse(mouse_scroll(true, 45, 5), &hit_map);
    assert_eq!(app.output_scroll, 3);
    app.handle_mouse(mouse_scroll(false, 45, 5), &hit_map);
    assert_eq!(app.output_scroll, 0);
    app.handle_mouse(mouse_click(5, 5), &hit_map);
    assert_eq!(app.mode, Mode::Insert);

    // Clicking tab switches to Wordbook, search focus toggles, row click/scroll selects entries.
    app.handle_mouse(mouse_click(12, 0), &hit_map);
    assert_eq!(app.view, View::Wordbook);
    app.vocab.entries = (1..=2)
        .map(|idx| EntrySummary {
            id: format!("entry-{idx}"),
            revision: 1,
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            lemma: format!("word-{idx}"),
            kind: EntryKind::Word,
            phonetic: None,
            status: EntryStatus::Learning,
            tags: Vec::new(),
            lookup_count: 1,
            sense_count: 1,
            tip_count: 0,
            primary_gloss: Some(format!("gloss {idx}")),
            review_state: ReviewPhase::New,
            due_at: None,
            updated_at: idx as i64,
        })
        .collect();
    app.handle_mouse(mouse_click(5, 2), &hit_map);
    assert!(app.vocab.search_focused);
    let actions = app.handle_mouse(mouse_click(5, 4), &hit_map);
    assert!(!app.vocab.search_focused);
    assert_eq!(app.vocab.selected, 1);
    assert!(matches!(actions.as_slice(), [Action::Vocab(_)]));
    app.handle_mouse(mouse_scroll(false, 5, 4), &hit_map);
    assert_eq!(app.vocab.selected, 0);
    app.vocab.detail_max_scroll = 9;
    app.handle_mouse(mouse_scroll(true, 40, 5), &hit_map);
    assert_eq!(app.vocab.detail_scroll, 3);

    // Review: click tab, click card to reveal, click rating 3 -> submits Good.
    let preview = |rating| RatingPreview {
        rating,
        next_state: ReviewPhase::Learning,
        next_due_at: 0,
        interval_days: 0,
    };
    app.vocab.due_loading = false;
    app.vocab.due = Some(DueCard {
        entry: word_entry(1),
        previews: RatingPreviews {
            again: preview(ReviewRating::Again),
            hard: preview(ReviewRating::Hard),
            good: preview(ReviewRating::Good),
            easy: preview(ReviewRating::Easy),
        },
    });
    app.vocab.review = ReviewUiState::Hidden;
    app.handle_mouse(mouse_click(25, 0), &hit_map);
    assert_eq!(app.view, View::Review);
    app.handle_mouse(mouse_click(10, 5), &hit_map);
    assert!(matches!(app.vocab.review, ReviewUiState::Revealed));
    let rate_actions = app.handle_mouse(mouse_click(18, 12), &hit_map);
    assert!(matches!(
        rate_actions.as_slice(),
        [Action::Vocab(req)] if matches!(
            req.as_ref(),
            VocabRequest::Rate(in_flight) if in_flight.request.rating == ReviewRating::Good
        )
    ));

    // Overlays: Help scrolls with wheel and CommandPalette TargetLang selects clicked row.
    app.overlay = Some(Overlay::Help { scroll: 0 });
    app.help_max_scroll = 5;
    app.handle_mouse(mouse_scroll(true, 20, 6), &hit_map);
    assert_eq!(
        app.overlay.as_ref().and_then(|ov| match ov {
            Overlay::Help { scroll } => Some(*scroll),
            _ => None,
        }),
        Some(3)
    );
    app.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
        screen: PaletteScreen::TargetLang,
        root_cursor: 0,
        cursor: 0,
        custom_lang: String::new(),
        custom_lang_cursor: 0,
    }));
    app.handle_mouse(mouse_click(15, 6), &hit_map);
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::CommandPalette(pal)) if pal.cursor == 2
    ));
}

#[test]
fn workbench_covered_detection_via_matched_sense_id_and_gloss_fallback() {
    use crate::client::vocabd::EntrySenseDetail;
    use crate::schemas::ParsedCardResult;

    for (use_matched_id, card_gloss) in [
        (true, "（随编程语言工具链提供的）集成包管理器"),
        (false, "（软件工具）包管理器"),
    ] {
        let mut app = test_app(InitialCapture {
            text: "Cargo is Rust's package manager.".into(),
            ..Default::default()
        });
        mark_vocabd_ready(&mut app);
        app.set_mode(Mode::Normal);
        app.translation_text = "Cargo 是 Rust 的包管理器。".into();
        app.latest_snapshot = Some(TranslationSnapshot {
            id: 42,
            source_text: "Cargo is Rust's package manager.".into(),
            translation_text: "Cargo 是 Rust 的包管理器。".into(),
            target_lang: "zh-CN".into(),
            is_partial: false,
            is_complete: true,
        });

        let open_acts = vocab_key(&mut app, KeyCode::Char('v'));
        let job_idx = match open_acts.as_slice() {
            [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
            other => panic!("expected StartWorkbenchIndex, got {other:?}"),
        };
        let snapshot_id = app.workbench_cache.as_ref().unwrap().snapshot.id;
        let match_acts = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
            job_id: job_idx,
            snapshot_id,
            result: Ok(WorkbenchIndexOutput {
                source_lang: "en".into(),
                has_more: false,
                skipped_invalid: 0,
                items: vec![WorkbenchCandidateItem {
                    lemma: "package manager".into(),
                    gloss: "集成构建包管理".into(),
                    kind: EntryKind::Term,
                    cefr: CefrLevel::B2,
                }],
            }),
        });
        let [
            Action::MatchWorkbenchRows {
                match_gen, rows, ..
            },
        ] = match_acts.as_slice()
        else {
            panic!("expected MatchWorkbenchRows, got {match_acts:?}");
        };
        let row_id = rows[0].0;

        let stored = EntryDetail {
            id: "pm-entry".into(),
            lemma: "package manager".into(),
            kind: "term".into(),
            status: "learning".into(),
            senses: vec![EntrySenseDetail {
                id: "pm-sense-1".into(),
                pos: "n.".into(),
                gloss: "包管理器".into(),
                definition: "stored canonical definition".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let loaded_acts = app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
            snapshot_id,
            match_gen: *match_gen,
            results: vec![(row_id, Ok(Some(stored)))],
        });
        let [
            Action::FetchWorkbenchCard {
                job_id: card_job,
                new_lemma: false,
                existing_senses,
                ..
            },
        ] = loaded_acts.as_slice()
        else {
            panic!("expected FetchWorkbenchCard, got {loaded_acts:?}");
        };
        assert_eq!(existing_senses.len(), 1);
        assert_eq!(existing_senses[0].0, "pm-sense-1");

        // Trigger a deferred Enter save while card is loading and toggle selection on.
        app.workbench_cache.as_mut().unwrap().rows[0].selected = true;
        assert!(vocab_key(&mut app, KeyCode::Enter).is_empty());
        assert!(app.has_pending_save());

        let mut incoming_card = sample_wb_card("package manager", card_gloss);
        incoming_card.definition = "newly generated definition".into();
        let after_card = app.handle_app_event(AppEvent::WorkbenchCardLoaded {
            job_id: *card_job,
            snapshot_id,
            row_id,
            result: Ok(ParsedCardResult {
                card: incoming_card,
                matched_sense_id: use_matched_id.then(|| "pm-sense-1".into()),
            }),
        });
        assert!(
            after_card.is_empty(),
            "covered sense must cancel deferred save: {after_card:?}"
        );
        let row = &app.workbench_cache.as_ref().unwrap().rows[0];
        assert!(matches!(row.match_state, MatchLookupState::Covered { .. }));
        assert_eq!(row.matched_sense_id.as_deref(), Some("pm-sense-1"));
        assert!(!row.selected);
        assert!(matches!(
            &row.card_state,
            CardLoadState::Ready(c) if c.definition == "stored canonical definition"
        ));
        assert_eq!(
            app.active_toast().map(|t| t.text.as_str()),
            Some("This sense is already saved")
        );
    }
}

#[test]
fn explicit_retries_set_no_cache_across_workbench_and_translate() {
    let mut app = test_app(InitialCapture {
        text: "resilient".into(),
        ..Default::default()
    });
    app.set_mode(Mode::Normal);

    // 1. Retranslate ('r') in Translate Normal mode bypasses cache.
    let re_acts = vocab_key(&mut app, KeyCode::Char('r'));
    assert!(matches!(
        re_acts.as_slice(),
        [Action::StartTranslate { req, .. }] if req.no_cache
    ));

    // 2. Retrying failed Workbench index ('r') sets bypass_cache: true.
    app.translation_text = "有韧性的".into();
    app.latest_snapshot = Some(TranslationSnapshot {
        id: 77,
        source_text: "resilient".into(),
        translation_text: "有韧性的".into(),
        target_lang: "zh-CN".into(),
        is_partial: false,
        is_complete: true,
    });
    let open_acts = vocab_key(&mut app, KeyCode::Char('v'));
    let [
        Action::StartWorkbenchIndex {
            job_id: job1,
            snapshot_id,
            bypass_cache: false,
            ..
        },
    ] = open_acts.as_slice()
    else {
        panic!("expected initial StartWorkbenchIndex with bypass_cache=false, got {open_acts:?}");
    };
    app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: *job1,
        snapshot_id: *snapshot_id,
        result: Err("Invalid workbench index".into()),
    });
    let retry_idx = vocab_key(&mut app, KeyCode::Char('r'));
    assert!(matches!(
        retry_idx.as_slice(),
        [Action::StartWorkbenchIndex {
            bypass_cache: true,
            ..
        }]
    ));

    // 3. Retrying a failed Workbench card ('r') sets bypass_cache: true.
    let job2 = match retry_idx.as_slice() {
        [Action::StartWorkbenchIndex { job_id, .. }] => *job_id,
        _ => unreachable!(),
    };
    let match_acts = app.handle_app_event(AppEvent::WorkbenchIndexLoaded {
        job_id: job2,
        snapshot_id: *snapshot_id,
        result: Ok(WorkbenchIndexOutput {
            source_lang: "en".into(),
            has_more: false,
            skipped_invalid: 0,
            items: vec![WorkbenchCandidateItem {
                lemma: "resilient".into(),
                gloss: "有韧性的".into(),
                kind: EntryKind::Word,
                cefr: CefrLevel::B2,
            }],
        }),
    });
    let [
        Action::MatchWorkbenchRows {
            match_gen, rows, ..
        },
    ] = match_acts.as_slice()
    else {
        panic!("expected MatchWorkbenchRows, got {match_acts:?}");
    };
    let fetch_acts = app.handle_app_event(AppEvent::WorkbenchMatchesLoaded {
        snapshot_id: *snapshot_id,
        match_gen: *match_gen,
        results: vec![(rows[0].0, Ok(None))],
    });
    let [
        Action::FetchWorkbenchCard {
            job_id: card_job,
            row_id,
            bypass_cache: false,
            ..
        },
    ] = fetch_acts.as_slice()
    else {
        panic!("expected initial FetchWorkbenchCard with bypass_cache=false, got {fetch_acts:?}");
    };
    app.handle_app_event(AppEvent::WorkbenchCardLoaded {
        job_id: *card_job,
        snapshot_id: *snapshot_id,
        row_id: *row_id,
        result: Err("Invalid vocabulary card JSON".into()),
    });
    let retry_card = vocab_key(&mut app, KeyCode::Char('r'));
    assert!(matches!(
        retry_card.as_slice(),
        [Action::FetchWorkbenchCard {
            bypass_cache: true,
            ..
        }]
    ));
}

#[test]
fn tip_preview_inline_edit_updates_kind_title_content_and_respects_esc_and_locks() {
    let mut app = test_app(InitialCapture::default());
    mark_vocabd_ready(&mut app);

    let pid = app.alloc_preview_id();
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
        preview_id: pid,
        tip: ExtractTipOutput {
            target_lemma: "ubiquitous".into(),
            kind: TipKind::Note,
            title: "Original title".into(),
            content: "Original line".into(),
        },
        targets: vec![TipAttachTarget::ExistingEntry {
            entry_id: "entry-1".into(),
            lemma: "ubiquitous".into(),
            status: "learning".into(),
            source_lang: "en".into(),
            glosses: vec!["无处不在".into()],
        }],
        selected_target: 0,
        source_text: "AI is ubiquitous.".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: app.schema_manifest.clone(),
        scroll: 2,
        edit_rev: 0,
        editing: None,
        save_state: SaveState::Idle,
    })));

    // 1. Pressing 'e' enters inline edit mode (starting on Content); Esc cancels cleanly.
    vocab_key(&mut app, KeyCode::Char('e'));
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::TipPreview(s)) if matches!(
            s.as_ref(),
            TipPreviewState::Ready { editing: Some(_), .. }
        )
    ));
    app.handle_paste(" discarded".into());
    vocab_key(&mut app, KeyCode::Esc);
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::TipPreview(s)) if matches!(
            s.as_ref(),
            TipPreviewState::Ready {
                tip,
                editing: None,
                edit_rev: 0,
                ..
            } if tip.content == "Original line"
        )
    ));

    // 2. Enter edit mode again, edit Content (Enter newline + paste), Tab to Kind -> cycle, Tab to Title -> replace, Ctrl+S applies.
    vocab_key(&mut app, KeyCode::Char('e'));
    vocab_key(&mut app, KeyCode::Enter);
    app.handle_text_input("- bullet 1".into());
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    // Content -> Kind
    vocab_key(&mut app, KeyCode::Right);
    vocab_key(&mut app, KeyCode::Right); // Note -> Mnemonic -> Etymology
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    // Kind -> Title: Ctrl+U clears existing title, then insert new title
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    app.handle_paste("Root: ubique".into());

    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::TipPreview(s)) if matches!(
            s.as_ref(),
            TipPreviewState::Ready {
                tip,
                editing: None,
                edit_rev: 1,
                scroll: 0,
                ..
            } if tip.kind == TipKind::Etymology
                && tip.title == "Root: ubique"
                && tip.content == "Original line\n- bullet 1"
        )
    ));

    // 3. Empty content cannot be applied.
    vocab_key(&mut app, KeyCode::Char('e'));
    if let Some(Overlay::TipPreview(s)) = &mut app.overlay
        && let TipPreviewState::Ready {
            editing: Some(edit),
            ..
        } = s.as_mut()
    {
        edit.field = TipEditField::Content;
        edit.content.clear();
        edit.content_cursor = 0;
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::TipPreview(s)) if matches!(
            s.as_ref(),
            TipPreviewState::Ready { editing: Some(_), .. }
        )
    ));
    assert_eq!(
        app.active_toast().map(|t| t.text.as_str()),
        Some("Tip content cannot be empty")
    );
    vocab_key(&mut app, KeyCode::Esc);

    // 4. Saving sends the edited tip fields and locks out further 'e' edits while Saving.
    let save_acts = vocab_key(&mut app, KeyCode::Enter);
    assert!(matches!(
        save_acts.as_slice(),
        [Action::SaveTipAttach { req, .. }]
            if req.kind == "etymology"
                && req.title.as_deref() == Some("Root: ubique")
                && req.content == "Original line\n- bullet 1"
    ));
    vocab_key(&mut app, KeyCode::Char('e'));
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::TipPreview(s)) if matches!(
            s.as_ref(),
            TipPreviewState::Ready { editing: None, .. }
        )
    ));
}
