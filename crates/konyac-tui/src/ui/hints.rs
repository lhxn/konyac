use crate::app::{App, Overlay, StreamState, View};
use crate::keymap::KeySpec;
use crate::vocab::{ReviewUiState, VocabModal};

#[derive(Debug, Clone)]
pub struct HelpGroup {
    pub title: &'static str,
    pub items: Vec<(String, &'static str)>,
}

pub enum HelpLayout {
    Vocab {
        groups: Vec<HelpGroup>,
    },
    Standard {
        nav: HelpGroup,
        edit: HelpGroup,
        actions: HelpGroup,
        sys: HelpGroup,
    },
}

pub fn footer_hints_for(app: &App) -> Vec<(String, &'static str)> {
    let streaming = matches!(app.translation_stream, StreamState::Streaming { .. })
        || app.followup_session().active_job.is_some();
    match app.view {
        View::Wordbook => {
            if app.vocab.search_focused {
                vec![("Enter".into(), "Apply"), ("Esc".into(), "Clear")]
            } else {
                vec![
                    ("/".into(), "Search"),
                    ("d".into(), "Del"),
                    ("f".into(), "Ask"),
                    ("e".into(), "Edit"),
                    ("t".into(), "Tip"),
                    ("l/L".into(), "Lang"),
                    ("Tab".into(), "Review"),
                    ("?".into(), "Help"),
                ]
            }
        }
        View::Review => {
            let mut hints = vec![("↑/↓".into(), "Scroll"), ("l/L".into(), "Lang")];
            if matches!(app.vocab.review, ReviewUiState::Revealed) {
                hints.push(("f".into(), "Ask"));
            }
            hints.push(("Tab".into(), "Translate"));
            hints.push(("?".into(), "Help"));
            hints
        }
        View::Translate | View::Followup => app.config.keybindings.footer_hints(
            app.base_scope(),
            app.kitty_enhanced,
            streaming,
            app.has_workbench_source(),
        ),
    }
}

pub fn modal_hints_for(app: &App, spinner: &str) -> Vec<(String, &'static str)> {
    let kb = &app.config.keybindings;
    let esc_key = if matches!(app.view, View::Wordbook | View::Review) {
        "Esc".to_owned()
    } else {
        kb.global.back.to_string()
    };

    let Some(ov) = &app.overlay else {
        return Vec::new();
    };
    match ov {
        Overlay::ManualPhrase { .. } => vec![("Enter".into(), "Preview"), (esc_key, "Cancel")],
        Overlay::VocabWorkbench => {
            let mut raw_hints = Vec::new();
            let can_retry = app.workbench_cache.as_ref().is_some_and(|wb| {
                matches!(wb.page_status, crate::app::WorkbenchPageStatus::Error(_))
                    || wb.rows.get(wb.cursor).is_some_and(|row| {
                        matches!(row.card_state, crate::app::CardLoadState::Failed { .. })
                    })
            });
            if can_retry {
                raw_hints.push(("r".into(), "Retry"));
            }
            let selected_cards = app
                .workbench_cache
                .as_ref()
                .map_or(0, |w| w.rows.iter().filter(|r| r.selected).count());
            raw_hints.extend([
                ("Space".into(), "Sel"),
                (
                    kb.card_preview.save.to_string(),
                    if selected_cards > 0 {
                        "Save sel"
                    } else {
                        "Save"
                    },
                ),
                (
                    kb.card_preview.save_mastered.to_string(),
                    if selected_cards > 0 {
                        "Master sel"
                    } else {
                        "Master"
                    },
                ),
            ]);
            if app.workbench_cache.as_ref().is_some_and(|wb| {
                wb.has_more
                    && !matches!(
                        wb.page_status,
                        crate::app::WorkbenchPageStatus::LoadingInitial
                            | crate::app::WorkbenchPageStatus::LoadingMore
                    )
            }) {
                raw_hints.push(("n".into(), "More"));
            }
            raw_hints.extend([("a".into(), "Add"), (esc_key, "Close")]);
            raw_hints
        }
        Overlay::History(hist) => {
            if hist.filter_active {
                vec![("Enter".into(), "Apply"), (esc_key, "Exit Filter")]
            } else if hist.confirm_clear {
                vec![("D".into(), "Confirm"), (esc_key, "Cancel")]
            } else {
                vec![
                    ("Enter".into(), "Restore"),
                    ("/".into(), "Search"),
                    (kb.translate_normal.copy.to_string(), "Copy"),
                    ("d".into(), "Delete"),
                    ("D".into(), "Clear"),
                    (
                        esc_key,
                        if hist.filter.is_empty() {
                            "Close"
                        } else {
                            "Clear Filter"
                        },
                    ),
                ]
            }
        }
        Overlay::CardPreview(state) => match state.as_ref() {
            crate::app::CardPreviewState::Loading { .. }
            | crate::app::CardPreviewState::Error { .. } => vec![(esc_key, "Close")],
            crate::app::CardPreviewState::Ready {
                matched_sense_id,
                save_state,
                ..
            } => {
                let saving = matches!(save_state, crate::app::SaveState::Saving { .. });
                let can_save = app.vocabd_writable && matched_sense_id.is_none() && !saving;
                let mut hints = Vec::new();
                if can_save {
                    hints.push((kb.card_preview.save.to_string(), "Save"));
                    hints.push((kb.card_preview.save_mastered.to_string(), "Mastered"));
                }
                if !saving {
                    hints.push((esc_key, "Close"));
                }
                hints
            }
        },
        Overlay::TipPreview(state) => match state.as_ref() {
            crate::app::TipPreviewState::Loading { .. }
            | crate::app::TipPreviewState::Error { .. } => vec![(esc_key, "Close")],
            crate::app::TipPreviewState::Ready {
                editing: Some(edit),
                ..
            } => {
                let mut hints = match edit.field {
                    crate::app::TipEditField::Kind => vec![("←/→".into(), "Kind")],
                    crate::app::TipEditField::Title => Vec::new(),
                    crate::app::TipEditField::Content => vec![("Enter".into(), "Newline")],
                };
                hints.extend([
                    ("Tab".into(), "Field"),
                    ("Ctrl+S".into(), "Apply"),
                    (esc_key, "Cancel"),
                ]);
                hints
            }
            crate::app::TipPreviewState::Ready {
                save_state,
                editing: None,
                ..
            } => {
                let saving = matches!(save_state, crate::app::SaveState::Saving { .. });
                let generating = matches!(
                    save_state,
                    crate::app::SaveState::Saving {
                        target: crate::app::SaveTarget::TipFallback(_),
                        ..
                    }
                );
                let mut hints = Vec::new();
                if app.vocabd_writable && !saving {
                    hints.push((kb.tip_preview.save.to_string(), "Save Tip"));
                }
                if matches!(save_state, crate::app::SaveState::Idle) {
                    hints.push(("e".into(), "Edit"));
                    hints.push(("↑/↓".into(), "Target"));
                }
                if generating {
                    hints.push((esc_key, "Cancel"));
                } else if !saving {
                    hints.push((esc_key, "Close"));
                }
                hints
            }
        },
        Overlay::Vocab(modal) => {
            if app.vocab.pending_mutation.is_some() {
                vec![(spinner.to_string(), "Saving…")]
            } else if app.vocab.retry_mutation.is_some() {
                vec![("Enter".into(), "Retry"), ("Esc".into(), "Cancel")]
            } else {
                let mut hints = match modal.as_ref() {
                    VocabModal::EditEntry { .. } => {
                        vec![("Tab".into(), "Field"), ("Enter".into(), "Save")]
                    }
                    VocabModal::TipForm { form, .. } => {
                        let mut h = match form.field {
                            crate::app::TipEditField::Kind => vec![("←/→".into(), "Kind")],
                            crate::app::TipEditField::Title => Vec::new(),
                            crate::app::TipEditField::Content => vec![("Enter".into(), "Newline")],
                        };
                        h.extend([("Tab".into(), "Field"), ("Ctrl+S".into(), "Save")]);
                        h
                    }
                    VocabModal::ConfirmDeleteSense { .. } => {
                        vec![("↑/↓".into(), "Sense"), ("Enter".into(), "Delete")]
                    }
                    _ => vec![("Enter".into(), "Delete")],
                };
                hints.push(("Esc".into(), "Cancel"));
                hints
            }
        }
        Overlay::Help { .. } => vec![
            ("↑/↓".into(), "Scroll"),
            ("gg/G".into(), "Top/Bot"),
            (format!("?/{esc_key}"), "Close"),
        ],
        Overlay::CommandPalette(pal) => match pal.screen {
            crate::app::PaletteScreen::PendingSaves => vec![
                ("Enter".into(), "Retry"),
                ("r".into(), "Retry all"),
                ("d".into(), "Discard"),
                (esc_key, "Back"),
            ],
            crate::app::PaletteScreen::Root => vec![
                ("Enter".into(), "Select"),
                ("↑/↓".into(), "Move"),
                (esc_key, "Close"),
            ],
            _ => vec![
                ("Enter".into(), "Select"),
                ("↑/↓".into(), "Move"),
                (esc_key, "Back"),
            ],
        },
    }
}

pub fn help_groups_for(app: &App) -> HelpLayout {
    let kb = &app.config.keybindings;
    let ins = &kb.insert;
    let tr = &kb.translate_normal;
    let fu = &kb.followup_normal;
    let esc_key = if matches!(app.view, View::Wordbook | View::Review) {
        "Esc".to_owned()
    } else {
        kb.global.back.to_string()
    };

    if matches!(app.view, View::Wordbook | View::Review) {
        let wordbook = HelpGroup {
            title: "Wordbook",
            items: vec![
                ("/".into(), "Focus live search"),
                ("Enter / Esc".into(), "Leave search / clear search"),
                (
                    "Ctrl+A/E/U/W".into(),
                    "Start, end, clear, or erase preceding word",
                ),
                ("j/k / ↑/↓ / gg/G".into(), "Select entry / first or last"),
                ("PgUp/PgDn / Ctrl+U/D".into(), "Scroll entry detail"),
                ("n/p / ]/[".into(), "Next / previous page"),
                ("s / K".into(), "Change status / kind filter"),
                ("d / D".into(), "Delete entry / choose a sense to delete"),
                ("e".into(), "Edit phonetic, forms and tags"),
                ("t / T / {/} / x".into(), "Add / edit / select / delete tip"),
                ("Tab / Shift+Tab".into(), "Switch to Review / Translate"),
            ],
        };
        let review = HelpGroup {
            title: "Review",
            items: vec![
                ("Space / Enter".into(), "Reveal answer"),
                ("1 / 2 / 3 / 4".into(), "Rate Again / Hard / Good / Easy"),
                ("Enter / R".into(), "Retry a failed rating"),
                ("j/k / ↑/↓ / gg/G".into(), "Scroll / jump to top or bottom"),
                ("PgUp/PgDn / Ctrl+U/D".into(), "Scroll by half a page"),
                ("Tab / Shift+Tab".into(), "Switch to Translate / Wordbook"),
            ],
        };
        let common = HelpGroup {
            title: "Wordbook & Review",
            items: vec![
                ("l / L".into(), "Cycle source / target language scope"),
                ("m / S".into(), "Toggle mastered / suspended"),
                ("r".into(), "Refresh daemon health and vocabulary"),
                ("f".into(), "Ask about the entry or revealed review card"),
                (": / ? / q".into(), "Command palette / Help / quit"),
            ],
        };
        let groups = if app.view == View::Review {
            vec![review, common, wordbook]
        } else {
            vec![wordbook, common, review]
        };
        return HelpLayout::Vocab { groups };
    }

    let mut nav_items = vec![
        (
            "Tab / Shift+Tab".into(),
            "Switch Translate / Wordbook / Review",
        ),
        (tr.enter_insert.to_string(), "Enter Insert mode"),
        (esc_key, "Step back, cancel, or close. Never quits."),
        (
            format!("{}/{} / ↑/↓", tr.scroll_up, tr.scroll_down),
            "Scroll / select item",
        ),
        ("gg / G".into(), "Jump to top / bottom"),
        (
            format!("PgUp/PgDn / {}/{}", tr.half_page_up, tr.half_page_down),
            "Half-page scroll",
        ),
    ];
    if app.popup_mode {
        nav_items.push(("Ctrl+Tab / h/l / 1..9".into(), "Switch popup sessions"));
    }

    let mut newline = ins.newline.to_string();
    if kb.insert_alias_available(KeySpec::ctrl('j')) {
        newline.push_str(" / Ctrl+J");
    }
    let mut edit_items = vec![
        (ins.submit.to_string(), "Translate / Send follow-up"),
        (newline, "Insert newline"),
    ];
    for (key, label) in [
        ('a', "Line home"),
        ('e', "Line end"),
        ('u', "Clear input"),
        ('w', "Delete previous word"),
    ] {
        let alias = KeySpec::ctrl(key);
        if kb.insert_alias_available(alias) {
            edit_items.push((alias.to_string(), label));
        }
    }
    edit_items.push(("Home / End".into(), "Start / end of line"));

    let action_items = vec![
        (
            format!("{} / {}", tr.copy, tr.copy_and_quit),
            "Copy / Copy & quit",
        ),
        (tr.retranslate.to_string(), "Retranslate"),
        (tr.swap_lang.to_string(), "Swap target language"),
        (tr.extract_vocab.to_string(), "Extract vocab (Workbench)"),
        (tr.history.to_string(), "Open Translation History"),
        (tr.manual_phrase.to_string(), "Manual word / phrase card"),
        (tr.enter_followup.to_string(), "Ask follow-up Q&A"),
        (fu.distill_tip.to_string(), "Distill tip (Follow-up)"),
    ];
    let quit_label = if app.popup_mode {
        "Close session / quit"
    } else {
        "Quit from Translate Normal"
    };
    let sys_items = vec![
        (tr.command_palette.to_string(), "Open command menu"),
        ("?".into(), "Toggle Help"),
        (tr.quit.to_string(), quit_label),
        (fu.quit.to_string(), "Quit from Follow-up Normal"),
    ];

    HelpLayout::Standard {
        nav: HelpGroup {
            title: "Vim Navigation",
            items: nav_items,
        },
        edit: HelpGroup {
            title: "Editing (Insert Mode)",
            items: edit_items,
        },
        actions: HelpGroup {
            title: "Actions",
            items: action_items,
        },
        sys: HelpGroup {
            title: "System",
            items: sys_items,
        },
    }
}
