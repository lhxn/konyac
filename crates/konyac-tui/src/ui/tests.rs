use super::*;
use crate::app::{
    AppEvent, CardLoadState, CardPreviewState, CommandPaletteState, FollowupTurn,
    HistoryOverlayState, MatchLookupState, Overlay, OverlayKind, PaletteScreen, RowSaveState,
    SaveState, SaveTarget, StreamState, TipAttachTarget, TipPreviewState, ToastKind, ToastScope,
    TranslationSnapshot, VocabWorkbenchState, WorkbenchFocus, WorkbenchPageStatus, WorkbenchRow,
};
use crate::cli::{Cli, InitialCapture};
use crate::config::{CefrLevel, IconMode, ThemeMode, TuiConfig};
use crate::history::HistoryEntry;
use crate::keymap::KeySpec;
use crate::schemas::{
    EntryKind, ExtractTipOutput, SchemaManifest, TipKind, VocabCardOutput, VocabSenseOutput,
};
use clap::Parser;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use unicode_width::UnicodeWidthStr;

fn render_with_ui(
    app: &mut App,
    ui: &mut UiState,
    w: u16,
    h: u16,
) -> (Vec<String>, Option<(u16, u16)>) {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|f| {
            render(f, app, ui);
        })
        .unwrap();
    app.sync_ui_metrics(&ui.metrics);
    let cursor_pos = terminal.get_cursor_position().ok().map(|p| (p.x, p.y));
    let buf = terminal.backend().buffer();
    let mut rows = Vec::with_capacity(h as usize);
    for y in 0..h {
        let mut row = String::new();
        let mut x = 0u16;
        while x < w {
            let sym = buf[(x, y)].symbol();
            row.push_str(sym);
            x += sym.width().max(1) as u16;
        }
        rows.push(row);
    }
    (rows, cursor_pos)
}

fn render_to_strings(app: &mut App, w: u16, h: u16) -> (Vec<String>, Option<(u16, u16)>) {
    let mut ui = UiState::default();
    render_with_ui(app, &mut ui, w, h)
}

fn sample_card(lemma: &str, gloss: &str) -> VocabCardOutput {
    VocabCardOutput {
        extra_senses: Vec::new(),
        lemma: lemma.into(),
        kind: EntryKind::Word,
        phonetic: "/test/".into(),
        pos: "n.".into(),
        gloss: gloss.into(),
        definition: "test definition".into(),
        usage_note: "".into(),
        collocations: vec![],
        examples: vec![],
        forms: vec![],
    }
}

#[test]
fn editor_and_followup_renders_reuse_stable_layouts_and_turn_rows() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let mut ui = UiState::default();
    app.source_text = "e\u{301}中文".into();
    let source = render_with_ui(&mut app, &mut ui, 100, 24).0.join("\n");
    assert!(source.contains("3c"));
    let editor = ui
        .source_editor_cache
        .as_ref()
        .unwrap()
        .layout
        .lines()
        .as_ptr();
    app.source_cursor = 1;
    render_with_ui(&mut app, &mut ui, 100, 24);
    assert_eq!(
        ui.source_editor_cache
            .as_ref()
            .unwrap()
            .layout
            .lines()
            .as_ptr(),
        editor
    );

    app.view = View::Followup;
    app.translate_followup.input = "next question".into();
    app.translate_followup.turns = vec![
        FollowupTurn {
            question: "First?".into(),
            answer: "First answer".into(),
            complete: true,
            error: None,
            rev: 0,
        },
        FollowupTurn {
            question: "Second?".into(),
            answer: "Second".into(),
            complete: false,
            error: None,
            rev: 0,
        },
    ];
    app.translate_followup.active_job = Some(7);
    render_with_ui(&mut app, &mut ui, 90, 24);
    let editor = ui
        .followup_editor_cache
        .as_ref()
        .unwrap()
        .layout
        .lines()
        .as_ptr();
    let first_turn = ui.followup_render_cache.turns[0].text.lines.as_ptr();
    let first_range = ui.followup_render_cache.turn_ranges[0];
    app.translate_followup.selected = 1;
    app.translate_followup.cursor = 2;
    app.spinner_tick += 1;
    app.handle_app_event(AppEvent::FollowupChunk {
        job_id: 7,
        chunk: " answer".into(),
    });
    let result = render_with_ui(&mut app, &mut ui, 90, 24).0.join("\n");
    assert!(result.contains("Second answer"));
    assert_eq!(
        ui.followup_editor_cache
            .as_ref()
            .unwrap()
            .layout
            .lines()
            .as_ptr(),
        editor
    );
    assert_eq!(
        ui.followup_render_cache.turns[0].text.lines.as_ptr(),
        first_turn
    );
    assert_eq!(ui.followup_render_cache.turn_ranges[0], first_range);
}

#[test]
fn renders_narrow_wide_breakpoints_icon_modes_and_reclaims_toast_row() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.konyac_online = true;
    app.source_text = "hello\t世界\ne\u{0301}👍".into();
    app.source_cursor = 9;

    let (rows_tiny, _) = render_to_strings(&mut app, 40, 12);
    assert!(rows_tiny[0].contains("INSERT"));
    assert!(rows_tiny[11].contains("Esc"));

    let (stacked, _) = render_to_strings(&mut app, 89, 20);
    let (side_by_side, _) = render_to_strings(&mut app, 90, 20);
    assert!(
        stacked.iter().any(|r| r.contains("Source"))
            && stacked.iter().any(|r| r.contains("Result"))
    );
    assert!(side_by_side[1].contains("Source") && side_by_side[1].contains("Result"));

    app.config.icons = IconMode::Ascii;
    let (rows_ascii, _) = render_to_strings(&mut app, 80, 16);
    assert!(rows_ascii[1].contains('┌') && rows_ascii[1].contains("S "));
    app.config.icons = IconMode::Unicode;
    let (rows_uni, _) = render_to_strings(&mut app, 80, 16);
    assert!(rows_uni.join("\n").contains("╭"));
    app.config.icons = IconMode::Nerd;

    let (before, _) = render_to_strings(&mut app, 80, 15);
    app.set_toast(ToastKind::Info, "Copied!");
    let (rows_toast, _) = render_to_strings(&mut app, 80, 15);
    assert!(rows_toast[14].contains("Copied!"));
    assert!(!rows_toast[14].contains("[Esc]"));
    assert_eq!(rows_toast[..14], before[..14]);

    assert!(
        app.clear_expired_toast(std::time::Instant::now() + std::time::Duration::from_secs(10))
    );
    let (rows_no_toast, _) = render_to_strings(&mut app, 80, 15);
    assert_eq!(rows_no_toast, before);
}

#[test]
fn workbench_toast_stays_inside_modal_and_is_pruned_on_close() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.config.icons = IconMode::Ascii;
    app.set_mode(Mode::Normal);
    app.source_text = "source text".into();
    app.set_toast(ToastKind::Info, "Parent-only toast");
    app.open_vocab_workbench();
    assert!(matches!(app.overlay, Some(Overlay::VocabWorkbench)));
    assert!(app.active_toast().is_none());

    let (before, _) = render_to_strings(&mut app, 100, 30);
    let modal_screen = before.join("\n");
    assert!(!modal_screen.contains("Parent-only toast"));

    assert!(
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .is_empty()
    );
    let toast = app.active_toast().unwrap();
    assert_eq!(
        toast.scope,
        ToastScope::Overlay(OverlayKind::VocabWorkbench)
    );
    assert!(toast.text.contains("No vocabulary items"));

    let (with_toast, _) = render_to_strings(&mut app, 100, 30);
    let popup_top = with_toast
        .iter()
        .position(|row| row.contains("Vocab Workbench"))
        .unwrap();
    let popup_left = with_toast[popup_top]
        .chars()
        .position(|ch| ch == '┌')
        .unwrap();
    let popup_right = with_toast[popup_top]
        .chars()
        .position(|ch| ch == '┐')
        .unwrap();
    let popup_bottom = with_toast
        .iter()
        .rposition(|row| {
            row.chars().nth(popup_left) == Some('└') && row.chars().nth(popup_right) == Some('┘')
        })
        .unwrap();
    let toast_y = with_toast
        .iter()
        .position(|row| row.contains("No vocabulary items"))
        .unwrap();
    assert_eq!(toast_y, popup_bottom - 1);
    assert!(before[toast_y].contains("Esc Close"));
    assert!(!with_toast[toast_y].contains("Esc Close"));
    assert_eq!(&with_toast[popup_bottom + 1..], &before[popup_bottom + 1..]);

    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.overlay.is_none());
    assert!(app.toast.is_none());
    let (closed, _) = render_to_strings(&mut app, 100, 30);
    assert!(!closed.join("\n").contains("No vocabulary items"));
}

#[test]
fn modal_hints_and_help_use_configured_keys() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut cfg = TuiConfig::default();
    cfg.keybindings.global.back = KeySpec::ctrl('w');
    cfg.keybindings.translate_normal.copy = KeySpec::char('c');
    cfg.keybindings.followup_normal.distill_tip = KeySpec::char('t');
    let mut app = App::new(&cli, cfg, InitialCapture::default());
    app.mode = Mode::Normal;

    app.overlay = Some(Overlay::History(HistoryOverlayState::default()));
    let history = render_to_strings(&mut app, 100, 24).0.join("\n");
    assert!(history.contains("Ctrl+W Close"));
    assert!(history.contains("c Copy"));

    app.overlay = Some(Overlay::Help { scroll: 0 });
    let help = render_to_strings(&mut app, 100, 28).0.join("\n");
    assert!(help.contains("?/Ctrl+W Close"));
    assert!(help.contains("Toggle Help"));
    assert!(help.contains("Quit from Translate Normal"));
    assert!(help.contains("Quit from Follow-up Normal"));
    assert!(help.contains("Distill tip"));

    app.overlay = None;
    app.view = View::Followup;
    let followup = render_to_strings(&mut app, 100, 24).0.join("\n");
    assert!(followup.contains("t Distill tip"));
}

#[test]
fn preview_hints_follow_save_readiness_and_target_lock() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let mut ui = UiState::default();

    let target = SaveTarget::TipAttach {
        entry_id: "e1".into(),
        req: crate::client::vocabd::AttachTipRequest {
            sense_id: None,
            kind: "note".into(),
            title: Some("Note".into()),
            content: "Body".into(),
            source: "follow_up".into(),
        },
    };
    let card = |save_state, covered: bool| {
        Overlay::CardPreview(Box::new(CardPreviewState::Ready {
            preview_id: 1,
            expression: "run".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            manifest: SchemaManifest::bundled(),
            card: sample_card("run", "跑"),
            matched_sense_id: covered.then(|| "s1".into()),
            existing_matches: vec![],
            existing_senses: vec![],
            scroll: 0,
            save_state,
        }))
    };
    let tip = |save_state| {
        Overlay::TipPreview(Box::new(TipPreviewState::Ready {
            preview_id: 2,
            tip: ExtractTipOutput {
                kind: TipKind::Note,
                title: "Tip".into(),
                content: "Useful explanation".into(),
                target_lemma: "run".into(),
            },
            targets: vec![
                TipAttachTarget::CreateWithFallbackCard {
                    lemma: "run".into(),
                    source_lang: "en".into(),
                },
                TipAttachTarget::ExistingEntry {
                    entry_id: "e1".into(),
                    lemma: "run".into(),
                    status: "learning".into(),
                    source_lang: "en".into(),
                    glosses: vec!["跑".into()],
                },
            ],
            selected_target: 0,
            source_text: "run".into(),
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            manifest: SchemaManifest::bundled(),
            scroll: 0,
            edit_rev: 0,
            editing: None,
            save_state,
        }))
    };

    app.vocabd_writable = false;
    app.overlay = Some(card(SaveState::Idle, false));
    let offline = render_with_ui(&mut app, &mut ui, 100, 24).0.join("\n");
    assert!(!offline.contains("Enter Save"));
    assert!(offline.contains("Esc Close"));

    app.vocabd_writable = true;
    app.overlay = Some(card(SaveState::Idle, true));
    assert!(
        !render_with_ui(&mut app, &mut ui, 100, 24)
            .0
            .join("\n")
            .contains("Enter Save")
    );

    app.overlay = Some(card(SaveState::Idle, false));
    assert!(
        render_with_ui(&mut app, &mut ui, 100, 24)
            .0
            .join("\n")
            .contains("Enter Save")
    );

    app.overlay = Some(tip(SaveState::Idle));
    let tip_screen = render_with_ui(&mut app, &mut ui, 100, 24).0.join("\n");
    assert!(tip_screen.contains("↑/↓ Target"));
    let cached = ui
        .preview_body_cache
        .as_ref()
        .unwrap()
        .rendered
        .lines
        .as_ptr();
    if let Some(Overlay::TipPreview(state)) = &mut app.overlay
        && let TipPreviewState::Ready {
            selected_target,
            scroll,
            ..
        } = state.as_mut()
    {
        *selected_target = 1;
        *scroll = 1;
    }
    render_with_ui(&mut app, &mut ui, 100, 24);
    assert_eq!(
        ui.preview_body_cache
            .as_ref()
            .unwrap()
            .rendered
            .lines
            .as_ptr(),
        cached
    );

    let saving = SaveState::Saving {
        idempotency_key: "save".into(),
        target: target.clone(),
    };
    for preview in [card(saving.clone(), false), tip(saving)] {
        app.overlay = Some(preview);
        let s = render_with_ui(&mut app, &mut ui, 100, 24).0.join("\n");
        assert!(!s.contains("Esc Close"));
        assert!(!s.contains("Enter Save"));
        assert!(!s.contains("↑/↓ Target"));
    }

    app.overlay = Some(tip(SaveState::Failed {
        idempotency_key: "save".into(),
        target,
        error: "Timed out".into(),
    }));
    let failed = render_with_ui(&mut app, &mut ui, 100, 24).0.join("\n");
    assert!(failed.contains("Enter Save Tip"));
    assert!(failed.contains("Esc Close"));
    assert!(!failed.contains("↑/↓ Target"));
}

#[test]
fn renders_followup_history_help_and_card_preview() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.view = View::Followup;
    app.mode = Mode::Normal;
    app.translated_source = "turn down".into();
    app.translate_followup.turns = (0..6)
        .map(|i| FollowupTurn {
            question: format!("Question {i}"),
            answer: format!("Long line 1 of reply {i}\nLong line 2 of reply {i}"),
            complete: true,
            error: None,
            rev: 0,
        })
        .collect();
    app.translate_followup.selected = 5;

    let (_rows_fu, _) = render_to_strings(&mut app, 76, 16);
    app.ensure_selected_turn_visible();
    let (rows_fu2, _) = render_to_strings(&mut app, 76, 16);
    let followup = rows_fu2.join("\n");
    assert!(followup.contains("Question 5"));
    assert!(followup.contains("Thread"));
    assert!(followup.contains("Ask"));

    app.overlay = Some(Overlay::Help { scroll: 0 });
    let (rows_help_88, _) = render_to_strings(&mut app, 88, 22);
    let help88 = rows_help_88.join("\n");
    assert!(help88.contains("Copy & quit"), "Help clipped:\n{help88}");
    assert!(
        help88.contains("History"),
        "Help missing History:\n{help88}"
    );
    let (rows_help_40, _) = render_to_strings(&mut app, 40, 20);
    assert!(rows_help_40.join("\n").contains("Insert"));

    app.view = View::Translate;
    app.history = vec![HistoryEntry {
        id: "h-1".into(),
        timestamp_secs: crate::history::now_unix_secs(),
        source_text: "ubiquitous network".into(),
        translation_text: "无处不在的网络".into(),
        target_lang: "zh-CN".into(),
        model: Some("gemini-flash".into()),
        followup_turns: vec![("meaning?".into(), "everywhere".into())],
        translation_complete: true,
    }];
    let mut hist_ui = UiState::default();
    app.overlay = Some(Overlay::History(HistoryOverlayState::default()));
    let (rows_hist_wide, _) = render_with_ui(&mut app, &mut hist_ui, 100, 24);
    let hist_wide = rows_hist_wide.join("\n");
    assert!(hist_wide.contains("Translation History"));
    assert!(hist_wide.contains("ubiquitous network"));
    assert!(hist_wide.contains("无处不在的网络"));
    let Some(Overlay::History(mut hist_copy)) = app.overlay.clone() else {
        panic!("expected history");
    };
    hist_copy.refresh_filter(&app);
    let _ = hist_copy.filter_cache.as_ref().unwrap().indices.len();
    let preview = hist_ui
        .history_preview_cache
        .as_ref()
        .unwrap()
        .rendered
        .lines
        .as_ptr();
    if let Some(Overlay::History(hist)) = &mut app.overlay {
        hist.preview_scroll = 1;
    }
    render_with_ui(&mut app, &mut hist_ui, 100, 24);
    assert_eq!(
        hist_ui
            .history_preview_cache
            .as_ref()
            .unwrap()
            .rendered
            .lines
            .as_ptr(),
        preview
    );
    let (rows_hist_60, _) = render_to_strings(&mut app, 60, 18);
    assert!(rows_hist_60.join("\n").contains("ubiquitous"));

    app.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
        screen: PaletteScreen::TargetLang,
        root_cursor: 0,
        cursor: 7,
        custom_lang: "fr-CA".into(),
        custom_lang_cursor: 5,
    }));
    let (rows_pal_custom, _) = render_to_strings(&mut app, 80, 24);
    assert!(rows_pal_custom.join("\n").contains("Custom BCP-47: fr-CA"));
}

#[test]
fn workbench_preserves_index_preview_during_card_load_and_retry() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;
    app.config.icons = IconMode::Ascii;
    app.workbench_cache = Some(VocabWorkbenchState {
        row_indices: std::collections::HashMap::from([(1, 0), (2, 1)]),
        cefr: CefrLevel::B2,
        shown_lemmas: vec!["turn down".into(), "offer".into()],
        snapshot: TranslationSnapshot {
            id: 1,
            source_text: "turn down the offer".into(),
            translation_text: "拒绝了提议".into(),
            target_lang: "zh-CN".into(),
            is_partial: false,
            is_complete: true,
        },
        source_lang: Some("en".into()),
        manifest: SchemaManifest::bundled(),
        rows: vec![
            WorkbenchRow {
                row_id: 1,
                lemma: "turn down".into(),
                kind: EntryKind::PhrasalVerb,
                cefr: CefrLevel::B2,
                source_lang: "en".into(),
                preview_gloss: "decline an offer".into(),
                selected: false,
                card_state: CardLoadState::Idle,
                stored_card: None,
                match_state: MatchLookupState::New,
                matched_sense_id: None,
                existing_senses: Vec::new(),
                match_gen: None,
                save_state: RowSaveState::Idle,
            },
            WorkbenchRow {
                row_id: 2,
                lemma: "offer".into(),
                kind: EntryKind::Word,
                cefr: CefrLevel::B1,
                source_lang: "en".into(),
                preview_gloss: "proposal".into(),
                selected: false,
                card_state: CardLoadState::Idle,
                stored_card: None,
                match_state: MatchLookupState::Checking,
                matched_sense_id: None,
                existing_senses: Vec::new(),
                match_gen: None,
                save_state: RowSaveState::Idle,
            },
        ],
        cursor: 0,
        list_scroll: 0,
        detail_scroll: 0,
        detail_max_scroll: 0,
        narrow_focus: WorkbenchFocus::List,
        has_more: false,
        skipped_invalid: 0,
        completed_initial_fetch: true,
        page_status: WorkbenchPageStatus::Idle,
        active_page_job: None,
    });
    app.overlay = Some(Overlay::VocabWorkbench);

    let (idle, _) = render_to_strings(&mut app, 100, 24);
    let idle = idle.join("\n");
    assert!(idle.contains("turn down  [en · phr.v · B2]") || idle.contains("turn down"));
    assert!(idle.contains("Gloss: decline an offer"));
    assert!(idle.contains("Queued to load…"));

    let save_id = (1, 1);
    app.workbench_cache.as_mut().unwrap().rows[0].card_state = CardLoadState::Loading { job_id: 1 };
    assert!(app.has_active_spinner());
    assert!(!app.has_topbar_spinner());
    let (loading, _) = render_to_strings(&mut app, 100, 24);
    assert!(loading.join("\n").contains("[N]"));
    assert!(loading.join("\n").contains("| Loading vocabulary card…"));
    assert!(!loading[0].contains("| · ->"));

    app.spinner_tick = 1;
    let (next_frame, _) = render_to_strings(&mut app, 100, 24);
    assert!(next_frame.join("\n").contains("/ Loading vocabulary card…"));

    app.pending_save_after_load
        .insert(save_id, (SchemaManifest::bundled(), "learning".into()));
    let (queued, _) = render_to_strings(&mut app, 100, 24);
    assert!(queued.join("\n").contains("[…]"));
    assert!(
        queued
            .join("\n")
            .contains("Queued to save as soon as card loads…")
    );

    app.workbench_cache.as_mut().unwrap().rows[0].card_state = CardLoadState::Failed {
        error: "timed out".into(),
    };
    let (failed, _) = render_to_strings(&mut app, 100, 24);
    let failed = failed.join("\n");
    assert!(failed.contains("[!]"));
    assert!(failed.contains("Card load failed: timed out"));
    assert!(failed.contains("r Retry"));
    assert!(failed.contains("Esc Close"));
    assert!(!app.has_active_spinner());

    app.pending_save_after_load.remove(&save_id);
    app.workbench_cache.as_mut().unwrap().rows[0].card_state =
        CardLoadState::Ready(Box::new(sample_card("turn down", "拒绝")));
    let (ready, _) = render_to_strings(&mut app, 100, 24);
    let ready = ready.join("\n");
    assert!(ready.contains("Vocab Workbench (1/2 cards)"));
    assert!(ready.contains("test definition"));
    assert!(!ready.contains("r Retry"));

    let row = &mut app.workbench_cache.as_mut().unwrap().rows[0];
    row.match_state = MatchLookupState::InWordbook {
        entry_id: "entry-1".into(),
        status: "learning".into(),
    };
    row.existing_senses = vec![("sense-1".into(), "phr. v.".into(), "调低".into())];
    let (distinct, _) = render_to_strings(&mut app, 120, 32);
    let distinct = distinct.join("\n");
    assert!(distinct.contains("[+S]"));
    assert!(distinct.contains("new sense not yet saved"));

    let mut stored = sample_card("turn down", "拒绝");
    stored.extra_senses.push(VocabSenseOutput {
        pos: "phr. v.".into(),
        gloss: "调低".into(),
        definition: "To lower the volume.".into(),
        usage_note: String::new(),
        collocations: Vec::new(),
        examples: Vec::new(),
    });
    let row = &mut app.workbench_cache.as_mut().unwrap().rows[0];
    row.match_state = MatchLookupState::Covered {
        status: "learning".into(),
    };
    row.card_state = CardLoadState::Ready(Box::new(stored));
    let (covered, _) = render_to_strings(&mut app, 150, 32);
    let covered = covered.join("\n");
    assert!(covered.contains("[IN]"));
    assert!(covered.contains("this sense is already saved"));
    assert!(covered.contains("2. [phr. v.] 调低"));

    app.workbench_cache.as_mut().unwrap().rows[0].card_state = CardLoadState::Loading { job_id: 2 };
    app.overlay = None;
    assert!(app.has_active_spinner());
    let (background, _) = render_to_strings(&mut app, 100, 24);
    assert!(background[0].contains(" /"));
}

#[test]
fn overlay_has_its_own_hints_and_dims_the_base_footer() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;

    let (base, _) = render_to_strings(&mut app, 100, 24);
    app.overlay = Some(Overlay::ManualPhrase {
        input: String::new(),
        cursor: 0,
    });
    let (overlay, _) = render_to_strings(&mut app, 100, 24);
    assert_eq!(overlay[23], base[23]);
    assert!(overlay[23].contains("Insert"));
    assert_eq!(overlay.join("\n").matches("Esc Cancel").count(), 1);

    let mut ui = UiState::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    terminal.draw(|frame| render(frame, &app, &mut ui)).unwrap();
    let buffer = terminal.backend().buffer();
    for x in 0..overlay[23].trim_end().width() as u16 {
        let cell = &buffer[(x, 23)];
        assert_eq!(cell.fg, Color::DarkGray);
        assert!(!cell.modifier.contains(ratatui::style::Modifier::BOLD));
    }
}

#[test]
fn topbar_background_covers_the_row_and_preserves_contrast() {
    let cli = Cli::parse_from([
        "konyac-tui",
        "--target-lang",
        "zh-CN",
        "--model",
        "service/模型",
    ]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.config.icons = IconMode::Ascii;
    app.konyac_online = false;
    app.vocabd_online = false;
    app.history = vec![HistoryEntry {
        id: "h-1".into(),
        timestamp_secs: 0,
        source_text: "hello".into(),
        translation_text: "你好".into(),
        target_lang: "zh-CN".into(),
        model: None,
        followup_turns: vec![],
        translation_complete: true,
    }];
    let theme = theme::Theme::resolve(ThemeMode::Dark, app.config.accent_color);

    for (mode, pill, pill_fg, pill_bg) in [
        (Mode::Insert, " I INSERT ", Color::Black, Color::Green),
        (Mode::Normal, " . NORMAL", theme.accent, Color::Reset),
    ] {
        app.mode = mode;
        for width in [18, 100] {
            let mut ui = UiState::default();
            let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
            let drawn = terminal.draw(|frame| render(frame, &app, &mut ui)).unwrap();
            let buffer: &Buffer = drawn.buffer;
            for x in 0..width {
                let cell = &buffer[(x, 0)];
                if x < pill.width() as u16 {
                    assert_eq!(cell.bg, pill_bg, "pill column {x} at width {width}");
                    if mode == Mode::Insert || x < 3 {
                        assert_eq!(cell.fg, pill_fg, "pill fg column {x} at width {width}");
                    } else {
                        assert_eq!(
                            cell.fg, theme.text_secondary,
                            "normal label fg column {x} at width {width}"
                        );
                    }
                    if mode == Mode::Insert || x >= 3 {
                        assert!(cell.modifier.contains(ratatui::style::Modifier::BOLD));
                    }
                } else {
                    assert!(
                        matches!(cell.bg, Color::Reset | Color::DarkGray),
                        "unexpected topbar bg {:?} at column {x}",
                        cell.bg
                    );
                }
            }
            if width == 100 {
                let right_badges = "@ 1 · M 模型 · o offline · o vocab";
                let start = width - right_badges.width() as u16 - 1;
                assert_eq!(buffer[(start - 1, 0)].symbol(), " ");
                assert_eq!(buffer[(width - 1, 0)].symbol(), " ");
                let rendered: String = (start..width - 1)
                    .map(|x| buffer[(x, 0)].symbol())
                    .collect();
                assert_eq!(rendered, "@ 1 · M 模 型  · o offline · o vocab");
            }
        }
    }
}

#[test]
fn topbar_uses_the_current_view_icon() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
        app.config.icons = mode;
        let icons = icons_for(&app);
        let crumb = if mode == IconMode::Ascii { ">" } else { "›" };
        app.view = View::Translate;
        let (translate, _) = render_to_strings(&mut app, 100, 24);
        assert!(translate[0].contains(&format!("{}Translate", icons.translation)));
        assert!(translate[0].contains("Wordbook"));
        assert!(translate[0].contains("Review"));
        app.view = View::Followup;
        let (followup, _) = render_to_strings(&mut app, 100, 24);
        assert!(followup[0].contains(&format!("{}Translate {crumb} Ask", icons.followup)));
        assert!(
            followup
                .join("\n")
                .contains(&format!("{}Context", icons.context))
        );
        assert!(!followup[1..23].join("\n").contains("Distill tip"));
    }
}

#[test]
fn topbar_renders_tabs_due_count_compact_popup_and_followup_breadcrumbs() {
    let cli = Cli::parse_from(["konyac-tui", "--target-lang", "zh-CN"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.config.icons = IconMode::Unicode;
    app.vocabd_online = true;
    app.vocabd_writable = true;
    app.konyac_online = true;
    app.vocabd_due_count = Some(4);
    app.vocab.due_count = 4;
    app.source_text = "hello".into();
    app.translation_text = "你好".into();
    app.translation_stream = StreamState::Done;
    app.mode = Mode::Normal;

    let (rows, _) = render_to_strings(&mut app, 110, 20);
    assert!(rows[0].contains("▎ ⇄ Translate   ✦ Wordbook   ◴ Review (4)"));
    assert!(!rows[0].contains("vocab(4)"));
    let footer = rows.last().unwrap();
    assert!(footer.contains("v Extract"));
    assert!(footer.contains("f Ask"));
    assert!(footer.contains("Tab Wordbook"));

    app.view = View::Wordbook;
    let (wb_rows, _) = render_to_strings(&mut app, 110, 20);
    assert!(wb_rows[0].contains("✦ Wordbook"));
    assert!(wb_rows[0].contains("▾ all/all"));
    assert!(wb_rows[0].contains("● konyac · ● vocabd "));
    assert!(wb_rows.last().unwrap().contains("Tab Review"));

    app.vocab.status = Some(EntryStatus::Learning);
    app.vocab.kind = Some(EntryKind::PhrasalVerb);
    let (wb_80, _) = render_to_strings(&mut app, 80, 20);
    assert!(wb_80[0].contains("▾ learning/phrasal_verb"));
    assert!(wb_80[0].contains("● konyac · ● vocabd "));
    app.vocab.status = None;
    app.vocab.kind = None;

    app.view = View::Review;
    let (rev_rows, _) = render_to_strings(&mut app, 110, 20);
    assert!(rev_rows[0].contains("◴ Review (4)"));
    assert!(rev_rows.last().unwrap().contains("Tab Translate"));

    let (narrow, _) = render_to_strings(&mut app, 60, 20);
    assert!(narrow[0].contains("◴ Review (4)"));
    assert!(!narrow[0].contains("Translate │"));

    let cli_model = Cli::parse_from([
        "konyac-tui",
        "--target-lang",
        "zh-CN",
        "--model",
        "anthropic/claude-sonnet-4-5-20250929",
    ]);
    let mut app_model = App::new(&cli_model, TuiConfig::default(), InitialCapture::default());
    app_model.config.icons = IconMode::Unicode;
    app_model.konyac_online = false;
    app_model.vocabd_online = true;
    app_model.vocabd_writable = true;
    let (wide_model, _) = render_to_strings(&mut app_model, 120, 20);
    assert!(wide_model[0].contains("◇ claude-sonnet-4-5-20250929 · ○ offline "));

    let cli_long = Cli::parse_from([
        "konyac-tui",
        "--target-lang",
        "zh-CN",
        "--model",
        "openrouter/very-long-provider-and-model-name-that-would-overflow",
    ]);
    let mut app_long = App::new(&cli_long, TuiConfig::default(), InitialCapture::default());
    app_long.config.icons = IconMode::Unicode;
    app_long.konyac_online = false;
    app_long.vocabd_online = true;
    app_long.vocabd_writable = true;
    let (long_78, _) = render_to_strings(&mut app_long, 78, 20);
    assert!(long_78[0].contains("○ offline "));
    assert!(!long_78[0].contains("would-overflow"));

    app.view = View::Followup;
    app.followup_origin = FollowupOrigin::Wordbook {
        entry_id: "e1".into(),
        lemma: "hello".into(),
    };
    let (fu_wb, _) = render_to_strings(&mut app, 100, 20);
    assert!(fu_wb[0].contains("Wordbook › Ask"));
    app.followup_origin = FollowupOrigin::Review {
        entry_id: "e1".into(),
        lemma: "hello".into(),
    };
    let (fu_rev, _) = render_to_strings(&mut app, 100, 20);
    assert!(fu_rev[0].contains("Review › Ask"));

    app.view = View::Translate;
    app.popup_mode = true;
    let (popup, _) = render_to_strings(&mut app, 110, 20);
    assert!(popup[18].contains("Translate[Pop]"));
    assert!(!popup[18].contains("Wordbook │"));
}

#[test]
fn short_terminal_modal_still_renders_active_toast() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.overlay = Some(Overlay::ManualPhrase {
        cursor: 41,
        input: "abcdefghijklmnopqrstuvwxyz 0123456789 end".into(),
    });
    let (before, _) = render_to_strings(&mut app, 40, 6);
    app.set_toast(ToastKind::Warning, "Short modal toast");
    let (rows, cursor) = render_to_strings(&mut app, 40, 6);
    let (x, y) = cursor.unwrap();
    assert!(
        rows[y as usize]
            .chars()
            .take(x as usize)
            .collect::<String>()
            .ends_with("end")
    );
    assert!(rows[..5].iter().any(|r| r.contains("Short modal toast")));
    let bottom_bar = rows
        .iter()
        .position(|r| r.contains("Short modal toast"))
        .unwrap();
    assert!(before[bottom_bar].contains("Cancel"));
    assert!(!rows[bottom_bar].contains("Cancel"));
    assert_eq!(rows[..bottom_bar], before[..bottom_bar]);
    assert_eq!(rows[bottom_bar + 1..], before[bottom_bar + 1..]);
}

#[test]
fn card_preview_shows_scroll_hint_only_when_overflowing() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.vocabd_writable = true;

    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Loading {
        preview_id: 1,
        expression: "turn down".into(),
        target_lang: "zh-CN".into(),
        manifest: SchemaManifest::bundled(),
        job_id: 1,
    })));
    let (rows_loading, _) = render_to_strings(&mut app, 80, 24);
    assert!(!rows_loading.join("\n").contains("Scroll"));
    assert!(!rows_loading.join("\n").contains("Save"));

    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Error {
        preview_id: 2,
        error: "boom".into(),
    })));
    let (rows_err, _) = render_to_strings(&mut app, 80, 24);
    assert!(!rows_err.join("\n").contains("Scroll"));
    assert!(!rows_err.join("\n").contains("Save"));

    let mut long_card = sample_card("turn down", "拒绝");
    long_card.definition = "A very long definition repeated across many lines so preview overflows short terminals cleanly.".repeat(5);
    app.overlay = Some(Overlay::CardPreview(Box::new(CardPreviewState::Ready {
        preview_id: 3,
        expression: "turn down".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: SchemaManifest::bundled(),
        card: long_card,
        matched_sense_id: None,
        existing_matches: vec![],
        existing_senses: Vec::new(),
        scroll: 0,
        save_state: SaveState::Idle,
    })));
    let mut card_ui = UiState::default();
    let (rows_short, _) = render_with_ui(&mut app, &mut card_ui, 80, 12);
    let short_txt = rows_short.join("\n");
    assert!(short_txt.contains("Save"));
    let cached = card_ui
        .preview_body_cache
        .as_ref()
        .unwrap()
        .rendered
        .lines
        .as_ptr();
    if let Some(Overlay::CardPreview(state)) = &mut app.overlay
        && let CardPreviewState::Ready { scroll, .. } = state.as_mut()
    {
        *scroll += 1;
    }
    let (scrolled, _) = render_with_ui(&mut app, &mut card_ui, 80, 12);
    assert_ne!(scrolled.join("\n"), short_txt);
    assert_eq!(
        card_ui
            .preview_body_cache
            .as_ref()
            .unwrap()
            .rendered
            .lines
            .as_ptr(),
        cached
    );
}

#[test]
fn cards_and_modals_have_inner_padding_and_degrade_on_tiny_terminals() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.vocabd_writable = true;
    app.config.icons = IconMode::Ascii;
    app.set_mode(Mode::Normal);
    app.source_text = "alpha beta".into();
    app.translation_text = "甲 乙".into();

    let (tr_rows, _) = render_to_strings(&mut app, 100, 24);
    assert!(tr_rows[1].contains("Source") && tr_rows[1].contains("Result"));
    assert!(tr_rows[2].contains("│  alpha") || tr_rows[2].trim_start().starts_with('│'));

    for (w, h) in [(24, 6), (40, 10), (80, 24)] {
        let _ = render_to_strings(&mut app, w, h);
    }
}

#[test]
fn theme_presets_render_distinct_surfaces_for_dark_light_and_ansi() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut results = Vec::new();
    for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Ansi] {
        let cfg = TuiConfig {
            theme: mode,
            ..Default::default()
        };
        let mut app = App::new(&cli, cfg, InitialCapture::default());
        app.set_mode(Mode::Normal);
        let mut ui = UiState::default();
        let backend = TestBackend::new(90, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &app, &mut ui)).unwrap();
        let buf = terminal.backend().buffer();
        let active_tab_x = ui.hit_map.tabs[0].0.x;
        results.push((buf[(active_tab_x, 0)].bg, buf[(89, 0)].bg));
    }
    assert_eq!(results[0].0, Color::DarkGray);
    assert_eq!(results[0].1, Color::Reset);
    assert_eq!(results[1].0, Color::Indexed(253));
    assert_eq!(results[1].1, Color::Reset);
    assert_eq!(results[2].0, Color::DarkGray);
    assert_eq!(results[2].1, Color::Reset);
}

#[test]
fn hit_map_records_clickable_tabs_wordbook_rows_and_review_ratings() {
    use crate::client::vocabd::{
        DueCard, EntryDetail, EntrySummary, RatingPreview, RatingPreviews, ReviewPhase,
        ReviewRating,
    };
    use crate::vocab::{ReviewUiState, VocabModal};

    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.vocabd_online = true;
    app.vocabd_writable = true;
    app.vocab.supported = true;
    app.vocab.entries = vec![
        EntrySummary {
            id: "e1".into(),
            revision: 1,
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            lemma: "alpha".into(),
            kind: EntryKind::Word,
            phonetic: None,
            status: EntryStatus::Learning,
            tags: Vec::new(),
            lookup_count: 1,
            sense_count: 1,
            tip_count: 0,
            primary_gloss: Some("one".into()),
            review_state: ReviewPhase::New,
            due_at: None,
            updated_at: 0,
        },
        EntrySummary {
            id: "e2".into(),
            revision: 1,
            source_lang: "en".into(),
            target_lang: "zh-CN".into(),
            lemma: "beta".into(),
            kind: EntryKind::Word,
            phonetic: None,
            status: EntryStatus::Learning,
            tags: Vec::new(),
            lookup_count: 1,
            sense_count: 1,
            tip_count: 0,
            primary_gloss: Some("two".into()),
            review_state: ReviewPhase::New,
            due_at: None,
            updated_at: 0,
        },
    ];

    let mut ui = UiState::default();
    render_with_ui(&mut app, &mut ui, 100, 24);
    let wb_tab = ui
        .hit_map
        .tabs
        .iter()
        .find(|(_, v)| *v == View::Wordbook)
        .expect("Wordbook tab hit rect")
        .0;

    let _ = app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: wb_tab.x,
            row: wb_tab.y,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.view, View::Wordbook);

    render_with_ui(&mut app, &mut ui, 100, 24);
    let list_area = ui.hit_map.wordbook_list.expect("wordbook list hit area");
    assert_eq!(list_area.row_count, 2);
    let _ = app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: list_area.rect.x + 1,
            row: list_area.rect.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.vocab.selected, 1);

    app.overlay = Some(Overlay::Vocab(Box::new(VocabModal::ConfirmDeleteEntry {
        entry: EntryDetail {
            id: "e2".into(),
            lemma: "beta".into(),
            ..Default::default()
        },
    })));
    let (rows, _) = render_with_ui(&mut app, &mut ui, 100, 24);
    assert!(rows.join("\n").contains("Delete Entry"));
    app.overlay = None;

    let preview = |rating| RatingPreview {
        rating,
        next_state: ReviewPhase::Learning,
        next_due_at: 0,
        interval_days: 2,
    };
    app.view = View::Review;
    app.vocab.due = Some(DueCard {
        entry: EntryDetail {
            id: "e1".into(),
            lemma: "alpha".into(),
            revision: 1,
            ..Default::default()
        },
        previews: RatingPreviews {
            again: preview(ReviewRating::Again),
            hard: preview(ReviewRating::Hard),
            good: preview(ReviewRating::Good),
            easy: preview(ReviewRating::Easy),
        },
    });
    app.vocab.review = ReviewUiState::Revealed;
    render_with_ui(&mut app, &mut ui, 100, 24);
    assert_eq!(ui.hit_map.review_ratings.len(), 4);
}

#[test]
fn vocab_overlay_toast_stays_inside_modal_and_esc_locks_during_mutation() {
    use crate::client::vocabd::EntryDetail;
    use crate::vocab::{Mutation, VocabModal};

    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.view = View::Wordbook;
    app.overlay = Some(Overlay::Vocab(Box::new(VocabModal::ConfirmDeleteEntry {
        entry: EntryDetail {
            id: "e1".into(),
            lemma: "ring".into(),
            revision: 1,
            ..Default::default()
        },
    })));
    app.set_toast(ToastKind::Error, "Retry delete");
    let (rows, _) = render_to_strings(&mut app, 100, 24);
    let txt = rows.join("\n");
    assert!(txt.contains("Delete Entry"));
    assert!(txt.contains("Retry delete"));

    app.vocab.pending_mutation = Some(Mutation::DeleteEntry("e1".into(), 1));
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(app.overlay, Some(Overlay::Vocab(_))));

    app.vocab.pending_mutation = None;
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.overlay.is_none());
}

#[test]
fn hints_registry_drives_all_views_modals_and_custom_keybindings() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut cfg = TuiConfig::default();
    cfg.keybindings.translate_normal.extract_vocab = KeySpec::char('x');
    let mut app = App::new(&cli, cfg, InitialCapture::default());

    for view in [
        View::Translate,
        View::Followup,
        View::Wordbook,
        View::Review,
    ] {
        app.view = view;
        app.mode = Mode::Normal;
        assert!(!hints::footer_hints_for(&app).is_empty());
    }
    app.view = View::Translate;
    app.source_text = "alpha".into();
    let tr_hints = hints::footer_hints_for(&app);
    assert!(tr_hints.iter().any(|(k, l)| k == "x" && *l == "Extract"));

    app.overlay = Some(Overlay::ManualPhrase {
        input: String::new(),
        cursor: 0,
    });
    assert!(!hints::modal_hints_for(&app, "|").is_empty());
}

#[test]
fn tip_preview_renders_edit_form_and_refreshes_preview_after_apply() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let mut ui = UiState::default();
    app.vocabd_writable = true;

    let pid = app.alloc_preview_id();
    app.overlay = Some(Overlay::TipPreview(Box::new(TipPreviewState::Ready {
        preview_id: pid,
        tip: ExtractTipOutput {
            target_lemma: "resilient".into(),
            kind: TipKind::Note,
            title: "Initial".into(),
            content: "Before edit".into(),
        },
        targets: vec![TipAttachTarget::CreateWithFallbackCard {
            lemma: "resilient".into(),
            source_lang: "en".into(),
        }],
        selected_target: 0,
        source_text: "resilient".into(),
        source_lang: "en".into(),
        target_lang: "zh-CN".into(),
        manifest: SchemaManifest::bundled(),
        scroll: 0,
        edit_rev: 0,
        editing: None,
        save_state: SaveState::Idle,
    })));

    let (before_rows, cursor_before) = render_with_ui(&mut app, &mut ui, 100, 26);
    let before = before_rows.join("\n");
    assert!(before.contains("e Edit"));
    assert!(before.contains("Before edit"));

    app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    let (edit_rows, cursor_edit) = render_with_ui(&mut app, &mut ui, 100, 26);
    let edit_text = edit_rows.join("\n");
    assert!(edit_text.contains("Edit Tip"));
    assert!(edit_text.contains("Kind:"));
    assert!(edit_text.contains("Title:"));
    assert!(edit_text.contains("Content (Markdown):"));
    assert!(edit_text.contains("Ctrl+S Apply"));
    let (cx, cy) = cursor_edit.expect("cursor position available");
    assert_ne!(cursor_edit, cursor_before);
    assert!(edit_rows[cy as usize].contains("Before edit"));
    assert!(cx > 10);

    if let Some(Overlay::TipPreview(s)) = &mut app.overlay
        && let TipPreviewState::Ready {
            editing: Some(edit),
            ..
        } = s.as_mut()
    {
        edit.content = "Updated tip body".into();
        edit.content_cursor = "Updated tip body".chars().count();
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    let (after_rows, cursor_after) = render_with_ui(&mut app, &mut ui, 100, 26);
    let after = after_rows.join("\n");
    assert!(after.contains("Tip Preview"));
    assert!(after.contains("Updated tip body"));
    assert_eq!(cursor_after, cursor_before);
}

#[test]
fn popup_tabs_are_conditional_private_and_keep_current_session_visible() {
    use widgets::session_tabs::SessionTab;
    let cli = Cli::parse_from(["konyac-tui", "--popup"]);
    let mut app = App::new(
        &cli,
        TuiConfig::default(),
        InitialCapture {
            popup_mode: true,
            ..Default::default()
        },
    );
    let mut ui = UiState::default();
    let single = render_with_ui(&mut app, &mut ui, 96, 20).0;
    assert!(single[18].contains("Translate[Pop]"));
    assert!(single[0].contains("Source"));
    assert!(!single[17].trim().is_empty());
    assert_eq!(ui.hit_map.translate_source.unwrap().bottom(), 18);
    assert!(!single[19].trim().is_empty());
    let source = ui.hit_map.translate_source.unwrap();
    app.handle_text_input("private input".into());
    ui.session_tabs.push(SessionTab::from_app(&app, false));
    app.source_text = "  ownership\n    rules".into();
    app.translated_source_gen = app.source_gen;
    ui.session_tabs.push(SessionTab::from_app(&app, true));
    let rows = render_with_ui(&mut app, &mut ui, 96, 20).0;
    assert!(!rows[17].trim().is_empty());
    assert_eq!(ui.hit_map.translate_output.unwrap().bottom(), 18);
    assert!(ui.hit_map.session_tabs.iter().all(|(rect, _)| rect.y == 0));
    assert!(rows[0].contains("Draft") && !rows[0].contains("private"));
    assert!(rows[0].contains("ownership rules") && rows[0].contains("2/2"));
    assert!(rows[0].contains("Ctrl+Tab"));
    assert!(rows[1].contains("Source"));
    assert_eq!(ui.hit_map.translate_source.unwrap().y, source.y + 1);
    for _ in 0..10 {
        ui.session_tabs.push(SessionTab::from_app(&app, false));
    }
    ui.session_tabs[1].active = false;
    ui.session_tabs[9].active = true;
    for mode in [IconMode::Ascii, IconMode::Unicode, IconMode::Nerd] {
        app.config.icons = mode;
        for theme_mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Ansi] {
            app.config.theme = theme_mode;
            for w in [20, 30, 48, 68, 110, 180] {
                let rows = render_with_ui(&mut app, &mut ui, w, 20).0;
                assert!(rows[0].contains("10/12"), "{:?}", rows[0]);
                assert!(rows[1].contains("Source"), "{:?}", rows[1]);
                let active = ui
                    .hit_map
                    .session_tabs
                    .iter()
                    .find(|(_, i)| *i == 9)
                    .map(|(r, _)| *r)
                    .unwrap_or_else(|| {
                        panic!(
                            "missing active tab at {mode:?} {theme_mode:?} w={w}: {:?}",
                            rows[0]
                        )
                    });
                assert!(
                    active.width > 2,
                    "{mode:?} {theme_mode:?} w={w}: {active:?}"
                );
                assert!(
                    ui.hit_map
                        .session_tabs
                        .iter()
                        .all(|(r, _)| r.y == 0 && r.right() <= w - 7)
                );
                for pair in ui.hit_map.session_tabs.windows(2) {
                    assert!(
                        pair[0].0.right() <= pair[1].0.x,
                        "overlapping hit rects at {mode:?} {theme_mode:?} w={w}: {pair:?}"
                    );
                }
                assert_eq!(ui.hit_map.translate_output.unwrap().bottom(), 18);
                if mode == IconMode::Ascii {
                    assert!(rows[0].is_ascii());
                }
            }
        }
    }
    let compact = render_with_ui(&mut app, &mut ui, 80, 6).0;
    assert!(compact[4].contains("10/12"));
    assert!(ui.hit_map.session_tabs.is_empty());
    ui.session_tabs.clear();
    render_with_ui(&mut app, &mut ui, 96, 20);
    assert_eq!(ui.hit_map.translate_source.unwrap(), source);
}

#[test]
fn popup_session_tabs_use_capsule_surface_styles_and_water_filling() {
    use widgets::session_tabs::SessionTab;
    let cli = Cli::parse_from(["konyac-tui", "--popup"]);
    let mut app = App::new(
        &cli,
        TuiConfig::default(),
        InitialCapture {
            popup_mode: true,
            ..Default::default()
        },
    );
    let mut ui = UiState::default();
    app.handle_text_input("private input".into());
    ui.session_tabs.push(SessionTab::from_app(&app, false));
    app.source_text = "ownership and borrowing semantics in rust".into();
    app.translated_source_gen = app.source_gen;
    ui.session_tabs.push(SessionTab::from_app(&app, true));

    let render_buf = |app: &mut App, ui: &mut UiState, w: u16, h: u16| -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| render(f, app, ui)).unwrap();
        terminal.backend().buffer().clone()
    };

    app.config.icons = IconMode::Nerd;
    app.config.theme = ThemeMode::Dark;
    let dark = theme::Theme::resolve(ThemeMode::Dark, app.config.accent_color);
    let buf = render_buf(&mut app, &mut ui, 96, 20);
    let row0: String = (0..96u16).map(|x| buf[(x, 0)].symbol()).collect();
    let col_of = |needle: &str| -> u16 {
        let byte_idx = row0.find(needle).unwrap();
        row0[..byte_idx].width() as u16
    };
    assert!(
        row0.contains("ownership and borrowing sem…"),
        "expected water-filled title > 20 cols, got {row0:?}"
    );
    assert_eq!(buf[(0, 0)].bg, dark.topbar_bg);
    assert_eq!(buf[(95, 0)].bg, dark.topbar_bg);
    let inactive_rect = ui
        .hit_map
        .session_tabs
        .iter()
        .find(|(_, i)| *i == 0)
        .unwrap()
        .0;
    let active_rect = ui
        .hit_map
        .session_tabs
        .iter()
        .find(|(_, i)| *i == 1)
        .unwrap()
        .0;
    let draft_x = col_of("Draft");
    assert_eq!(buf[(draft_x, 0)].bg, dark.topbar_bg);
    assert_eq!(buf[(inactive_rect.x, 0)].bg, dark.topbar_bg);
    let title_x = col_of("ownership");
    assert_eq!(buf[(title_x, 0)].bg, dark.capsule_active_bg);
    assert_eq!(buf[(title_x, 0)].fg, dark.text);
    assert!(buf[(title_x, 0)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(active_rect.x, 0)].symbol(), "▎");
    assert_eq!(buf[(active_rect.x, 0)].fg, dark.accent);
    assert_eq!(buf[(active_rect.x, 0)].bg, dark.capsule_active_bg);

    // ANSI mode keeps canvas-native bar free of stray bracket/powerline glyphs.
    app.config.theme = ThemeMode::Ansi;
    let buf = render_buf(&mut app, &mut ui, 96, 20);
    assert_eq!(buf[(0, 0)].symbol(), " ");
    assert_eq!(buf[(active_rect.x, 0)].symbol(), "▎");
}

#[test]
fn popup_status_stays_above_hints_and_toasts_with_clickable_navigation() {
    let cli = Cli::parse_from(["konyac-tui", "--popup"]);
    let mut app = App::new(
        &cli,
        TuiConfig::default(),
        InitialCapture {
            popup_mode: true,
            ..Default::default()
        },
    );
    let mut ui = UiState::default();
    app.mode = Mode::Normal;
    app.view = View::Wordbook;
    let rows = render_with_ui(&mut app, &mut ui, 130, 22).0;
    assert!(rows[20].contains("Wordbook"));
    assert!(rows[21].contains("Review"));
    assert!(!ui.hit_map.tabs.is_empty());
    assert!(ui.hit_map.tabs.iter().all(|(r, _)| r.y == 20));
    app.view = View::Followup;
    app.set_toast(ToastKind::Info, "Test notification");
    let rows = render_with_ui(&mut app, &mut ui, 78, 13).0;
    assert!(rows[11].contains("Ask"));
    assert!(rows[12].contains("Test notification"));
    assert_eq!(ui.hit_map.followup_back.unwrap().y, 11);
    assert_eq!(ui.hit_map.followup_input.unwrap().bottom(), 11);
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: ui.hit_map.followup_back.unwrap().x,
            row: 11,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.view, View::Translate);
}

#[test]
fn modal_scrim_dims_background_and_click_outside_respects_lock() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;
    app.overlay = Some(Overlay::ManualPhrase {
        input: "word".into(),
        cursor: 4,
    });
    let mut ui = UiState::default();
    let mut terminal = Terminal::new(TestBackend::new(90, 22)).unwrap();
    terminal.draw(|frame| render(frame, &app, &mut ui)).unwrap();
    let buf = terminal.backend().buffer();
    let popup = ui.hit_map.overlay_rect.expect("overlay rect");
    assert!(buf[(0, 0)].modifier.contains(Modifier::DIM));
    assert!(!buf[(popup.x, popup.y)].modifier.contains(Modifier::DIM));

    // Click outside closes unlocked modal.
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert!(app.overlay.is_none());

    // Click outside is ignored while a vocab mutation is in flight.
    use crate::client::vocabd::EntryDetail;
    use crate::vocab::{Mutation, VocabModal};
    app.overlay = Some(Overlay::Vocab(Box::new(VocabModal::ConfirmDeleteEntry {
        entry: EntryDetail {
            id: "e1".into(),
            lemma: "ring".into(),
            revision: 1,
            ..Default::default()
        },
    })));
    app.vocab.pending_mutation = Some(Mutation::DeleteEntry("e1".into(), 1));
    render_with_ui(&mut app, &mut ui, 90, 22);
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert!(matches!(app.overlay, Some(Overlay::Vocab(_))));
}

#[test]
fn palette_uses_unified_selection_style_and_second_click_confirms() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.config.icons = IconMode::Ascii;
    app.mode = Mode::Normal;
    app.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
        screen: PaletteScreen::CefrLevel,
        root_cursor: 3,
        cursor: 1,
        custom_lang: String::new(),
        custom_lang_cursor: 0,
    }));
    let mut ui = UiState::default();
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal.draw(|frame| render(frame, &app, &mut ui)).unwrap();
    let list = ui.hit_map.overlay_list.expect("palette list hit area");
    let buf = terminal.backend().buffer();
    let selected_row = list.rect.y + 1;
    let theme = Theme::resolve(app.config.theme, app.config.accent_color);
    assert_eq!(buf[(list.rect.x, selected_row)].bg, theme.selection_bg);
    assert!(
        buf[(list.rect.x, selected_row)]
            .modifier
            .contains(Modifier::BOLD)
    );
    assert_eq!(
        buf[(list.rect.right() - 1, selected_row)].bg,
        theme.selection_bg
    );

    // Second click on selected CefrLevel confirms it.
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: list.rect.x + 3,
            row: selected_row,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.config.cefr_level, CefrLevel::ALL[1]);
    assert!(app.overlay.is_none());
}

#[test]
fn review_centers_front_formats_subday_interval_and_exposes_clickable_actions() {
    use crate::client::vocabd::{
        DueCard, EntryDetail, RatingPreview, RatingPreviews, ReviewPhase, ReviewRating,
    };
    use crate::vocab::ReviewUiState;

    let cli = Cli::parse_from(["konyac-tui", "--review"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    let preview = |rating, days| RatingPreview {
        rating,
        next_state: ReviewPhase::Learning,
        next_due_at: 0,
        interval_days: days,
    };
    app.vocabd_online = true;
    app.vocabd_writable = true;
    app.vocab.due = Some(DueCard {
        entry: EntryDetail {
            id: "e1".into(),
            lemma: "ephemeral".into(),
            phonetic: Some("/ɪˈfɛmərəl/".into()),
            revision: 1,
            ..Default::default()
        },
        previews: RatingPreviews {
            again: preview(ReviewRating::Again, 0),
            hard: preview(ReviewRating::Hard, 1),
            good: preview(ReviewRating::Good, 3),
            easy: preview(ReviewRating::Easy, 7),
        },
    });
    app.vocab.review = ReviewUiState::Hidden;
    let mut ui = UiState::default();
    let (rows, _) = render_with_ui(&mut app, &mut ui, 90, 20);
    let lemma_row = rows.iter().position(|r| r.contains("ephemeral")).unwrap();
    assert!(lemma_row > 3, "front card should be vertically centered");
    let reveal = ui
        .hit_map
        .review_actions
        .iter()
        .find(|(_, a)| *a == state::ReviewClickAction::Reveal)
        .expect("reveal button hit rect")
        .0;
    assert!(
        ui.hit_map
            .review_actions
            .iter()
            .any(|(_, a)| *a == state::ReviewClickAction::Master)
    );
    assert!(
        ui.hit_map
            .review_actions
            .iter()
            .any(|(_, a)| *a == state::ReviewClickAction::Suspend)
    );

    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: reveal.x,
            row: reveal.y,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert!(matches!(app.vocab.review, ReviewUiState::Revealed));
    let (revealed_rows, _) = render_with_ui(&mut app, &mut ui, 90, 20);
    let joined = revealed_rows.join("\n");
    assert!(joined.contains("1 Again (<1d)"));
    assert!(joined.contains("3 Good (3d)"));
}

#[test]
fn followup_styles_wrapped_questions_scrolls_long_turns_and_clicks_to_select() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.view = View::Followup;
    app.mode = Mode::Normal;
    app.translate_followup.turns = vec![
        FollowupTurn {
            question: "A very long wrapped question that definitely spans multiple rows in a narrow viewport".into(),
            answer: (1..=12)
                .map(|i| format!("Line {i} of first answer"))
                .collect::<Vec<_>>()
                .join("\n"),
            complete: true,
            error: None,
            rev: 1,
        },
        FollowupTurn {
            question: "Second question?".into(),
            answer: "Second answer.".into(),
            complete: true,
            error: None,
            rev: 1,
        },
    ];
    let mut ui = UiState::default();
    let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
    terminal.draw(|frame| render(frame, &app, &mut ui)).unwrap();
    app.sync_ui_metrics(&ui.metrics);
    let buf = terminal.backend().buffer();
    let body = ui.hit_map.followup_turns_body.expect("followup body");
    let theme = Theme::resolve(app.config.theme, app.config.accent_color);
    // Second wrapped question row keeps accent + bold styling.
    let q_line2 = body.y + 1;
    assert_eq!(buf[(body.x + 5, q_line2)].fg, theme.accent);
    assert!(buf[(body.x + 5, q_line2)].modifier.contains(Modifier::BOLD));

    // Pressing j scrolls inside the oversized first turn instead of jumping to turn 2.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert_eq!(app.translate_followup.selected, 0);
    assert_eq!(app.translate_followup.scroll, 1);

    // Pressing ] jumps directly to the next turn.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
    assert_eq!(app.translate_followup.selected, 1);

    // Clicking inside the first turn selects turn 0.
    app.translate_followup.scroll = 0;
    render_with_ui(&mut app, &mut ui, 60, 14);
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: body.x + 2,
            row: body.y,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.translate_followup.selected, 0);
}

#[test]
fn translate_source_scrolls_in_normal_mode_and_workbench_strip_opens_modal() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;
    app.source_text = (1..=20)
        .map(|i| format!("source line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.translation_text = "translated".into();
    app.translation_stream = StreamState::Done;
    app.latest_snapshot = Some(TranslationSnapshot {
        id: 1,
        source_text: app.source_text.clone(),
        translation_text: "translated".into(),
        target_lang: "zh-CN".into(),
        is_partial: false,
        is_complete: true,
    });
    app.workbench_cache = Some(VocabWorkbenchState {
        cefr: CefrLevel::B2,
        shown_lemmas: Vec::new(),
        snapshot: app.latest_snapshot.clone().unwrap(),
        source_lang: Some("en".into()),
        manifest: SchemaManifest::bundled(),
        rows: vec![],
        row_indices: std::collections::HashMap::new(),
        cursor: 0,
        list_scroll: 0,
        detail_scroll: 0,
        detail_max_scroll: 0,
        narrow_focus: WorkbenchFocus::List,
        has_more: false,
        skipped_invalid: 0,
        completed_initial_fetch: true,
        page_status: WorkbenchPageStatus::Idle,
        active_page_job: None,
    });

    let mut ui = UiState::default();
    let (rows, _) = render_with_ui(&mut app, &mut ui, 96, 12);
    assert!(rows.join("\n").contains("source line 1"));
    assert!(app.source_max_scroll > 0);
    let src = ui.hit_map.translate_source.expect("source hit rect");
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: src.x + 1,
            row: src.y + 1,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert_eq!(app.source_scroll, 3);

    let strip = ui
        .hit_map
        .translate_workbench_strip
        .expect("workbench strip hit rect");
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: strip.x,
            row: strip.y,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert!(matches!(app.overlay, Some(Overlay::VocabWorkbench)));
}

#[test]
fn wordbook_search_pill_and_multiline_tip_form_work_together() {
    use crate::client::vocabd::EntryDetail;
    use crate::vocab::VocabModal;

    let cli = Cli::parse_from(["konyac-tui", "--vocab"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.vocabd_online = true;
    app.vocabd_writable = true;
    app.schema_manifest.from_daemon = true;
    app.vocab.search_focused = true;
    let (rows, _) = render_to_strings(&mut app, 90, 18);
    assert!(rows[0].contains("SEARCH"));

    app.vocab.search_focused = false;
    app.overlay = Some(Overlay::Vocab(Box::new(VocabModal::tip_form(
        EntryDetail {
            id: "e1".into(),
            lemma: "run".into(),
            revision: 1,
            ..Default::default()
        },
        None,
    ))));
    let (tip_rows, _) = render_to_strings(&mut app, 90, 22);
    let txt = tip_rows.join("\n");
    assert!(txt.contains("Content (Markdown):"));
    assert!(txt.contains("Ctrl+S Save"));

    // Move to Content field, insert multi-line text, submit via Ctrl+S.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    app.handle_text_input("line 1\nline 2".into());
    let actions = app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert!(matches!(
        actions.as_slice(),
        [crate::app::Action::Vocab(req)] if matches!(
            req.as_ref(),
            crate::vocab::Request::Mutate(crate::vocab::Mutation::AddTip { request, .. })
                if request.content == "line 1\nline 2"
        )
    ));
}

#[test]
fn history_narrow_mode_switches_panes_and_uses_empty_placeholder() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;
    app.history = vec![HistoryEntry {
        id: "h1".into(),
        timestamp_secs: 100,
        source_text: String::new(),
        translation_text: "Preview body text".into(),
        target_lang: "zh-CN".into(),
        model: None,
        translation_complete: true,
        followup_turns: Vec::new(),
    }];
    app.overlay = Some(Overlay::History(HistoryOverlayState::default()));

    let mut ui = UiState::default();
    let (list_rows, _) = render_with_ui(&mut app, &mut ui, 64, 18);
    let list_text = list_rows.join("\n");
    assert!(list_text.contains("(empty)"));
    assert!(!list_text.contains("[Image]"));
    assert!(list_text.contains("Tab Pane"));

    let _ = app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    let (preview_rows, _) = render_with_ui(&mut app, &mut ui, 64, 18);
    assert!(preview_rows.join("\n").contains("Preview body text"));

    // Clicking the filter bar activates search.
    let input = ui.hit_map.overlay_input.expect("history filter hit rect");
    app.handle_mouse(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: input.x,
            row: input.y,
            modifiers: KeyModifiers::NONE,
        },
        &ui.hit_map,
    );
    assert!(matches!(
        app.overlay.as_ref(),
        Some(Overlay::History(h)) if h.filter_active
    ));
}

#[test]
fn palette_shows_live_values_checkmarks_and_workbench_strip_has_divider_and_cue() {
    let cli = Cli::parse_from(["konyac-tui"]);
    let mut app = App::new(&cli, TuiConfig::default(), InitialCapture::default());
    app.mode = Mode::Normal;
    app.config.auto_extract = true;
    app.config.cefr_level = CefrLevel::C1;

    app.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
        screen: PaletteScreen::Root,
        cursor: 0,
        root_cursor: 0,
        custom_lang: String::new(),
        custom_lang_cursor: 0,
    }));
    let root_text = render_to_strings(&mut app, 100, 26).0.join("\n");
    assert!(root_text.contains("Vocab Level"));
    assert!(root_text.contains("C1"));
    assert!(root_text.contains("Auto-extract Vocab"));
    assert!(root_text.contains("ON"));

    app.overlay = Some(Overlay::CommandPalette(CommandPaletteState {
        screen: PaletteScreen::CefrLevel,
        cursor: 0,
        root_cursor: 0,
        custom_lang: String::new(),
        custom_lang_cursor: 0,
    }));
    let cefr_rows = render_to_strings(&mut app, 100, 26).0;
    let c1_row = cefr_rows
        .iter()
        .find(|row| row.contains("C1"))
        .expect("C1 row visible");
    assert!(c1_row.contains(icons_for(&app).saved.trim()));

    app.overlay = None;
    app.workbench_cache = Some(VocabWorkbenchState {
        snapshot: TranslationSnapshot {
            id: 1,
            source_text: "test".into(),
            translation_text: "测试".into(),
            target_lang: "zh-CN".into(),
            is_partial: false,
            is_complete: true,
        },
        source_lang: Some("en".into()),
        cefr: CefrLevel::C1,
        manifest: SchemaManifest::bundled(),
        rows: vec![WorkbenchRow {
            row_id: 1,
            lemma: "run".into(),
            kind: EntryKind::Word,
            cefr: CefrLevel::C1,
            source_lang: "en".into(),
            preview_gloss: "跑".into(),
            selected: false,
            card_state: CardLoadState::Idle,
            stored_card: None,
            match_state: MatchLookupState::New,
            matched_sense_id: None,
            existing_senses: Vec::new(),
            match_gen: None,
            save_state: RowSaveState::Idle,
        }],
        row_indices: std::collections::HashMap::from([(1, 0)]),
        shown_lemmas: vec!["run".into()],
        completed_initial_fetch: true,
        skipped_invalid: 0,
        cursor: 0,
        list_scroll: 0,
        detail_scroll: 0,
        detail_max_scroll: 0,
        narrow_focus: WorkbenchFocus::List,
        has_more: false,
        page_status: WorkbenchPageStatus::Idle,
        active_page_job: None,
    });
    let mut ui = UiState::default();
    let (wb_rows, _) = render_with_ui(&mut app, &mut ui, 110, 20);
    let strip = ui.hit_map.translate_workbench_strip.expect("strip rect");
    let strip_row = &wb_rows[usize::from(strip.y)];
    let div_row = &wb_rows[usize::from(strip.y - 1)];
    assert!(strip_row.contains("1 vocabulary entries"));
    assert!(strip_row.contains("v Open"));
    assert!(div_row.contains("───"));
}
