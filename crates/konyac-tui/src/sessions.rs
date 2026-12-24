use super::{ActiveJobs, App, AppEvent, Cli, merge_stream_chunk, stream_chunk};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use konyac_tui::app::{Mode, View};
use konyac_tui::cli::InitialCapture;
use konyac_tui::keymap::KeySpec;
use konyac_tui::tty_handoff::TtyInputItem;
use konyac_tui::ui::state::{HitMap, UiState, contains};
use konyac_tui::ui::widgets::session_tabs::SessionTab;
use std::task::Poll;
use tokio::sync::mpsc;

pub const MAX_SESSIONS: usize = 12;

// Each app can allocate job IDs starting at one. Never merge completions from
// two sessions, even if both have a translation with the same ID in flight.
pub struct Session {
    pub app: App,
    pub tx: mpsc::UnboundedSender<AppEvent>,
    rx: mpsc::UnboundedReceiver<AppEvent>,
    pub jobs: ActiveJobs,
}
impl Session {
    fn new(app: App) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            app,
            tx,
            rx,
            jobs: ActiveJobs::default(),
        }
    }

    pub fn batch(&mut self, first: AppEvent) -> Vec<AppEvent> {
        let mut events = vec![first];
        for _ in 1..64 {
            let Ok(event) = self.rx.try_recv() else { break };
            let last = events.last_mut().unwrap();
            if stream_chunk(last) {
                if let Some(next) = merge_stream_chunk(last, event) {
                    events.push(next);
                }
            } else {
                events.push(event);
            }
        }
        events
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.jobs.cancel_all();
    }
}

pub struct Sessions {
    items: Vec<Session>,
    active: usize,
    poll_start: usize,
}
impl Sessions {
    pub fn new(app: App) -> Self {
        Self {
            items: vec![Session::new(app)],
            active: 0,
            poll_start: 0,
        }
    }
    pub fn current(&mut self) -> &mut Session {
        &mut self.items[self.active]
    }
    pub fn index(&self) -> usize {
        self.active
    }

    pub fn activate(&mut self, next: usize) {
        if self.active != next {
            let [old, new] = self.items.get_disjoint_mut([self.active, next]).unwrap();
            old.app.swap_shared_history(&mut new.app);
            new.app.kitty_enhanced = old.app.kitty_enhanced;
            self.active = next;
        }
    }

    pub fn open(&mut self, cli: &Cli, text: String, context: Option<String>) -> bool {
        if self.items.len() >= MAX_SESSIONS {
            return false;
        }
        let active = &self.items[self.active].app;
        let capture = InitialCapture {
            text,
            auto_translate: true,
            popup_mode: true,
            ..Default::default()
        };
        let mut app = App::new(cli, active.config.clone(), capture);
        app.context_label = context;
        app.explicit_target_lang
            .clone_from(&active.explicit_target_lang);
        app.explicit_service.clone_from(&active.explicit_service);
        app.explicit_model.clone_from(&active.explicit_model);
        app.explicit_thinking = active.explicit_thinking;
        app.daemon_default_target_lang
            .clone_from(&active.daemon_default_target_lang);
        self.items.push(Session::new(app));
        self.activate(self.items.len() - 1);
        true
    }

    pub fn sync_tabs(&self, ui: &mut UiState) {
        ui.session_tabs.clear();
        if self.items.len() > 1 {
            ui.session_tabs.extend(
                self.items
                    .iter()
                    .enumerate()
                    .map(|(i, session)| SessionTab::from_app(&session.app, i == self.active)),
            );
        }
    }

    pub fn switch_input(&mut self, item: &TtyInputItem, hits: &HitMap) -> bool {
        use crossterm::event::{MouseButton, MouseEventKind};

        let TtyInputItem::Event(Event::Mouse(mouse)) = item else {
            return self.switch_key(item);
        };
        let app = &self.items[self.active].app;
        if app.overlay.is_some() || !app.config.mouse || !mouse.modifiers.is_empty() {
            return false;
        }
        let Some(&(_, index)) = hits
            .session_tabs
            .iter()
            .find(|(rect, _)| contains(*rect, mouse.column, mouse.row))
        else {
            return false;
        };
        let n = self.items.len();
        let next = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if index < n => index,
            MouseEventKind::ScrollUp => (self.active + n - 1) % n,
            MouseEventKind::ScrollDown => (self.active + 1) % n,
            _ => return false,
        };
        self.current().app.pending_g = false;
        self.activate(next);
        true
    }

    fn switch_key(&mut self, item: &TtyInputItem) -> bool {
        let n = self.items.len();
        if n < 2 {
            return false;
        }
        let app = &self.items[self.active].app;
        if app.overlay.is_some() {
            return false;
        }
        let keys = &app.config.keybindings;
        let direction = |key: &crossterm::event::KeyEvent| {
            if key.kind != KeyEventKind::Press {
                return None;
            }
            let spec = KeySpec::from_event(*key)?;
            // Plain keys only belong to the two read-only translation views.
            // Give custom bindings, text fields and vocabulary ratings priority.
            let plain = spec.modifiers.is_empty();
            let free = match (app.mode, app.view) {
                (Mode::Normal, View::Translate) => keys.translate_alias_available(spec),
                (Mode::Normal, View::Followup) => keys.followup_alias_available(spec),
                _ => !plain && keys.insert_alias_available(spec),
            };
            if !free {
                return None;
            }
            let ctrl = KeyModifiers::CONTROL;
            let prev = (self.active + n - 1) % n;
            let next = (self.active + 1) % n;
            match spec.code {
                KeyCode::Tab if spec.modifiers == ctrl => Some(next),
                KeyCode::Tab if spec.modifiers == (ctrl | KeyModifiers::SHIFT) => Some(prev),
                KeyCode::Char('h') if plain => Some(prev),
                KeyCode::Char('l') if plain => Some(next),
                KeyCode::Char(d @ '1'..='9') if plain || spec.modifiers == ctrl => {
                    let index = (d as u8 - b'1') as usize;
                    (index < n).then_some(index)
                }
                _ => None,
            }
        };
        let next = match item {
            TtyInputItem::Event(Event::Key(key)) => direction(key),
            TtyInputItem::KeyWithFallback { primary, fallback } => {
                direction(primary).or_else(|| {
                    // Do not interpret printable fallback text as a navigation key.
                    if fallback.modifiers.contains(KeyModifiers::CONTROL) {
                        direction(fallback)
                    } else {
                        None
                    }
                })
            }
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        self.current().app.pending_g = false;
        self.activate(next);
        true
    }

    // q and copy-and-quit close only the current session. An asynchronous
    // clipboard response can also close a background session.
    pub fn close(&mut self, index: usize) -> bool {
        if self.items.len() == 1 {
            return false;
        }
        if index == self.active {
            self.activate(if index == 0 { 1 } else { index - 1 });
        }
        self.items.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        true
    }

    pub async fn next_event(&mut self) -> (usize, AppEvent) {
        std::future::poll_fn(|cx| {
            for offset in 0..self.items.len() {
                let i = (self.poll_start + offset) % self.items.len();
                if let Poll::Ready(Some(event)) = self.items[i].rx.poll_recv(cx) {
                    self.poll_start = i + 1;
                    return Poll::Ready((i, event));
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use crossterm::event::{KeyEvent, KeyModifiers};
    use konyac_tui::app::Action;
    use konyac_tui::config::TuiConfig;
    #[test]
    fn tab_hit_targets_respect_mouse_setting_and_modals() {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        use konyac_tui::app::Overlay;
        use ratatui::layout::Rect;
        let (cli, mut sessions) = setup();
        assert!(sessions.open(&cli, "word".into(), None));
        let hits = HitMap {
            session_tabs: vec![(Rect::new(2, 1, 10, 1), 0)],
            ..Default::default()
        };
        let mouse = |kind, row| {
            TtyInputItem::Event(Event::Mouse(MouseEvent {
                kind,
                column: 5,
                row,
                modifiers: KeyModifiers::NONE,
            }))
        };
        let click = mouse(MouseEventKind::Down(MouseButton::Left), 1);
        sessions.current().app.overlay = Some(Overlay::Help { scroll: 0 });
        assert!(!sessions.switch_input(&click, &hits));
        sessions.current().app.overlay = None;
        sessions.current().app.config.mouse = false;
        assert!(!sessions.switch_input(&click, &hits));
        sessions.current().app.config.mouse = true;
        assert!(!sessions.switch_input(&mouse(MouseEventKind::ScrollUp, 2), &hits));
        assert_eq!(sessions.index(), 1);
        assert!(sessions.switch_input(&click, &hits));
        assert_eq!(sessions.index(), 0);
        assert!(sessions.switch_input(&mouse(MouseEventKind::ScrollUp, 1), &hits));
        assert_eq!(sessions.index(), 1);
        assert!(sessions.switch_input(&mouse(MouseEventKind::ScrollDown, 1), &hits));
        assert_eq!(sessions.index(), 0);
        let mut ui = UiState::default();
        sessions.sync_tabs(&mut ui);
        assert_eq!(ui.session_tabs.len(), 2);
        assert!(sessions.close(1));
        sessions.sync_tabs(&mut ui);
        assert!(ui.session_tabs.is_empty());
    }

    fn setup() -> (Cli, Sessions) {
        let cli = Cli::parse_from(["konyac-tui", "--popup", "--listen", "/tmp/example.sock"]);
        let app = App::new(
            &cli,
            TuiConfig::default(),
            InitialCapture {
                popup_mode: true,
                ..Default::default()
            },
        );
        (cli, Sessions::new(app))
    }
    fn press(code: KeyCode, mods: KeyModifiers) -> TtyInputItem {
        TtyInputItem::Event(Event::Key(KeyEvent::new(code, mods)))
    }
    fn tab(back: bool) -> TtyInputItem {
        let mods = if back {
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        } else {
            KeyModifiers::CONTROL
        };
        press(KeyCode::Tab, mods)
    }

    #[test]
    fn session_chords_wrap_and_skip_invalid_targets() {
        let (cli, mut sessions) = setup();
        assert!(!sessions.switch_key(&tab(false)));
        for text in ["one", "two"] {
            assert!(sessions.open(&cli, text.into(), None));
        }
        for (back, index) in [(false, 0), (false, 1), (true, 0), (true, 2)] {
            assert!(sessions.switch_key(&tab(back)));
            assert_eq!(sessions.index(), index);
        }
        assert!(sessions.switch_key(&press(KeyCode::Char('2'), KeyModifiers::CONTROL)));
        assert_eq!(sessions.index(), 1);
        assert!(sessions.switch_key(&press(KeyCode::BackTab, KeyModifiers::CONTROL)));
        assert_eq!(sessions.index(), 0);
        for code in [
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Char('2'),
        ] {
            assert!(!sessions.switch_key(&press(code, KeyModifiers::NONE)));
        }
        for ch in ['0', '4', '9'] {
            assert!(!sessions.switch_key(&press(KeyCode::Char(ch), KeyModifiers::CONTROL)));
        }
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            let key = KeyEvent::new_with_kind(KeyCode::Tab, KeyModifiers::CONTROL, kind);
            assert!(!sessions.switch_key(&TtyInputItem::Event(Event::Key(key))));
        }
        assert!(!sessions.switch_key(&TtyInputItem::TextInput("hl2".into())));
        assert_eq!(sessions.index(), 0);
    }

    #[test]
    fn plain_navigation_respects_view_mode_and_custom_bindings() {
        let (cli, mut sessions) = setup();
        let plain = |ch| press(KeyCode::Char(ch), KeyModifiers::NONE);
        for text in ["one", "two"] {
            assert!(sessions.open(&cli, text.into(), None));
        }
        for session in &mut sessions.items {
            session.app.mode = Mode::Normal;
        }
        for (ch, index) in [('l', 0), ('h', 2), ('2', 1)] {
            assert!(sessions.switch_key(&plain(ch)));
            assert_eq!(sessions.index(), index);
        }
        for ch in ['H', 'L', 'j', 'k', '9'] {
            assert!(!sessions.switch_key(&plain(ch)));
        }
        sessions
            .current()
            .app
            .config
            .keybindings
            .translate_normal
            .history = KeySpec::char('h');
        assert!(!sessions.switch_key(&plain('h')));
        for view in [View::Wordbook, View::Review] {
            sessions.current().app.view = view;
            for ch in ['h', 'l', '1'] {
                assert!(!sessions.switch_key(&plain(ch)));
            }
        }
        sessions.current().app.view = View::Followup;
        sessions.current().app.overlay = Some(konyac_tui::app::Overlay::Help { scroll: 0 });
        assert!(!sessions.switch_key(&plain('l')));
        assert!(!sessions.switch_key(&tab(false)));
        sessions.current().app.overlay = None;
        assert!(sessions.switch_key(&plain('l')));
        assert_eq!(sessions.index(), 2);
    }

    #[test]
    fn selection_never_replaces_a_draft_or_its_context() {
        let (cli, mut sessions) = setup();
        let draft = &mut sessions.current().app;
        draft.handle_text_input("草稿abc".into());
        draft.source_cursor = 2;
        draft.context_label = Some("original".into());
        assert!(sessions.open(&cli, "new lookup".into(), Some("second".into())));
        let selection = &mut sessions.current().app;
        assert_eq!(selection.context_label.as_deref(), Some("second"));
        assert!(matches!(
            selection.start_initial_translation_if_needed().as_slice(),
            [Action::StartTranslate { .. }]
        ));
        assert!(sessions.switch_key(&tab(true)));
        let draft = &mut sessions.current().app;
        assert_eq!(draft.mode, Mode::Insert);
        assert_eq!(draft.source_cursor, 2);
        assert_eq!(draft.context_label.as_deref(), Some("original"));
        draft.handle_text_input("!".into());
        assert_eq!(draft.source_text, "草稿!abc");
        assert!(sessions.switch_key(&tab(false)));
        assert_eq!(sessions.current().app.source_text, "new lookup");
        assert!(sessions.close(1));
        assert_eq!(sessions.current().app.source_text, "草稿!abc");
        assert!(!sessions.close(0));
    }

    #[tokio::test]
    async fn overlapping_job_ids_keep_results_separate_and_history_ordered() {
        let (cli, mut sessions) = setup();
        for text in ["first", "second"] {
            assert!(sessions.open(&cli, text.into(), None));
            let session = sessions.current();
            session.app.start_initial_translation_if_needed();
            session
                .tx
                .send(AppEvent::TranslateChunk {
                    job_id: 1,
                    chunk: format!("result {text}"),
                })
                .unwrap();
            session
                .tx
                .send(AppEvent::TranslateDone { job_id: 1 })
                .unwrap();
        }
        for seq in 1..=2 {
            let (i, event) = sessions.next_event().await;
            sessions.activate(i);
            let session = sessions.current();
            for event in session.batch(event) {
                session.app.handle_app_event(event);
            }
            assert_eq!(
                session.app.translation_text,
                format!("result {}", session.app.source_text)
            );
            assert_eq!(session.app.pending_history_ops.len(), seq);
        }
        sessions.activate(0);
        assert_eq!(sessions.current().app.history.len(), 2);
        assert!(sessions.current().app.translation_text.is_empty());
        for _ in 3..MAX_SESSIONS {
            assert!(sessions.open(&cli, "test".into(), None));
        }
        assert!(!sessions.open(&cli, "overflow".into(), None));
        sessions.activate(0);
        assert!(sessions.current().app.source_text.is_empty());
    }
}
