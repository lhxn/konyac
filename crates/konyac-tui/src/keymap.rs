use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::fmt;
use unicode_width::UnicodeWidthStr;

/// Strict 1-to-1 key specification (a single chord; arrays/aliases are disallowed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeySpec {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeySpec {
    pub const fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }

    pub const fn char(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::NONE,
        }
    }

    pub const fn ctrl(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::CONTROL,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("KeySpec cannot be empty".into());
        }

        if trimmed.chars().count() == 1 {
            let ch = trimmed.chars().next().unwrap();
            return Ok(Self::normalize_char(ch, KeyModifiers::NONE));
        }

        let parts: Vec<&str> = trimmed.split('+').collect();
        let mut modifiers = KeyModifiers::NONE;
        for &part in &parts[..parts.len() - 1] {
            match part.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                "alt" | "meta" => modifiers |= KeyModifiers::ALT,
                "shift" => modifiers |= KeyModifiers::SHIFT,
                other => return Err(format!("Unknown key modifier '{other}' in '{raw}'")),
            }
        }

        let key_part = parts[parts.len() - 1].trim();
        let code = match key_part.to_ascii_lowercase().as_str() {
            "esc" | "escape" => KeyCode::Esc,
            "enter" | "return" | "cr" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "space" => {
                if modifiers.contains(KeyModifiers::SHIFT) {
                    return Err(format!(
                        "Shift+Space cannot be bound in '{raw}'; terminal events normalize it without Shift"
                    ));
                }
                return Ok(Self::normalize_char(' ', modifiers));
            }
            "backspace" | "bs" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            "f1" => KeyCode::F(1),
            _ => {
                let mut chars = key_part.chars();
                let Some(ch) = chars.next() else {
                    return Err(format!("Missing key name in '{raw}'"));
                };
                if chars.next().is_some() {
                    return Err(format!("Unknown key name '{key_part}' in '{raw}'"));
                }
                if modifiers.contains(KeyModifiers::SHIFT) && !ch.is_ascii_alphabetic() {
                    return Err(format!(
                        "Cannot combine Shift+ with non-alphabetic char '{ch}' in '{raw}'; specify the shifted character directly"
                    ));
                }
                return Ok(Self::normalize_char(ch, modifiers));
            }
        };

        Ok(Self { code, modifiers })
    }

    fn normalize_char(ch: char, mut modifiers: KeyModifiers) -> Self {
        if modifiers.contains(KeyModifiers::CONTROL) || modifiers.contains(KeyModifiers::ALT) {
            if ch.is_ascii_alphabetic() {
                let normalized = if modifiers.contains(KeyModifiers::SHIFT) {
                    ch.to_ascii_uppercase()
                } else {
                    ch.to_ascii_lowercase()
                };
                return Self {
                    code: KeyCode::Char(normalized),
                    modifiers,
                };
            }
            if !ch.is_ascii_alphabetic() {
                modifiers.remove(KeyModifiers::SHIFT);
            }
            return Self {
                code: KeyCode::Char(ch),
                modifiers,
            };
        }

        if ch.is_ascii_alphabetic() && modifiers.contains(KeyModifiers::SHIFT) {
            modifiers.remove(KeyModifiers::SHIFT);
            return Self {
                code: KeyCode::Char(ch.to_ascii_uppercase()),
                modifiers,
            };
        }

        if !ch.is_ascii_alphabetic() && modifiers == KeyModifiers::SHIFT {
            modifiers.remove(KeyModifiers::SHIFT);
        }

        Self {
            code: KeyCode::Char(ch),
            modifiers,
        }
    }

    pub fn from_event(event: KeyEvent) -> Option<Self> {
        if event.kind == KeyEventKind::Release {
            return None;
        }
        let mut modifiers = event.modifiers;
        let code = match event.code {
            KeyCode::Char(ch) => return Some(Self::normalize_char(ch, modifiers)),
            KeyCode::BackTab => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::Tab
            }
            other => other,
        };
        Some(Self { code, modifiers })
    }
}

impl fmt::Display for KeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            f.write_str("Ctrl+")?;
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            f.write_str("Alt+")?;
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            f.write_str("Shift+")?;
        }
        match self.code {
            KeyCode::Esc => f.write_str("Esc"),
            KeyCode::Enter => f.write_str("Enter"),
            KeyCode::Tab => f.write_str("Tab"),
            KeyCode::Backspace => f.write_str("Backspace"),
            KeyCode::Delete => f.write_str("Delete"),
            KeyCode::Up => f.write_str("Up"),
            KeyCode::Down => f.write_str("Down"),
            KeyCode::Left => f.write_str("Left"),
            KeyCode::Right => f.write_str("Right"),
            KeyCode::Home => f.write_str("Home"),
            KeyCode::End => f.write_str("End"),
            KeyCode::PageUp => f.write_str("PageUp"),
            KeyCode::PageDown => f.write_str("PageDown"),
            KeyCode::F(n) => write!(f, "F{n}"),
            KeyCode::Char(' ') => f.write_str("Space"),
            KeyCode::Char(c) => {
                if self.modifiers.contains(KeyModifiers::CONTROL) && c.is_ascii_lowercase() {
                    write!(f, "{}", c.to_ascii_uppercase())
                } else {
                    write!(f, "{c}")
                }
            }
            other => write!(f, "{other:?}"),
        }
    }
}

impl<'de> Deserialize<'de> for KeySpec {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        KeySpec::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalKeys {
    pub back: KeySpec,
}

impl Default for GlobalKeys {
    fn default() -> Self {
        Self {
            back: KeySpec::new(KeyCode::Esc, KeyModifiers::NONE),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsertKeys {
    pub newline: KeySpec,
    pub submit: KeySpec,
}

impl Default for InsertKeys {
    fn default() -> Self {
        Self {
            newline: KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT),
            submit: KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawInsertKeys {
    newline: Option<KeySpec>,
    submit: Option<KeySpec>,
    // Deprecated v1 clipboard paste field: accepted and ignored for legacy `tui.toml` compat.
    paste: Option<KeySpec>,
}

impl<'de> Deserialize<'de> for InsertKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawInsertKeys::deserialize(deserializer)?;
        Ok(resolve_insert_keys(
            raw,
            KeySpec::new(KeyCode::Esc, KeyModifiers::NONE),
        ))
    }
}

fn resolve_insert_keys(raw: RawInsertKeys, global_back: KeySpec) -> InsertKeys {
    let enter = KeySpec::new(KeyCode::Enter, KeyModifiers::NONE);
    let shift_enter = KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT);
    let alt_enter = KeySpec::new(KeyCode::Enter, KeyModifiers::ALT);
    let ctrl_enter = KeySpec::new(KeyCode::Enter, KeyModifiers::CONTROL);
    let ctrl_j = KeySpec::ctrl('j');
    let _ = raw.paste;

    let reserved = [
        global_back,
        KeySpec::new(KeyCode::Left, KeyModifiers::NONE),
        KeySpec::new(KeyCode::Right, KeyModifiers::NONE),
        KeySpec::new(KeyCode::Backspace, KeyModifiers::NONE),
        KeySpec::new(KeyCode::Delete, KeyModifiers::NONE),
    ];
    let pick = |candidates: &[KeySpec], taken: &[Option<KeySpec>]| -> KeySpec {
        for &cand in candidates {
            if !reserved.contains(&cand) && !taken.iter().flatten().any(|&t| t == cand) {
                return cand;
            }
        }
        candidates[0]
    };

    let conflict_with_new_defaults = (raw.submit.is_none()
        && (reserved.contains(&enter) || raw.newline == Some(enter)))
        || (raw.newline.is_none()
            && (reserved.contains(&shift_enter)
                || reserved.contains(&ctrl_j)
                || raw.submit == Some(shift_enter)
                || raw.submit == Some(ctrl_j)));

    // Preserve legacy `(submit: Alt+Enter, newline: Enter)` defaults when a partial config's
    // explicit bindings collide with the new `(submit: Enter, newline: Shift+Enter)` defaults.
    let submit = match raw.submit {
        Some(s) => s,
        None => {
            let order: &[KeySpec] = if conflict_with_new_defaults || raw.newline == Some(enter) {
                &[alt_enter, ctrl_enter, shift_enter, enter]
            } else {
                &[enter, alt_enter, ctrl_enter, shift_enter]
            };
            pick(order, &[raw.newline])
        }
    };
    let newline = match raw.newline {
        Some(nl) => nl,
        None => {
            let order: &[KeySpec] = if submit == shift_enter {
                &[ctrl_j, alt_enter, enter, shift_enter]
            } else if conflict_with_new_defaults && submit != enter {
                &[enter, ctrl_j, alt_enter, shift_enter]
            } else {
                &[shift_enter, ctrl_j, alt_enter, enter]
            };
            pick(order, &[Some(submit)])
        }
    };

    InsertKeys { newline, submit }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslateNormalKeys {
    pub enter_insert: KeySpec,
    pub scroll_down: KeySpec,
    pub scroll_up: KeySpec,
    pub half_page_down: KeySpec,
    pub half_page_up: KeySpec,
    pub copy: KeySpec,
    pub copy_and_quit: KeySpec,
    pub retranslate: KeySpec,
    pub swap_lang: KeySpec,
    pub enter_followup: KeySpec,
    pub extract_vocab: KeySpec,
    pub history: KeySpec,
    pub manual_phrase: KeySpec,
    pub command_palette: KeySpec,
    pub quit: KeySpec,
}

impl Default for TranslateNormalKeys {
    fn default() -> Self {
        Self {
            enter_insert: KeySpec::char('i'),
            scroll_down: KeySpec::char('j'),
            scroll_up: KeySpec::char('k'),
            half_page_down: KeySpec::ctrl('d'),
            half_page_up: KeySpec::ctrl('u'),
            copy: KeySpec::char('y'),
            copy_and_quit: KeySpec::char('Y'),
            retranslate: KeySpec::char('r'),
            swap_lang: KeySpec::char('L'),
            enter_followup: KeySpec::char('f'),
            extract_vocab: KeySpec::char('v'),
            history: KeySpec::char('H'),
            manual_phrase: KeySpec::char('a'),
            command_palette: KeySpec::char(':'),
            quit: KeySpec::char('q'),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawTranslateNormalKeys {
    enter_insert: Option<KeySpec>,
    scroll_down: Option<KeySpec>,
    scroll_up: Option<KeySpec>,
    half_page_down: Option<KeySpec>,
    half_page_up: Option<KeySpec>,
    copy: Option<KeySpec>,
    copy_and_quit: Option<KeySpec>,
    retranslate: Option<KeySpec>,
    swap_lang: Option<KeySpec>,
    // Deprecated v1 image attachment field: accepted and ignored for legacy `tui.toml` compat.
    remove_last_image: Option<KeySpec>,
    enter_followup: Option<KeySpec>,
    extract_vocab: Option<KeySpec>,
    history: Option<KeySpec>,
    // Deprecated v1 candidate strip fields: accepted and ignored for legacy `tui.toml` compat.
    preview_cand_1: Option<KeySpec>,
    preview_cand_2: Option<KeySpec>,
    preview_cand_3: Option<KeySpec>,
    manual_phrase: Option<KeySpec>,
    // Deprecated standalone vocab launcher field: primary workspaces now switch via `Tab` / `Shift+Tab`.
    launch_vocab: Option<KeySpec>,
    command_palette: Option<KeySpec>,
    quit: Option<KeySpec>,
}

impl<'de> Deserialize<'de> for TranslateNormalKeys {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawTranslateNormalKeys::deserialize(deserializer)?;
        let def = Self::default();
        let _ = (
            raw.remove_last_image,
            raw.preview_cand_1,
            raw.preview_cand_2,
            raw.preview_cand_3,
            raw.launch_vocab,
        );
        Ok(Self {
            enter_insert: raw.enter_insert.unwrap_or(def.enter_insert),
            scroll_down: raw.scroll_down.unwrap_or(def.scroll_down),
            scroll_up: raw.scroll_up.unwrap_or(def.scroll_up),
            half_page_down: raw.half_page_down.unwrap_or(def.half_page_down),
            half_page_up: raw.half_page_up.unwrap_or(def.half_page_up),
            copy: raw.copy.unwrap_or(def.copy),
            copy_and_quit: raw.copy_and_quit.unwrap_or(def.copy_and_quit),
            retranslate: raw.retranslate.unwrap_or(def.retranslate),
            swap_lang: raw.swap_lang.unwrap_or(def.swap_lang),
            enter_followup: raw.enter_followup.unwrap_or(def.enter_followup),
            extract_vocab: raw.extract_vocab.unwrap_or(def.extract_vocab),
            history: raw.history.unwrap_or(def.history),
            manual_phrase: raw.manual_phrase.unwrap_or(def.manual_phrase),
            command_palette: raw.command_palette.unwrap_or(def.command_palette),
            quit: raw.quit.unwrap_or(def.quit),
        })
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct FollowupNormalKeys {
    pub enter_insert: KeySpec,
    pub scroll_down: KeySpec,
    pub scroll_up: KeySpec,
    pub half_page_down: KeySpec,
    pub half_page_up: KeySpec,
    pub copy_reply: KeySpec,
    pub distill_tip: KeySpec,
    pub command_palette: KeySpec,
    pub quit: KeySpec,
}

impl Default for FollowupNormalKeys {
    fn default() -> Self {
        Self {
            enter_insert: KeySpec::char('i'),
            scroll_down: KeySpec::char('j'),
            scroll_up: KeySpec::char('k'),
            half_page_down: KeySpec::ctrl('d'),
            half_page_up: KeySpec::ctrl('u'),
            copy_reply: KeySpec::char('y'),
            distill_tip: KeySpec::char('t'),
            command_palette: KeySpec::char(':'),
            quit: KeySpec::char('q'),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CardPreviewKeys {
    pub save: KeySpec,
    pub save_mastered: KeySpec,
}

impl Default for CardPreviewKeys {
    fn default() -> Self {
        Self {
            save: KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
            save_mastered: KeySpec::char('m'),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TipPreviewKeys {
    pub save: KeySpec,
}

impl Default for TipPreviewKeys {
    fn default() -> Self {
        Self {
            save: KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeybindingsConfig {
    pub global: GlobalKeys,
    pub insert: InsertKeys,
    pub translate_normal: TranslateNormalKeys,
    pub followup_normal: FollowupNormalKeys,
    pub card_preview: CardPreviewKeys,
    pub tip_preview: TipPreviewKeys,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawKeybindingsConfig {
    global: GlobalKeys,
    insert: RawInsertKeys,
    translate_normal: TranslateNormalKeys,
    followup_normal: FollowupNormalKeys,
    card_preview: CardPreviewKeys,
    tip_preview: TipPreviewKeys,
}

impl<'de> Deserialize<'de> for KeybindingsConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawKeybindingsConfig::deserialize(deserializer)?;
        let insert = resolve_insert_keys(raw.insert, raw.global.back);
        Ok(Self {
            global: raw.global,
            insert,
            translate_normal: raw.translate_normal,
            followup_normal: raw.followup_normal,
            card_preview: raw.card_preview,
            tip_preview: raw.tip_preview,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Insert,
    TranslateNormal,
    FollowupNormal,
    Wordbook,
    Review,
    VocabWorkbench,
    History,
    CardPreview,
    TipPreview,
    ManualPhrase,
    CommandPalette,
    Help,
}

impl KeybindingsConfig {
    /// True when `spec` is NOT explicitly bound to another primary action in Insert scope.
    pub fn insert_alias_available(&self, spec: KeySpec) -> bool {
        spec != self.global.back && spec != self.insert.submit && spec != self.insert.newline
    }

    /// True when `spec` is NOT explicitly bound to another primary action in Translate Normal scope.
    pub fn translate_alias_available(&self, spec: KeySpec) -> bool {
        let t = &self.translate_normal;
        spec != self.global.back
            && spec != t.enter_insert
            && spec != t.scroll_down
            && spec != t.scroll_up
            && spec != t.half_page_down
            && spec != t.half_page_up
            && spec != t.copy
            && spec != t.copy_and_quit
            && spec != t.retranslate
            && spec != t.swap_lang
            && spec != t.enter_followup
            && spec != t.extract_vocab
            && spec != t.history
            && spec != t.manual_phrase
            && spec != t.command_palette
            && spec != t.quit
    }

    /// True when `spec` is NOT explicitly bound to another primary action in Followup Normal scope.
    pub fn followup_alias_available(&self, spec: KeySpec) -> bool {
        let f = &self.followup_normal;
        spec != self.global.back
            && spec != f.enter_insert
            && spec != f.scroll_down
            && spec != f.scroll_up
            && spec != f.half_page_down
            && spec != f.half_page_up
            && spec != f.copy_reply
            && spec != f.distill_tip
            && spec != f.command_palette
            && spec != f.quit
    }

    pub fn validate(&self) -> Result<(), String> {
        check_scope_collisions(
            "insert",
            &[
                ("global.back", self.global.back),
                (
                    "reserved.left",
                    KeySpec::new(KeyCode::Left, KeyModifiers::NONE),
                ),
                (
                    "reserved.right",
                    KeySpec::new(KeyCode::Right, KeyModifiers::NONE),
                ),
                (
                    "reserved.backspace",
                    KeySpec::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
                (
                    "reserved.delete",
                    KeySpec::new(KeyCode::Delete, KeyModifiers::NONE),
                ),
                ("insert.newline", self.insert.newline),
                ("insert.submit", self.insert.submit),
            ],
        )?;

        check_scope_collisions(
            "manual_phrase",
            &[
                ("global.back", self.global.back),
                (
                    "reserved.confirm",
                    KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                (
                    "reserved.backspace",
                    KeySpec::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
            ],
        )?;

        check_scope_collisions(
            "command_palette",
            &[
                ("global.back", self.global.back),
                (
                    "reserved.confirm",
                    KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
                ),
                ("reserved.up", KeySpec::new(KeyCode::Up, KeyModifiers::NONE)),
                (
                    "reserved.down",
                    KeySpec::new(KeyCode::Down, KeyModifiers::NONE),
                ),
                (
                    "reserved.backspace",
                    KeySpec::new(KeyCode::Backspace, KeyModifiers::NONE),
                ),
            ],
        )?;

        for (scope, chars) in [
            (
                "wordbook",
                "j k g G { } ? : q r l L m S f / n ] p [ s K d D e t T x",
            ),
            ("review", "j k g G ? : q r l L m S f Space R 1 2 3 4"),
        ] {
            let mut keys = vec![
                (
                    "reserved.back",
                    KeySpec::new(KeyCode::Esc, KeyModifiers::NONE),
                ),
                (
                    "reserved.prev_tab",
                    KeySpec::new(KeyCode::Tab, KeyModifiers::SHIFT),
                ),
            ];
            keys.extend(chars.split_whitespace().map(|key| {
                (
                    "reserved.vocab",
                    KeySpec::parse(key).expect("fixed vocab key"),
                )
            }));
            keys.extend(
                [
                    KeyCode::Enter,
                    KeyCode::Tab,
                    KeyCode::Up,
                    KeyCode::Down,
                    KeyCode::PageUp,
                    KeyCode::PageDown,
                    KeyCode::Left,
                    KeyCode::Right,
                    KeyCode::Home,
                    KeyCode::End,
                    KeyCode::Backspace,
                    KeyCode::Delete,
                ]
                .map(|key| ("reserved.vocab", KeySpec::new(key, KeyModifiers::NONE))),
            );
            keys.extend(
                ['a', 'e', 'u', 'w', 'd'].map(|key| ("reserved.vocab", KeySpec::ctrl(key))),
            );
            check_scope_collisions(scope, &keys)?;
        }

        let mut translate = vec![
            ("global.back", self.global.back),
            (
                "translate_normal.enter_insert",
                self.translate_normal.enter_insert,
            ),
            ("translate_normal.copy", self.translate_normal.copy),
            (
                "translate_normal.copy_and_quit",
                self.translate_normal.copy_and_quit,
            ),
            (
                "translate_normal.retranslate",
                self.translate_normal.retranslate,
            ),
            (
                "translate_normal.swap_lang",
                self.translate_normal.swap_lang,
            ),
            (
                "translate_normal.enter_followup",
                self.translate_normal.enter_followup,
            ),
            (
                "translate_normal.extract_vocab",
                self.translate_normal.extract_vocab,
            ),
            ("translate_normal.history", self.translate_normal.history),
            (
                "translate_normal.manual_phrase",
                self.translate_normal.manual_phrase,
            ),
            (
                "translate_normal.command_palette",
                self.translate_normal.command_palette,
            ),
            ("translate_normal.quit", self.translate_normal.quit),
            (
                "reserved.next_tab",
                KeySpec::new(KeyCode::Tab, KeyModifiers::NONE),
            ),
            (
                "reserved.prev_tab",
                KeySpec::new(KeyCode::Tab, KeyModifiers::SHIFT),
            ),
            ("reserved.help", KeySpec::char('?')),
            ("reserved.jump_bottom", KeySpec::char('G')),
            ("reserved.jump_top_prefix", KeySpec::char('g')),
        ];
        translate.extend(navigation_keys(
            self.translate_normal.scroll_up,
            self.translate_normal.scroll_down,
            self.translate_normal.half_page_up,
            self.translate_normal.half_page_down,
        ));
        check_scope_collisions("translate_normal", &translate)?;

        let mut followup = vec![
            ("global.back", self.global.back),
            (
                "followup_normal.enter_insert",
                self.followup_normal.enter_insert,
            ),
            (
                "followup_normal.copy_reply",
                self.followup_normal.copy_reply,
            ),
            (
                "followup_normal.distill_tip",
                self.followup_normal.distill_tip,
            ),
            (
                "followup_normal.command_palette",
                self.followup_normal.command_palette,
            ),
            ("followup_normal.quit", self.followup_normal.quit),
            ("reserved.help", KeySpec::char('?')),
            ("reserved.jump_bottom", KeySpec::char('G')),
            ("reserved.jump_top_prefix", KeySpec::char('g')),
        ];
        followup.extend(navigation_keys(
            self.followup_normal.scroll_up,
            self.followup_normal.scroll_down,
            self.followup_normal.half_page_up,
            self.followup_normal.half_page_down,
        ));
        check_scope_collisions("followup_normal", &followup)?;

        let t = &self.translate_normal;
        let nav = navigation_keys(t.scroll_up, t.scroll_down, t.half_page_up, t.half_page_down);
        let mut card_preview = vec![
            ("global.back", self.global.back),
            ("card_preview.save", self.card_preview.save),
            (
                "card_preview.save_mastered",
                self.card_preview.save_mastered,
            ),
        ];
        card_preview.extend(nav.clone());
        check_scope_collisions("card_preview", &card_preview)?;

        let mut workbench = vec![
            ("global.back", self.global.back),
            ("card_preview.save", self.card_preview.save),
            (
                "card_preview.save_mastered",
                self.card_preview.save_mastered,
            ),
            ("reserved.select", KeySpec::char(' ')),
            (
                "reserved.pane",
                KeySpec::new(KeyCode::Tab, KeyModifiers::NONE),
            ),
            ("reserved.retry", KeySpec::char('r')),
            ("reserved.more", KeySpec::char('n')),
            ("reserved.add", KeySpec::char('a')),
        ];
        let mut history = vec![
            ("global.back", self.global.back),
            ("translate_normal.copy", t.copy),
            (
                "reserved.restore",
                KeySpec::new(KeyCode::Enter, KeyModifiers::NONE),
            ),
            ("reserved.filter", KeySpec::char('/')),
            ("reserved.delete", KeySpec::char('d')),
            ("reserved.clear", KeySpec::char('D')),
        ];
        let list_aliases = [
            ("reserved.jump_top_prefix", KeySpec::char('g')),
            ("reserved.jump_bottom", KeySpec::char('G')),
        ]
        .into_iter()
        .chain(
            [
                ("reserved.next", KeySpec::char('j'), t.scroll_down),
                ("reserved.previous", KeySpec::char('k'), t.scroll_up),
            ]
            .into_iter()
            .filter_map(|(name, alias, configured)| (alias != configured).then_some((name, alias))),
        );
        workbench.extend(nav.clone());
        workbench.extend(list_aliases.clone());
        check_scope_collisions("vocab_workbench", &workbench)?;
        history.extend(nav.clone());
        history.extend(list_aliases);
        check_scope_collisions("history", &history)?;

        let mut tip_preview = vec![
            ("global.back", self.global.back),
            ("tip_preview.save", self.tip_preview.save),
        ];
        tip_preview.extend(nav);
        check_scope_collisions("tip_preview", &tip_preview)?;

        Ok(())
    }

    pub fn footer_hints(
        &self,
        scope: Scope,
        kitty_enhanced: bool,
        streaming: bool,
        has_vocab_source: bool,
    ) -> Vec<(String, &'static str)> {
        match scope {
            Scope::Insert => {
                let shift_enter = KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT);
                let newline_key = if !kitty_enhanced
                    && self.insert.newline == shift_enter
                    && self.insert_alias_available(KeySpec::ctrl('j'))
                {
                    "Ctrl+J".to_string()
                } else {
                    self.insert.newline.to_string()
                };
                let mut hints = Vec::new();
                hints.push((self.insert.submit.to_string(), "Translate/Send"));
                hints.push((newline_key, "Newline"));
                hints.push((
                    self.global.back.to_string(),
                    if streaming { "Cancel" } else { "Normal" },
                ));
                hints
            }
            Scope::TranslateNormal => {
                let mut hints = Vec::new();
                if streaming {
                    hints.push((self.global.back.to_string(), "Cancel"));
                }
                hints.push((self.translate_normal.enter_insert.to_string(), "Insert"));
                if has_vocab_source {
                    hints.push((self.translate_normal.extract_vocab.to_string(), "Extract"));
                } else {
                    hints.push((self.translate_normal.manual_phrase.to_string(), "Phrase"));
                }
                hints.push((self.translate_normal.enter_followup.to_string(), "Ask"));
                hints.push((self.translate_normal.copy.to_string(), "Copy"));
                hints.push((self.translate_normal.history.to_string(), "History"));
                hints.push(("Tab".into(), "Wordbook"));
                hints.push((self.translate_normal.command_palette.to_string(), "Menu"));
                hints.push(("?".into(), "Help"));
                hints
            }
            Scope::FollowupNormal => {
                let mut hints = Vec::new();
                hints.push((
                    self.global.back.to_string(),
                    if streaming { "Cancel" } else { "Back" },
                ));
                hints.push((self.followup_normal.enter_insert.to_string(), "Ask"));
                hints.push(("↑/↓".into(), "Select"));
                hints.push((self.followup_normal.distill_tip.to_string(), "Distill tip"));
                hints.push((self.followup_normal.copy_reply.to_string(), "Copy"));
                hints.push((self.followup_normal.command_palette.to_string(), "Menu"));
                hints.push(("?".into(), "Help"));
                hints
            }
            _ => Vec::new(),
        }
    }
}

/// Packs `(key, label)` footer keycap chips (`[key] Label`) by Unicode display width without
/// clipping mid-word. Always reserves room for the final priority item when present.
pub fn pack_footer_keycaps(
    hints: &[(String, &'static str)],
    max_width: usize,
) -> Vec<(String, &'static str)> {
    let item_width = |key: &str, label: &str| key.width() + 3 + label.width();
    let sep_w = 2;
    if hints.is_empty() || max_width == 0 {
        return Vec::new();
    }

    if hints.len() == 1 {
        return if item_width(&hints[0].0, hints[0].1) <= max_width {
            vec![hints[0].clone()]
        } else {
            Vec::new()
        };
    }

    let last = &hints[hints.len() - 1];
    let last_w = item_width(&last.0, last.1);
    if last_w > max_width {
        return Vec::new();
    }

    let mut chosen = Vec::new();
    let mut used = 0usize;
    let budget_before_last = max_width.saturating_sub(last_w);

    for item in &hints[..hints.len() - 1] {
        let w = item_width(&item.0, item.1);
        let next_used = if chosen.is_empty() {
            w
        } else {
            used + sep_w + w
        };
        if next_used + sep_w <= budget_before_last {
            chosen.push(item.clone());
            used = next_used;
        }
    }

    chosen.push(last.clone());
    chosen
}

fn navigation_keys(
    up: KeySpec,
    down: KeySpec,
    page_up: KeySpec,
    page_down: KeySpec,
) -> impl Iterator<Item = (&'static str, KeySpec)> + Clone {
    [
        ("scroll_up", up, "reserved.up", KeyCode::Up),
        ("scroll_down", down, "reserved.down", KeyCode::Down),
        ("half_page_up", page_up, "reserved.page_up", KeyCode::PageUp),
        (
            "half_page_down",
            page_down,
            "reserved.page_down",
            KeyCode::PageDown,
        ),
    ]
    .into_iter()
    .flat_map(|(name, configured, alias_name, code)| {
        let alias = KeySpec::new(code, KeyModifiers::NONE);
        [
            Some((name, configured)),
            (configured != alias).then_some((alias_name, alias)),
        ]
        .into_iter()
        .flatten()
    })
}

fn check_scope_collisions(scope: &str, entries: &[(&str, KeySpec)]) -> Result<(), String> {
    let mut seen: HashMap<KeySpec, &str> = HashMap::with_capacity(entries.len());
    for &(action, spec) in entries {
        if let Some(prev) = seen.insert(spec, action) {
            return Err(format!(
                "Keybinding collision in scope [{scope}]: '{spec}' is bound to both '{prev}' and '{action}'"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_shift_uppercase_letters_and_parses_f1_delete() {
        let parsed = KeySpec::parse("Y").unwrap();
        let ev_shift = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::SHIFT);
        let ev_upper = KeyEvent::new(KeyCode::Char('Y'), KeyModifiers::NONE);
        assert_eq!(KeySpec::from_event(ev_shift), Some(parsed));
        assert_eq!(KeySpec::from_event(ev_upper), Some(parsed));
        assert_ne!(KeySpec::char('y'), parsed);
        assert!(KeySpec::parse("Shift+1").is_err());

        assert_eq!(KeySpec::parse("F1").unwrap().to_string(), "F1");
        assert_eq!(KeySpec::parse("Del").unwrap().to_string(), "Delete");
    }

    #[test]
    fn space_bindings_match_event_normalization() {
        for (config, modifiers) in [
            ("Space", KeyModifiers::NONE),
            ("Ctrl+Alt+Space", KeyModifiers::CONTROL | KeyModifiers::ALT),
        ] {
            let shifted = KeyEvent::new(KeyCode::Char(' '), modifiers | KeyModifiers::SHIFT);
            assert_eq!(
                KeySpec::from_event(shifted),
                Some(KeySpec::parse(config).unwrap())
            );
        }
        for config in ["Shift+Space", "Ctrl+Shift+Space", "Alt+Shift+Space"] {
            assert!(
                KeySpec::parse(config)
                    .unwrap_err()
                    .contains("Shift+Space cannot be bound")
            );
        }
    }

    #[test]
    fn rejects_overlay_and_followup_shortcut_collisions() {
        for (section, action, chord, scope) in [
            ("global", "back", "Space", "vocab_workbench"),
            ("card_preview", "save", "Tab", "vocab_workbench"),
            ("card_preview", "save_mastered", "r", "vocab_workbench"),
            ("translate_normal", "scroll_up", "n", "vocab_workbench"),
            ("global", "back", "/", "history"),
            ("translate_normal", "copy", "D", "history"),
            ("translate_normal", "scroll_down", "d", "history"),
            ("translate_normal", "half_page_up", "D", "history"),
            ("card_preview", "save", "Down", "card_preview"),
            ("card_preview", "save", "PgUp", "card_preview"),
            ("card_preview", "save_mastered", "Ctrl+D", "card_preview"),
            ("tip_preview", "save", "Up", "tip_preview"),
            ("followup_normal", "quit", "?", "followup_normal"),
            ("followup_normal", "command_palette", "g", "followup_normal"),
            ("followup_normal", "copy_reply", "G", "followup_normal"),
            ("followup_normal", "distill_tip", "Down", "followup_normal"),
            ("followup_normal", "enter_insert", "PgDn", "followup_normal"),
        ] {
            let config: KeybindingsConfig =
                toml::from_str(&format!("[{section}]\n{action} = \"{chord}\"")).unwrap();
            let error = config.validate().unwrap_err();
            assert!(error.contains(&format!("[{scope}]")), "{error}");
        }
    }

    #[test]
    fn accepts_configured_navigation_on_matching_bare_aliases() {
        KeybindingsConfig::default().validate().unwrap();
        let config: KeybindingsConfig = toml::from_str(
            "[translate_normal]\nscroll_down = \"Down\"\nhalf_page_up = \"PgUp\"\n\
             [followup_normal]\nscroll_up = \"Up\"\nhalf_page_down = \"PgDn\"",
        )
        .unwrap();
        config.validate().unwrap();
    }

    #[test]
    fn ignores_key_release_events() {
        let ev = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Release);
        assert_eq!(KeySpec::from_event(ev), None);
    }

    #[test]
    fn supports_legacy_partial_insert_tables_without_spurious_collisions() {
        let cfg_legacy_newline: KeybindingsConfig =
            toml::from_str("[insert]\nnewline = \"Enter\"\n").unwrap();
        assert_eq!(
            cfg_legacy_newline.insert.newline,
            KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
        );
        assert_eq!(
            cfg_legacy_newline.insert.submit,
            KeySpec::new(KeyCode::Enter, KeyModifiers::ALT)
        );
        cfg_legacy_newline.validate().unwrap();

        let cfg_shift_submit: KeybindingsConfig =
            toml::from_str("[insert]\nsubmit = \"Shift+Enter\"\n").unwrap();
        assert_eq!(
            cfg_shift_submit.insert.submit,
            KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT)
        );
        assert_eq!(cfg_shift_submit.insert.newline, KeySpec::ctrl('j'));
        cfg_shift_submit.validate().unwrap();

        let cfg_ctrl_j_paste: KeybindingsConfig =
            toml::from_str("[insert]\npaste = \"Ctrl+J\"\n").unwrap();
        assert_eq!(
            cfg_ctrl_j_paste.insert.newline,
            KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT)
        );
        assert_eq!(
            cfg_ctrl_j_paste.insert.submit,
            KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
        );
        cfg_ctrl_j_paste.validate().unwrap();

        let cfg_ctrl_j_back: KeybindingsConfig =
            toml::from_str("[global]\nback = \"Ctrl+J\"\n").unwrap();
        assert_eq!(
            cfg_ctrl_j_back.insert.newline,
            KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
        );
        assert_eq!(
            cfg_ctrl_j_back.insert.submit,
            KeySpec::new(KeyCode::Enter, KeyModifiers::ALT)
        );
        cfg_ctrl_j_back.validate().unwrap();

        // Explicit identical submit + newline still fails validation
        let cfg_conflict: KeybindingsConfig =
            toml::from_str("[insert]\nsubmit = \"Enter\"\nnewline = \"Enter\"\n").unwrap();
        assert!(cfg_conflict.validate().unwrap_err().contains("insert"));
    }

    #[test]
    fn detects_collision_with_inherited_global_back_and_palette_reserved() {
        let mut kb = KeybindingsConfig::default();
        kb.card_preview.save = KeySpec::new(KeyCode::Esc, KeyModifiers::NONE);
        assert!(kb.validate().unwrap_err().contains("card_preview"));

        let mut kb2 = KeybindingsConfig::default();
        kb2.global.back = KeySpec::new(KeyCode::Up, KeyModifiers::NONE);
        assert!(kb2.validate().unwrap_err().contains("command_palette"));

        let mut kb3 = KeybindingsConfig::default();
        kb3.tip_preview.save = KeySpec::new(KeyCode::PageDown, KeyModifiers::NONE);
        assert!(kb3.validate().unwrap_err().contains("tip_preview"));

        let mut kb4 = KeybindingsConfig::default();
        kb4.tip_preview.save = KeySpec::ctrl('d');
        assert!(kb4.validate().unwrap_err().contains("tip_preview"));
    }

    #[test]
    fn detects_collision_inside_translate_normal() {
        let mut kb = KeybindingsConfig::default();
        kb.translate_normal.quit = KeySpec::char('y');
        let err = kb.validate().unwrap_err();
        assert!(err.contains("translate_normal"));
    }

    #[test]
    fn footer_hints_reflect_custom_bindings_kitty_and_width_packing() {
        let mut kb = KeybindingsConfig::default();
        kb.insert.submit = KeySpec::ctrl('s');
        let hints_legacy = kb.footer_hints(Scope::Insert, false, false, false);
        assert_eq!(hints_legacy[0].0, "Ctrl+S");
        assert_eq!(hints_legacy[1].0, "Ctrl+J");

        let hints_kitty = kb.footer_hints(Scope::Insert, true, false, false);
        assert_eq!(hints_kitty[1].0, "Shift+Enter");

        let normal_hints = kb.footer_hints(Scope::TranslateNormal, true, false, true);
        assert!(normal_hints.contains(&("v".into(), "Extract")));
        assert!(normal_hints.contains(&("f".into(), "Ask")));
        assert!(normal_hints.contains(&("Tab".into(), "Wordbook")));
        assert!(!normal_hints.iter().any(|(_, label)| *label == "Vocab"));

        let packed = pack_footer_keycaps(&normal_hints, 42);
        assert_eq!(packed.last().unwrap().1, "Help");
        let total_w: usize = packed
            .iter()
            .enumerate()
            .map(|(i, (k, l))| k.width() + 3 + l.width() + if i > 0 { 2 } else { 0 })
            .sum();
        assert!(total_w <= 42, "packed width {total_w} exceeded 42");

        // Legacy partial `[translate_normal]` with deprecated fields loads cleanly!
        let legacy_cand: KeybindingsConfig = toml::from_str(
            "[translate_normal]\nremove_last_image = \"x\"\npreview_cand_1 = \"1\"\npreview_cand_2 = \"2\"\npreview_cand_3 = \"3\"\nlaunch_vocab = \"o\"\nhistory = \"H\"\n",
        )
        .unwrap();
        assert_eq!(legacy_cand.translate_normal.history, KeySpec::char('H'));
        legacy_cand.validate().unwrap();

        for tab_key in ["Tab", "Shift+Tab"] {
            let tab_conflict: KeybindingsConfig = toml::from_str(&format!(
                "[translate_normal]\nextract_vocab = \"{tab_key}\"\n"
            ))
            .unwrap();
            assert!(
                tab_conflict
                    .validate()
                    .unwrap_err()
                    .contains("translate_normal")
            );
        }

        // Deprecated `[insert] paste` is accepted cleanly without breaking defaults!
        let p1: KeybindingsConfig = toml::from_str("[insert]\npaste = \"Shift+Enter\"\n").unwrap();
        assert_eq!(
            p1.insert.submit,
            KeySpec::new(KeyCode::Enter, KeyModifiers::NONE)
        );
        assert_eq!(
            p1.insert.newline,
            KeySpec::new(KeyCode::Enter, KeyModifiers::SHIFT)
        );
        p1.validate().unwrap();
        let p2: KeybindingsConfig =
            toml::from_str("[insert]\nsubmit = \"Shift+Enter\"\npaste = \"Ctrl+J\"\n").unwrap();
        p2.validate().unwrap();
        let p3: KeybindingsConfig =
            toml::from_str("[global]\nback = \"Shift+Enter\"\n[insert]\npaste = \"Ctrl+V\"\n")
                .unwrap();
        p3.validate().unwrap();
    }
}
