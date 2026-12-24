use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};
#[cfg(not(target_os = "macos"))]
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{Mode, OFlags, fcntl_getfl, fcntl_setfl, open as rustix_open};
use rustix::io::{Errno, FdFlags, fcntl_setfd, read as rustix_read, write as rustix_write};
use rustix::pipe::pipe;
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const KITTY_PUSH_AND_QUERY: &[u8] = b"\x1b[>31u\x1b[?u";
const KITTY_POP: &[u8] = b"\x1b[<u";
const MOUSE_ENABLE: &[u8] = b"\x1b[?1000h\x1b[?1006h";
const MOUSE_DISABLE: &[u8] = b"\x1b[?1006l\x1b[?1000l";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtyInputItem {
    Event(Event),
    TextInput(String),
    KittyEnhanced(bool),
    KeyWithFallback {
        primary: KeyEvent,
        fallback: KeyEvent,
    },
    Warning(String),
}

static ORIG_TERMIOS: OnceLock<Mutex<Option<Termios>>> = OnceLock::new();

fn termios_store() -> &'static Mutex<Option<Termios>> {
    ORIG_TERMIOS.get_or_init(|| Mutex::new(None))
}

pub fn open_controlling_tty() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

/// Ratatui `Backend` bound strictly to `/dev/tty` for sizing and output so
/// redirected `stdout`/`stdin` never cause cursor queries or wrong `TIOCGWINSZ`.
pub struct TtyBackend {
    inner: CrosstermBackend<File>,
    tty_query: File,
}

impl TtyBackend {
    pub fn new(tty_write: File, tty_query: File) -> Self {
        Self {
            inner: CrosstermBackend::new(tty_write),
            tty_query,
        }
    }

    pub fn tty_mut(&mut self) -> &mut File {
        &mut self.tty_query
    }

    pub fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        Backend::flush(&mut self.inner)?;
        self.tty_query.write_all(bytes)?;
        self.tty_query.flush()
    }
}

fn split_after_space_gaps<'a>(
    cells: &'a [(u16, u16, &'a Cell)],
) -> Vec<&'a [(u16, u16, &'a Cell)]> {
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut prev_row: Option<u16> = None;
    let mut space_run = 0usize;
    for (idx, &(_, y, cell)) in cells.iter().enumerate() {
        if prev_row != Some(y) {
            prev_row = Some(y);
            space_run = 0;
        }
        if cell.symbol() == " " {
            space_run += 1;
        } else {
            if space_run >= 2 && idx > start {
                chunks.push(&cells[start..idx]);
                start = idx;
            }
            space_run = 0;
        }
    }
    if start < cells.len() {
        chunks.push(&cells[start..]);
    }
    chunks
}

impl Backend for TtyBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let cells: Vec<_> = content.collect();
        for chunk in split_after_space_gaps(&cells) {
            self.inner.draw(chunk.iter().copied())?;
        }
        Ok(())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(Position::ORIGIN)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn size(&self) -> io::Result<Size> {
        let ws = tcgetwinsize(&self.tty_query).map_err(io::Error::from)?;
        Ok(Size {
            width: ws.ws_col.max(1),
            height: ws.ws_row.max(1),
        })
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        let ws = tcgetwinsize(&self.tty_query).map_err(io::Error::from)?;
        Ok(WindowSize {
            columns_rows: Size {
                width: ws.ws_col.max(1),
                height: ws.ws_row.max(1),
            },
            pixels: Size {
                width: ws.ws_xpixel,
                height: ws.ws_ypixel,
            },
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

pub type TuiTerminal = Terminal<TtyBackend>;

pub struct TtySessionGuard;

impl Drop for TtySessionGuard {
    fn drop(&mut self) {
        let _ = restore_tui_terminal();
    }
}

fn enable_tty_raw(tty: &File) -> io::Result<()> {
    let orig = tcgetattr(tty).map_err(io::Error::from)?;
    {
        let mut guard = termios_store().lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(orig.clone());
        }
    }
    let mut raw = orig;
    raw.make_raw();
    tcsetattr(tty, OptionalActions::Now, &raw).map_err(io::Error::from)?;
    Ok(())
}

fn restore_saved_termios(tty: &File) -> io::Result<()> {
    let saved = {
        let guard = termios_store().lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    };
    if let Some(orig) = saved {
        tcsetattr(tty, OptionalActions::Now, &orig).map_err(io::Error::from)?;
    }
    Ok(())
}

fn apply_tui_modes(tty: &mut File, enable_mouse: bool) -> io::Result<()> {
    enable_tty_raw(tty)?;
    execute!(tty, EnterAlternateScreen, EnableBracketedPaste)?;
    if enable_mouse {
        tty.write_all(MOUSE_ENABLE)?;
    }
    // Push Kitty flags: Disambiguate (1) | EventTypes (2) | AlternateKeys (4) | AllKeys (8) | AssociatedText (16) = 31,
    // and query active flags so the reader can detect unambiguous Esc (`CSI ? <flags> u`) support.
    tty.write_all(KITTY_PUSH_AND_QUERY)?;
    tty.flush()
}

fn leave_tui_modes(tty: &mut File) -> io::Result<()> {
    let pop_res = tty.write_all(KITTY_POP);
    let mouse_res = tty.write_all(MOUSE_DISABLE);
    let seq_res = execute!(tty, DisableBracketedPaste, LeaveAlternateScreen);
    let flush_res = tty.flush();
    let tc_res = restore_saved_termios(tty);
    pop_res?;
    mouse_res?;
    seq_res?;
    flush_res?;
    tc_res
}

pub fn enter_tui_terminal(enable_mouse: bool) -> io::Result<(TuiTerminal, TtySessionGuard)> {
    let mut tty_write = open_controlling_tty()?;
    let tty_query = tty_write.try_clone()?;

    // Save original termios BEFORE any mutation, then install RAII drop guard.
    let orig = tcgetattr(&tty_write).map_err(io::Error::from)?;
    {
        let mut guard = termios_store().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(orig);
    }
    let session_guard = TtySessionGuard;

    apply_tui_modes(&mut tty_write, enable_mouse)?;

    let backend = TtyBackend::new(tty_write, tty_query);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    Ok((terminal, session_guard))
}

pub fn restore_tui_terminal() -> io::Result<()> {
    let mut tty = open_controlling_tty()?;
    leave_tui_modes(&mut tty)
}

pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_tui_terminal();
        prev(info);
    }));
}

const ESC_DISAMBIGUATION_WINDOW: Duration = Duration::from_millis(20);
const MAX_PASTE_BYTES: usize = 4 * 1024 * 1024;
const INPUT_COMPACT_THRESHOLD: usize = 4096;
const MAX_CSI_PARAMS_BYTES: usize = 128;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const ORPHAN_PASTE_TAIL: &[u8] = b"[200~";

#[derive(Debug, Default)]
struct TtyInputParser {
    buf: Vec<u8>,
    head: usize,
    kitty_enhanced: bool,
    orphan_paste_armed: bool,
    orphan_buf: Vec<u8>,
    in_paste: bool,
    paste_buf: Vec<u8>,
    paste_overflowed: bool,
    pending_esc_since: Option<Instant>,
}

impl TtyInputParser {
    fn feed(&mut self, bytes: &[u8], now: Instant, out: &mut Vec<TtyInputItem>) {
        if !bytes.is_empty() {
            if self.orphan_paste_armed {
                self.consume_orphan_paste_bytes(bytes, now, out);
            } else {
                self.buf.extend_from_slice(bytes);
            }
            self.pending_esc_since = None;
        }

        self.drain_buffer(now, out);
    }

    fn consume_orphan_paste_bytes(
        &mut self,
        bytes: &[u8],
        _now: Instant,
        _out: &mut Vec<TtyInputItem>,
    ) {
        let mut idx = 0usize;
        while idx < bytes.len() && self.orphan_paste_armed {
            let b = bytes[idx];
            let expected = ORPHAN_PASTE_TAIL[self.orphan_buf.len()];
            if b == expected {
                self.orphan_buf.push(b);
                idx += 1;
                if self.orphan_buf.len() == ORPHAN_PASTE_TAIL.len() {
                    // Complete delayed split `[200~`: enter bracketed paste quarantine immediately!
                    self.orphan_buf.clear();
                    self.orphan_paste_armed = false;
                    self.in_paste = true;
                    self.paste_buf.clear();
                    self.paste_overflowed = false;
                    break;
                }
            } else {
                self.orphan_paste_armed = false;
                if !self.orphan_buf.is_empty() {
                    let prefix = std::mem::take(&mut self.orphan_buf);
                    self.buf.extend_from_slice(&prefix);
                }
                break;
            }
        }
        if idx < bytes.len() {
            self.buf.extend_from_slice(&bytes[idx..]);
        }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.head..]
    }

    fn compact_buffer(&mut self) {
        if self.unread().is_empty() {
            self.buf.clear();
            self.head = 0;
        } else if self.head >= INPUT_COMPACT_THRESHOLD && self.head >= self.unread().len() {
            self.buf.copy_within(self.head.., 0);
            self.buf.truncate(self.buf.len() - self.head);
            self.head = 0;
        }
    }

    fn drain_buffer(&mut self, now: Instant, out: &mut Vec<TtyInputItem>) {
        loop {
            if self.in_paste {
                if !self.consume_paste(out) {
                    break;
                }
                continue;
            }

            if self.unread().is_empty() {
                break;
            }

            match self.step_normal(now, out) {
                StepOutcome::Consumed => {}
                StepOutcome::NeedMoreBytes => break,
            }
        }
        self.compact_buffer();
    }

    fn next_timeout(&self, now: Instant) -> Option<Duration> {
        if self.kitty_enhanced {
            None
        } else {
            self.pending_esc_since.map(|since| {
                ESC_DISAMBIGUATION_WINDOW.saturating_sub(now.saturating_duration_since(since))
            })
        }
    }

    fn flush_expired(&mut self, now: Instant, out: &mut Vec<TtyInputItem>) {
        if !self.in_paste
            && !self.kitty_enhanced
            && let Some(since) = self.pending_esc_since
            && now.saturating_duration_since(since) >= ESC_DISAMBIGUATION_WINDOW
        {
            self.pending_esc_since = None;
            if self.unread().first() == Some(&0x1b) {
                self.head += 1;
                out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Esc,
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ))));
                // Arm legacy orphan paste quarantine in case `[200~` arrives split across delays.
                // Keep any matching partial prefix quarantined indefinitely until completion or mismatch.
                self.orphan_paste_armed = true;
                self.orphan_buf.clear();
                self.drain_buffer(now, out);
            }
        }
    }

    fn consume_paste(&mut self, out: &mut Vec<TtyInputItem>) -> bool {
        if let Some(pos) = find_subslice(self.unread(), PASTE_END) {
            if !self.paste_overflowed {
                if self.paste_buf.len().saturating_add(pos) > MAX_PASTE_BYTES {
                    self.paste_overflowed = true;
                    self.paste_buf.clear();
                } else {
                    self.paste_buf
                        .extend_from_slice(&self.buf[self.head..self.head + pos]);
                }
            }
            self.head += pos + PASTE_END.len();
            self.in_paste = false;
            if self.paste_overflowed {
                self.paste_overflowed = false;
                self.paste_buf.clear();
                out.push(TtyInputItem::Warning(
                    "Bracketed paste exceeded 4 MiB limit and was discarded".into(),
                ));
            } else {
                let text = String::from_utf8_lossy(&self.paste_buf)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n");
                self.paste_buf.clear();
                out.push(TtyInputItem::Event(Event::Paste(text)));
            }
            return !self.unread().is_empty();
        }

        // Keep only any trailing proper prefix of PASTE_END in self.buf in case it's split across reads.
        let keep = longest_suffix_prefix(self.unread(), PASTE_END);
        let safe_end = self.unread().len().saturating_sub(keep);
        if safe_end > 0 {
            if !self.paste_overflowed {
                if self.paste_buf.len().saturating_add(safe_end) > MAX_PASTE_BYTES {
                    self.paste_overflowed = true;
                    self.paste_buf.clear();
                } else {
                    self.paste_buf
                        .extend_from_slice(&self.buf[self.head..self.head + safe_end]);
                }
            }
            self.head += safe_end;
        }
        false
    }

    fn step_normal(&mut self, now: Instant, out: &mut Vec<TtyInputItem>) -> StepOutcome {
        let first = self.unread()[0];
        if first == 0x1b {
            return self.step_escape(now, out);
        }

        if let Some(code_and_mods) = decode_single_control(first) {
            self.head += 1;
            out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                code_and_mods.0,
                code_and_mods.1,
                KeyEventKind::Press,
            ))));
            return StepOutcome::Consumed;
        }

        if first < 0x80 {
            self.head += 1;
            if first >= 0x20 && first != 0x7f {
                out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(first as char),
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ))));
            }
            return StepOutcome::Consumed;
        }

        match decode_utf8_prefix(self.unread()) {
            Utf8Prefix::Complete(ch, len) => {
                self.head += len;
                out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(ch),
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ))));
                StepOutcome::Consumed
            }
            Utf8Prefix::NeedMore => StepOutcome::NeedMoreBytes,
            Utf8Prefix::Invalid => {
                self.head += 1;
                StepOutcome::Consumed
            }
        }
    }

    fn step_escape(&mut self, now: Instant, out: &mut Vec<TtyInputItem>) -> StepOutcome {
        if self.unread().len() == 1 {
            if !self.kitty_enhanced {
                self.pending_esc_since = Some(now);
            }
            return StepOutcome::NeedMoreBytes;
        }

        if self.unread().starts_with(PASTE_START) {
            self.head += PASTE_START.len();
            self.in_paste = true;
            self.paste_buf.clear();
            self.paste_overflowed = false;
            return StepOutcome::Consumed;
        }
        if PASTE_START.starts_with(self.unread()) {
            return StepOutcome::NeedMoreBytes;
        }

        let second = self.unread()[1];
        if second == b'[' {
            return self.step_csi(out);
        }
        if second == b'O' {
            if self.unread().len() < 3 {
                return StepOutcome::NeedMoreBytes;
            }
            let third = self.unread()[2];
            self.head += 3;
            if let Some(code) = decode_ss3_final(third) {
                out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    code,
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ))));
            }
            return StepOutcome::Consumed;
        }

        // Legacy Alt+<key>
        if let Some((code, mut mods)) = decode_single_control(second) {
            self.head += 2;
            mods.insert(KeyModifiers::ALT);
            out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                code,
                mods,
                KeyEventKind::Press,
            ))));
            return StepOutcome::Consumed;
        }
        if second == 0x1b {
            self.head += 1;
            out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Esc,
                KeyModifiers::NONE,
                KeyEventKind::Press,
            ))));
            return StepOutcome::Consumed;
        }
        if second < 0x80 {
            self.head += 2;
            out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(second as char),
                KeyModifiers::ALT,
                KeyEventKind::Press,
            ))));
            return StepOutcome::Consumed;
        }

        match decode_utf8_prefix(&self.unread()[1..]) {
            Utf8Prefix::Complete(ch, len) => {
                self.head += 1 + len;
                out.push(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(ch),
                    KeyModifiers::ALT,
                    KeyEventKind::Press,
                ))));
                StepOutcome::Consumed
            }
            Utf8Prefix::NeedMore => StepOutcome::NeedMoreBytes,
            Utf8Prefix::Invalid => {
                self.head += 2;
                StepOutcome::Consumed
            }
        }
    }

    fn step_csi(&mut self, out: &mut Vec<TtyInputItem>) -> StepOutcome {
        let mut idx = 2;
        while idx < self.unread().len() {
            let b = self.unread()[idx];
            if (0x40..=0x7e).contains(&b) {
                let params_raw = &self.unread()[2..idx];
                let final_byte = b;
                if final_byte == b'u' && params_raw.starts_with(b"?") {
                    if let Ok(flags) = std::str::from_utf8(&params_raw[1..])
                        && let Ok(val) = flags.parse::<u32>()
                    {
                        let enhanced = (val & 1) != 0;
                        self.kitty_enhanced = enhanced;
                        out.push(TtyInputItem::KittyEnhanced(enhanced));
                    }
                    self.head += idx + 1;
                    return StepOutcome::Consumed;
                }
                let item = decode_csi_sequence(params_raw, final_byte);
                self.head += idx + 1;
                if let Some(ev) = item {
                    out.push(ev);
                }
                return StepOutcome::Consumed;
            }
            if idx - 2 >= MAX_CSI_PARAMS_BYTES {
                // Malformed/unterminated CSI: discard ESC+[ and resync.
                self.head += 2;
                return StepOutcome::Consumed;
            }
            idx += 1;
        }
        StepOutcome::NeedMoreBytes
    }
}

enum StepOutcome {
    Consumed,
    NeedMoreBytes,
}

enum Utf8Prefix {
    Complete(char, usize),
    NeedMore,
    Invalid,
}

fn decode_utf8_prefix(bytes: &[u8]) -> Utf8Prefix {
    if bytes.is_empty() {
        return Utf8Prefix::NeedMore;
    }
    let first = bytes[0];
    let width = if first & 0b1110_0000 == 0b1100_0000 {
        2
    } else if first & 0b1111_0000 == 0b1110_0000 {
        3
    } else if first & 0b1111_1000 == 0b1111_0000 {
        4
    } else {
        return Utf8Prefix::Invalid;
    };
    if bytes.len() < width {
        return Utf8Prefix::NeedMore;
    }
    match std::str::from_utf8(&bytes[..width]) {
        Ok(s) => match s.chars().next() {
            Some(ch) => Utf8Prefix::Complete(ch, width),
            None => Utf8Prefix::Invalid,
        },
        Err(_) => Utf8Prefix::Invalid,
    }
}

fn decode_single_control(byte: u8) -> Option<(KeyCode, KeyModifiers)> {
    match byte {
        b'\r' => Some((KeyCode::Enter, KeyModifiers::NONE)),
        b'\n' => Some((KeyCode::Char('j'), KeyModifiers::CONTROL)),
        b'\t' => Some((KeyCode::Tab, KeyModifiers::NONE)),
        0x7f | 0x08 => Some((KeyCode::Backspace, KeyModifiers::NONE)),
        0x00 => Some((KeyCode::Char(' '), KeyModifiers::CONTROL)),
        0x01..=0x1a => {
            let letter = (b'a' + (byte - 1)) as char;
            Some((KeyCode::Char(letter), KeyModifiers::CONTROL))
        }
        _ => None,
    }
}

fn decode_ss3_final(byte: u8) -> Option<KeyCode> {
    match byte {
        b'A' => Some(KeyCode::Up),
        b'B' => Some(KeyCode::Down),
        b'C' => Some(KeyCode::Right),
        b'D' => Some(KeyCode::Left),
        b'H' => Some(KeyCode::Home),
        b'F' => Some(KeyCode::End),
        b'P' => Some(KeyCode::F(1)),
        _ => None,
    }
}

fn decode_csi_modifiers(param: Option<u32>) -> Option<KeyModifiers> {
    let mod_val = param.unwrap_or(1);
    let bits = mod_val.saturating_sub(1);
    // Reject unrecognized modifier bits above NumLock (bit 7 = 128).
    if bits & !0xff != 0 {
        return None;
    }
    let mut mods = KeyModifiers::NONE;
    if bits & 1 != 0 {
        mods.insert(KeyModifiers::SHIFT);
    }
    if bits & 2 != 0 {
        mods.insert(KeyModifiers::ALT);
    }
    if bits & 4 != 0 {
        mods.insert(KeyModifiers::CONTROL);
    }
    if bits & 8 != 0 {
        mods.insert(KeyModifiers::SUPER);
    }
    if bits & 16 != 0 {
        mods.insert(KeyModifiers::HYPER);
    }
    if bits & 32 != 0 {
        mods.insert(KeyModifiers::META);
    }
    Some(mods)
}

fn parse_csi_mods_and_kind(field: Option<&str>) -> Option<(KeyModifiers, KeyEventKind)> {
    let Some(field) = field.filter(|s| !s.is_empty()) else {
        return Some((KeyModifiers::NONE, KeyEventKind::Press));
    };
    let mut subs = field.split(':');
    let mod_str = subs.next().unwrap_or("");
    let mod_param = if mod_str.is_empty() {
        None
    } else {
        Some(mod_str.parse::<u32>().ok()?)
    };
    let kind_str = subs.next().unwrap_or("");
    let kind_param = if kind_str.is_empty() {
        None
    } else {
        Some(kind_str.parse::<u32>().ok()?)
    };
    let mods = decode_csi_modifiers(mod_param)?;
    let kind = match kind_param {
        Some(2) => KeyEventKind::Repeat,
        Some(3) => KeyEventKind::Release,
        Some(1) | None => KeyEventKind::Press,
        Some(_) => return None,
    };
    Some((mods, kind))
}

fn decode_sgr_mouse(params_str: &str, final_byte: u8) -> Option<TtyInputItem> {
    let rest = params_str.strip_prefix('<')?;
    let mut parts = rest.split(';');
    let cb = parts.next()?.parse::<u16>().ok()?;
    let cx = parts.next()?.parse::<u16>().ok()?;
    let cy = parts.next()?.parse::<u16>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    let mut modifiers = KeyModifiers::NONE;
    if cb & 4 != 0 {
        modifiers.insert(KeyModifiers::SHIFT);
    }
    if cb & 8 != 0 {
        modifiers.insert(KeyModifiers::ALT);
    }
    if cb & 16 != 0 {
        modifiers.insert(KeyModifiers::CONTROL);
    }

    let kind = if cb & 64 != 0 {
        match cb & 3 {
            0 => MouseEventKind::ScrollUp,
            1 => MouseEventKind::ScrollDown,
            2 => MouseEventKind::ScrollLeft,
            3 => MouseEventKind::ScrollRight,
            _ => return None,
        }
    } else if cb & 32 != 0 {
        let btn = match cb & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => return None,
        };
        MouseEventKind::Drag(btn)
    } else {
        let btn = match cb & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            2 => MouseButton::Right,
            _ => return None,
        };
        if final_byte == b'm' {
            MouseEventKind::Up(btn)
        } else {
            MouseEventKind::Down(btn)
        }
    };

    Some(TtyInputItem::Event(Event::Mouse(MouseEvent {
        kind,
        column: cx.saturating_sub(1),
        row: cy.saturating_sub(1),
        modifiers,
    })))
}

fn decode_csi_sequence(params_raw: &[u8], final_byte: u8) -> Option<TtyInputItem> {
    let params_str = std::str::from_utf8(params_raw).ok()?;
    if params_str.starts_with('<') && matches!(final_byte, b'M' | b'm') {
        return decode_sgr_mouse(params_str, final_byte);
    }
    let fields: Vec<&str> = if params_str.is_empty() {
        Vec::new()
    } else {
        params_str.split(';').collect()
    };

    match final_byte {
        b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'P' => {
            let (mods, kind) = parse_csi_mods_and_kind(fields.get(1).copied())?;
            let code = match final_byte {
                b'A' => KeyCode::Up,
                b'B' => KeyCode::Down,
                b'C' => KeyCode::Right,
                b'D' => KeyCode::Left,
                b'H' => KeyCode::Home,
                b'F' => KeyCode::End,
                b'P' => KeyCode::F(1),
                _ => return None,
            };
            Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                code, mods, kind,
            ))))
        }
        b'Z' => Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        )))),
        b'~' => {
            let first = fields.first()?.split(':').next()?.parse::<u32>().ok()?;
            // xterm modifyOtherKeys: CSI 27 ; mod ; code ~
            if first == 27 && fields.len() >= 3 {
                let (mods, kind) = parse_csi_mods_and_kind(fields.get(1).copied())?;
                let codepoint = fields[2].parse::<u32>().ok()?;
                let code = decode_unicode_keycode(codepoint)?;
                return Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    code, mods, kind,
                ))));
            }
            let (mods, kind) = parse_csi_mods_and_kind(fields.get(1).copied())?;
            let code = match first {
                1 | 7 => KeyCode::Home,
                3 => KeyCode::Delete,
                4 | 8 => KeyCode::End,
                5 => KeyCode::PageUp,
                6 => KeyCode::PageDown,
                11 => KeyCode::F(1),
                _ => return None,
            };
            Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                code, mods, kind,
            ))))
        }
        b'u' => {
            // Kitty keyboard protocol:
            // CSI codepoint[:shifted[:base]] ; [modifiers][:event_type] [; text_cp1[:text_cp2...]] u
            // Note: DO NOT flip `kitty_enhanced = true` here — a terminal may send CSI u for
            // specific keys while still sending bare 0x1b for physical Esc unless `\x1b[?flags u`
            // explicitly confirmed progressive enhancement!
            let mut key_subs = fields.first()?.split(':');
            let codepoint = key_subs.next()?.parse::<u32>().ok()?;
            let shifted = key_subs
                .next()
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u32>().ok());
            let base_layout = key_subs
                .next()
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u32>().ok());
            let (mods, kind) = parse_csi_mods_and_kind(fields.get(1).copied())?;

            let has_action_mod = mods.intersects(
                KeyModifiers::CONTROL
                    | KeyModifiers::ALT
                    | KeyModifiers::SUPER
                    | KeyModifiers::HYPER
                    | KeyModifiers::META,
            );

            let associated_text: String = fields
                .get(2)
                .copied()
                .filter(|s| !s.is_empty())
                .map(|tf| {
                    tf.split(':')
                        .filter_map(|cp| cp.parse::<u32>().ok())
                        .filter_map(char::from_u32)
                        .filter(|ch| !ch.is_control())
                        .collect()
                })
                .unwrap_or_default();

            // Keycode 0 represents pure text / IME events with NO key identity:
            // route through TextInput so it inserts text cleanly without triggering shortcuts!
            if codepoint == 0 {
                if kind == KeyEventKind::Release || associated_text.is_empty() {
                    return None;
                }
                return Some(TtyInputItem::TextInput(associated_text));
            }

            // Multi-codepoint associated text (e.g. IME committing "中文") must never lose trailing chars.
            if !has_action_mod && associated_text.chars().count() > 1 {
                if kind == KeyEventKind::Release {
                    return None;
                }
                return Some(TtyInputItem::TextInput(associated_text));
            }

            // Decode Kitty functional keys (keypad, F1) BEFORE printable fallback, and reject
            // standalone modifiers & unmapped PUA keycodes (57344..=63743 / 0xE000..=0xF8FF)
            // so pressing Shift/Ctrl/Alt/Super/CapsLock never inserts a PUA tofu glyph!
            if let Some(kp_char) = decode_kitty_keypad_printable(codepoint) {
                let ch = if !has_action_mod
                    && associated_text.chars().count() == 1
                    && let Some(text_ch) = associated_text.chars().next()
                {
                    text_ch
                } else {
                    kp_char
                };
                return Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(ch),
                    mods,
                    kind,
                ))));
            }
            if let Some(func_code) = decode_kitty_functional_keycode(codepoint) {
                return Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    func_code, mods, kind,
                ))));
            }
            if is_kitty_pua(codepoint) {
                return None;
            }

            if !has_action_mod && let Some(ch) = associated_text.chars().next() {
                return Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(ch),
                    mods,
                    kind,
                ))));
            }

            // Decode shifted printable key first; for modified CSI `u` sequences with a distinct
            // base-layout codepoint (e.g. Dvorak `CSI 97::113;5u` or Cyrillic `CSI 1084::113;5u`),
            // emit both the layout-specific key and its base-layout fallback so explicit layout
            // bindings win before falling back to base-layout shortcuts.
            let code = if let Some(cp) = shifted
                && mods.contains(KeyModifiers::SHIFT)
                && !has_action_mod
                && !is_kitty_pua(cp)
                && let Some(ch) = char::from_u32(cp)
                && !ch.is_control()
            {
                KeyCode::Char(ch)
            } else {
                match decode_unicode_keycode(codepoint) {
                    Some(primary_code) => {
                        if has_action_mod
                            && let Some(base_cp) = base_layout
                            && let Some(fallback_code) = decode_unicode_keycode(base_cp)
                            && fallback_code != primary_code
                        {
                            return Some(TtyInputItem::KeyWithFallback {
                                primary: KeyEvent::new_with_kind(primary_code, mods, kind),
                                fallback: KeyEvent::new_with_kind(fallback_code, mods, kind),
                            });
                        }
                        primary_code
                    }
                    None if has_action_mod => {
                        let base_cp = base_layout?;
                        decode_unicode_keycode(base_cp)?
                    }
                    None => return None,
                }
            };
            Some(TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                code, mods, kind,
            ))))
        }
        _ => None,
    }
}

fn is_kitty_pua(codepoint: u32) -> bool {
    (0xE000..=0xF8FF).contains(&codepoint)
}

fn decode_kitty_keypad_printable(codepoint: u32) -> Option<char> {
    match codepoint {
        57399..=57408 => char::from_u32(b'0' as u32 + (codepoint - 57399)),
        57409 => Some('.'),
        57410 => Some('/'),
        57411 => Some('*'),
        57412 => Some('-'),
        57413 => Some('+'),
        57415 => Some('='),
        57416 => Some(','), // KP_SEPARATOR (prefers associated_text when supplied)
        _ => None,
    }
}

fn decode_kitty_functional_keycode(codepoint: u32) -> Option<KeyCode> {
    match codepoint {
        57364 => Some(KeyCode::F(1)),
        57414 => Some(KeyCode::Enter),
        57417 => Some(KeyCode::Left),
        57418 => Some(KeyCode::Right),
        57419 => Some(KeyCode::Up),
        57420 => Some(KeyCode::Down),
        57421 => Some(KeyCode::PageUp),
        57422 => Some(KeyCode::PageDown),
        57423 => Some(KeyCode::Home),
        57424 => Some(KeyCode::End),
        57425 => Some(KeyCode::Insert),
        57426 => Some(KeyCode::Delete),
        _ => None,
    }
}

fn decode_unicode_keycode(codepoint: u32) -> Option<KeyCode> {
    if let Some(kp_char) = decode_kitty_keypad_printable(codepoint) {
        return Some(KeyCode::Char(kp_char));
    }
    if let Some(func_code) = decode_kitty_functional_keycode(codepoint) {
        return Some(func_code);
    }
    if is_kitty_pua(codepoint) {
        return None;
    }
    match codepoint {
        27 => Some(KeyCode::Esc),
        13 => Some(KeyCode::Enter),
        9 => Some(KeyCode::Tab),
        127 | 8 => Some(KeyCode::Backspace),
        other => char::from_u32(other)
            .filter(|ch| !ch.is_control())
            .map(KeyCode::Char),
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn longest_suffix_prefix(haystack: &[u8], needle: &[u8]) -> usize {
    let max_len = haystack.len().min(needle.len().saturating_sub(1));
    for len in (1..=max_len).rev() {
        if haystack[haystack.len() - len..] == needle[..len] {
            return len;
        }
    }
    0
}

fn create_wakeup_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (rd, wr) = pipe().map_err(io::Error::from)?;
    for fd in [&rd, &wr] {
        fcntl_setfd(fd, FdFlags::CLOEXEC).map_err(io::Error::from)?;
        let flags = fcntl_getfl(fd).map_err(io::Error::from)?;
        fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(io::Error::from)?;
    }
    Ok((rd, wr))
}

#[cfg(not(target_os = "macos"))]
fn wait_for_tty_or_wake(
    tty_fd: &OwnedFd,
    wake_rx: &OwnedFd,
    timeout: Option<Duration>,
) -> io::Result<(bool, bool)> {
    let ts = timeout.map(|dur| Timespec {
        tv_sec: dur.as_secs() as i64,
        tv_nsec: dur.subsec_nanos() as i64,
    });
    let mut fds = [
        PollFd::new(tty_fd, PollFlags::IN),
        PollFd::new(wake_rx, PollFlags::IN),
    ];
    poll(&mut fds, ts.as_ref()).map_err(io::Error::from)?;
    let tty_revents = fds[0].revents();
    let tty_ready = tty_revents.contains(PollFlags::IN)
        || tty_revents.contains(PollFlags::HUP)
        || tty_revents.contains(PollFlags::ERR);
    let wake_ready = !fds[1].revents().is_empty();
    Ok((tty_ready, wake_ready))
}

#[cfg(target_os = "macos")]
fn wait_for_tty_or_wake(
    tty_fd: &OwnedFd,
    wake_rx: &OwnedFd,
    timeout: Option<Duration>,
) -> io::Result<(bool, bool)> {
    // macOS XNU poll(2) returns POLLNVAL on /dev/tty; select(2) supports TTY devices cleanly.
    let tty_raw = tty_fd.as_raw_fd();
    let wake_raw = wake_rx.as_raw_fd();
    let fd_limit = libc::FD_SETSIZE as libc::c_int;
    if tty_raw < 0 || wake_raw < 0 || tty_raw >= fd_limit || wake_raw >= fd_limit {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }

    let mut readfds: libc::fd_set = unsafe { std::mem::zeroed() };
    let mut exceptfds: libc::fd_set = unsafe { std::mem::zeroed() };
    unsafe {
        libc::FD_ZERO(&mut readfds);
        libc::FD_ZERO(&mut exceptfds);
        libc::FD_SET(tty_raw, &mut readfds);
        libc::FD_SET(wake_raw, &mut readfds);
        libc::FD_SET(tty_raw, &mut exceptfds);
        libc::FD_SET(wake_raw, &mut exceptfds);
    }

    let mut tv = timeout.map(|dur| {
        let secs = dur.as_secs() as libc::time_t;
        let mut usecs = dur.subsec_micros() as libc::suseconds_t;
        if !dur.is_zero() && secs == 0 && usecs == 0 {
            usecs = 1;
        }
        libc::timeval {
            tv_sec: secs,
            tv_usec: usecs,
        }
    });
    let tv_ptr = tv
        .as_mut()
        .map_or(std::ptr::null_mut(), |v| v as *mut libc::timeval);
    let nfds = tty_raw.max(wake_raw) + 1;
    let rc = unsafe {
        libc::select(
            nfds,
            &mut readfds,
            std::ptr::null_mut(),
            &mut exceptfds,
            tv_ptr,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    let tty_ready =
        unsafe { libc::FD_ISSET(tty_raw, &readfds) || libc::FD_ISSET(tty_raw, &exceptfds) };
    let wake_ready =
        unsafe { libc::FD_ISSET(wake_raw, &readfds) || libc::FD_ISSET(wake_raw, &exceptfds) };
    Ok((tty_ready, wake_ready))
}

/// Level-triggered `/dev/tty` reader with wakeup pipe so shutdown is immediate and
/// completely avoids crossterm's edge-triggered epoll SIGWINCH/TTY race.
pub struct TtyEventReader {
    stop: Arc<AtomicBool>,
    wake_tx: Option<OwnedFd>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

impl TtyEventReader {
    pub fn spawn(tx: mpsc::UnboundedSender<io::Result<TtyInputItem>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let pipe_res = create_wakeup_pipe();

        let (wake_rx, wake_tx) = match pipe_res {
            Ok((rx, tx_fd)) => (Some(rx), Some(tx_fd)),
            Err(err) => {
                let _ = tx.send(Err(err));
                return Self {
                    stop,
                    wake_tx: None,
                    handle: None,
                };
            }
        };

        let handle = tokio::task::spawn_blocking(move || {
            let Some(wake_rx) = wake_rx else {
                return;
            };
            let tty_fd = match rustix_open(
                "/dev/tty",
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => fd,
                Err(err) => {
                    let _ = tx.send(Err(io::Error::from(err)));
                    return;
                }
            };

            let mut parser = TtyInputParser::default();
            let mut items = Vec::new();
            let mut buf = [0u8; 4096];

            while !stop_flag.load(Ordering::Acquire) {
                let now = Instant::now();
                parser.flush_expired(now, &mut items);
                for item in items.drain(..) {
                    if tx.send(Ok(item)).is_err() {
                        return;
                    }
                }

                let (tty_ready, wake_ready) = match wait_for_tty_or_wake(
                    &tty_fd,
                    &wake_rx,
                    parser.next_timeout(Instant::now()),
                ) {
                    Ok(res) => res,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                };

                if stop_flag.load(Ordering::Acquire) || wake_ready {
                    break;
                }

                if tty_ready {
                    loop {
                        if stop_flag.load(Ordering::Acquire) {
                            return;
                        }
                        match rustix_read(&tty_fd, &mut buf) {
                            Ok(0) => return,
                            Ok(n) => {
                                parser.feed(&buf[..n], Instant::now(), &mut items);
                                for item in items.drain(..) {
                                    if tx.send(Ok(item)).is_err() {
                                        return;
                                    }
                                }
                            }
                            Err(Errno::INTR) => continue,
                            Err(Errno::AGAIN) => break,
                            Err(err) => {
                                let _ = tx.send(Err(io::Error::from(err)));
                                return;
                            }
                        }
                    }
                }
            }
        });

        Self {
            stop,
            wake_tx,
            handle: Some(handle),
        }
    }

    pub async fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(fd) = self.wake_tx.take() {
            let _ = rustix_write(&fd, &[1u8]);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.await;
        }
    }
}

impl Drop for TtyEventReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(fd) = self.wake_tx.take() {
            let _ = rustix_write(&fd, &[1u8]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_session_keys_decode_csi_u() {
        let mut parser = TtyInputParser::default();
        let mut out = Vec::new();
        parser.feed(
            b"\x1b[9;5u\x1b[9;6u\x1b[49;5u\x1b[57;5u",
            Instant::now(),
            &mut out,
        );
        let ctrl = KeyModifiers::CONTROL;
        let expected = [
            (KeyCode::Tab, ctrl),
            (KeyCode::Tab, ctrl | KeyModifiers::SHIFT),
            (KeyCode::Char('1'), ctrl),
            (KeyCode::Char('9'), ctrl),
        ]
        .map(|(code, mods)| TtyInputItem::Event(Event::Key(KeyEvent::new(code, mods))));
        assert_eq!(out, expected);
    }

    #[test]
    fn parser_compacts_consumed_burst_and_preserves_partial_sequences() {
        let now = Instant::now();
        let mut parser = TtyInputParser::default();
        let mut out = Vec::new();

        parser.feed(b"x\x1b[", now, &mut out);
        assert_eq!(parser.head, 1);
        assert_eq!(parser.unread(), b"\x1b[");
        parser.feed(b"A", now, &mut out);
        assert!(matches!(&out[1], TtyInputItem::Event(Event::Key(key)) if key.code == KeyCode::Up));
        assert!(parser.buf.is_empty());
        out.clear();

        let mut burst = vec![b'x'; INPUT_COMPACT_THRESHOLD * 2];
        burst.extend_from_slice(b"\xe8\xaf");
        parser.feed(&burst, now, &mut out);
        assert_eq!(out.len(), INPUT_COMPACT_THRESHOLD * 2);
        assert_eq!(parser.head, 0);
        assert_eq!(parser.buf, b"\xe8\xaf");
        out.clear();

        parser.feed(b"\x8d\x1b[200~paste\x1b[20", now, &mut out);
        parser.feed(b"1~", now, &mut out);
        assert!(
            matches!(&out[0], TtyInputItem::Event(Event::Key(key)) if key.code == KeyCode::Char('词'))
        );
        assert_eq!(out[1], TtyInputItem::Event(Event::Paste("paste".into())));
        assert_eq!(parser.head, 0);
        assert!(parser.buf.is_empty());
    }

    #[test]
    fn parser_handles_esc_timeout_and_alt_and_ctrl_and_csi_u() {
        let t0 = Instant::now();
        let mut p = TtyInputParser::default();
        let mut out = Vec::new();

        // Lone ESC waits for disambiguation window, then flushes as KeyCode::Esc.
        p.feed(b"\x1b", t0, &mut out);
        assert!(out.is_empty());
        assert!(p.next_timeout(t0).is_some());
        p.flush_expired(t0 + Duration::from_millis(25), &mut out);
        assert_eq!(
            out,
            vec![TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Esc,
                KeyModifiers::NONE,
                KeyEventKind::Press
            )))]
        );
        out.clear();

        // Raw-mode \r is Enter, \n is Ctrl+j, Super+q preserves SUPER modifier,
        // Kitty CSI u associated text + Repeat & Release + text-only CSI 0;;...u work accurately.
        // Note: CSI 13;5u alone MUST NOT enable kitty_enhanced without a \x1b[?<flags>u reply!
        p.feed(
            b"\r\n\x1b[113;9u\x1b\r\x1b[13;5u\x1b[120;1:2;120u\x1b[106;1:3u\x1b[0;;113u\x1b[0;;20013:25991u\x16\x04",
            t0,
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('j'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('q'),
                    KeyModifiers::SUPER,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::ALT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('x'),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('j'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release
                ))),
                TtyInputItem::TextInput("q".into()),
                TtyInputItem::TextInput("中文".into()),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('v'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('d'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ))),
            ]
        );
        out.clear();

        // Without \x1b[?flags u reply, bare ESC still resolves via 20ms timeout!
        p.feed(b"\x1b", t0, &mut out);
        assert!(p.next_timeout(t0).is_some());
        p.flush_expired(t0 + Duration::from_millis(25), &mut out);
        assert_eq!(
            out,
            vec![TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Esc,
                KeyModifiers::NONE,
                KeyEventKind::Press
            )))]
        );
        out.clear();

        // Once \x1b[?27u reply confirms progressive enhancement, bare ESC never times out.
        p.feed(b"\x1b[?27u\x1b", t0, &mut out);
        assert_eq!(out, vec![TtyInputItem::KittyEnhanced(true)]);
        out.clear();
        assert!(p.next_timeout(t0).is_none());
        p.flush_expired(t0 + Duration::from_millis(30), &mut out);
        assert!(out.is_empty());
        p.feed(b"[200~q\x1b[201~", t0 + Duration::from_millis(35), &mut out);
        assert_eq!(out, vec![TtyInputItem::Event(Event::Paste("q".into()))]);
    }

    #[test]
    fn parser_drops_kitty_standalone_modifiers_and_pua_while_preserving_shift_chars_and_keypad() {
        let t0 = Instant::now();
        let mut p = TtyInputParser::default();
        let mut out = Vec::new();

        // Flag query 31 enables enhanced, flag query 0 disables it cleanly.
        p.feed(b"\x1b[?31u", t0, &mut out);
        assert_eq!(out, vec![TtyInputItem::KittyEnhanced(true)]);
        out.clear();
        p.feed(b"\x1b[?0u", t0, &mut out);
        assert_eq!(out, vec![TtyInputItem::KittyEnhanced(false)]);
        out.clear();
        p.feed(b"\x1b[?7u", t0, &mut out);
        assert_eq!(out, vec![TtyInputItem::KittyEnhanced(true)]);
        out.clear();

        // Standalone modifiers & lock keys (Left/Right Shift 57441/57447, Ctrl 57442, Alt 57443,
        // Super 57444, CapsLock 57358, KP_BEGIN 57427) adjacent to Shift+a -> 'A',
        // shifted '?' and ':', keypad '5', locale ',' keypad, KP_ENTER, KP_LEFT, F1, Shift+Enter, Alt+Enter, Ctrl+J.
        let seq = concat!(
            "\x1b[57441;2u",     // Left Shift press
            "\x1b[97:65;2;65u",  // Shift+a with shifted & associated text 'A'
            "\x1b[57441;1:3u",   // Left Shift release
            "\x1b[57447;2u",     // Right Shift press
            "\x1b[47:63;2u",     // Shift+/ -> '?' via shifted fallback
            "\x1b[59:58;2u",     // Shift+; -> ':' via shifted fallback
            "\x1b[57442;5u",     // Left Ctrl
            "\x1b[57443;3u",     // Left Alt
            "\x1b[57444;9u",     // Left Super
            "\x1b[57358;1u",     // CapsLock
            "\x1b[57427;1u",     // KP_BEGIN -> dropped
            "\x1b[57404;1u",     // KP_5 -> '5'
            "\x1b[57409;1;44u",  // KP_DECIMAL with locale ',' text
            "\x1b[57416;1;44u",  // KP_SEPARATOR with locale ',' text
            "\x1b[1084::113;5u", // Cyrillic Ctrl+Q via base_layout fallback
            "\x1b[97::113;5u",   // Dvorak ASCII Ctrl+A -> base_layout Ctrl+Q fallback
            "\x1b[57414;2u",     // Shift+KP_ENTER
            "\x1b[57417;1u",     // KP_LEFT -> Left
            "\x1bOP",            // SS3 F1
            "\x1b[13;2u",        // Shift+Enter
            "\x1b[27;2;13~",     // modifyOtherKeys Shift+Enter
            "\x1b[13;3u",        // Alt+Enter
            "\x1b[106;5u",       // Ctrl+J
        );
        p.feed(seq.as_bytes(), t0, &mut out);

        assert_eq!(
            out,
            vec![
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('A'),
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('?'),
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(':'),
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('5'),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(','),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char(','),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::KeyWithFallback {
                    primary: KeyEvent::new_with_kind(
                        KeyCode::Char('\u{043c}'),
                        KeyModifiers::CONTROL,
                        KeyEventKind::Press,
                    ),
                    fallback: KeyEvent::new_with_kind(
                        KeyCode::Char('q'),
                        KeyModifiers::CONTROL,
                        KeyEventKind::Press,
                    ),
                },
                TtyInputItem::KeyWithFallback {
                    primary: KeyEvent::new_with_kind(
                        KeyCode::Char('a'),
                        KeyModifiers::CONTROL,
                        KeyEventKind::Press,
                    ),
                    fallback: KeyEvent::new_with_kind(
                        KeyCode::Char('q'),
                        KeyModifiers::CONTROL,
                        KeyEventKind::Press,
                    ),
                },
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Left,
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(1),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::ALT,
                    KeyEventKind::Press
                ))),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('j'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ))),
            ]
        );
    }

    #[test]
    fn parser_quarantines_legacy_split_paste_across_esc_timeout_and_crlf_and_overflow() {
        let t0 = Instant::now();
        let mut p = TtyInputParser::default();
        let mut out = Vec::new();

        // Three-chunk legacy split paste: ESC -> >20ms -> "[200" -> >250ms -> "~q\r\nline2\rline3\x1b[201~"
        p.feed(b"\x1b", t0, &mut out);
        p.flush_expired(t0 + Duration::from_millis(25), &mut out);
        assert_eq!(out.len(), 1); // Only Esc; no shortcut execution later!
        out.clear();

        p.feed(b"[200", t0 + Duration::from_millis(40), &mut out);
        assert!(out.is_empty());
        assert!(p.next_timeout(t0 + Duration::from_millis(40)).is_none());
        p.flush_expired(t0 + Duration::from_millis(400), &mut out);
        assert!(out.is_empty());

        p.feed(
            b"~q\r\nline2\rline3\x1b[201~",
            t0 + Duration::from_millis(420),
            &mut out,
        );
        assert_eq!(
            out,
            vec![TtyInputItem::Event(Event::Paste("q\nline2\nline3".into()))]
        );
        out.clear();

        // Oversized (>4 MiB) paste discards safely and emits a visible warning, never truncated UTF-8!
        p.feed(b"\x1b[200~", t0, &mut out);
        let big = vec![b'a'; MAX_PASTE_BYTES + 128];
        p.feed(&big, t0, &mut out);
        assert!(out.is_empty());
        p.feed(b"\x1b[201~x", t0, &mut out);
        assert_eq!(
            out,
            vec![
                TtyInputItem::Warning(
                    "Bracketed paste exceeded 4 MiB limit and was discarded".into()
                ),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('x'),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
            ]
        );
    }

    #[test]
    fn parser_handles_arrows_split_utf8_and_split_bracketed_paste() {
        let t0 = Instant::now();
        let mut p = TtyInputParser::default();
        let mut out = Vec::new();

        // Split arrow sequence + split multi-byte UTF-8 Chinese char "词" (E8 AF 8D)
        p.feed(b"\x1b[", t0, &mut out);
        assert!(out.is_empty());
        p.feed(b"A\xe8\xaf", t0, &mut out);
        assert_eq!(
            out,
            vec![TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Up,
                KeyModifiers::NONE,
                KeyEventKind::Press
            )))]
        );
        out.clear();

        p.feed(b"\x8d\x1b[20", t0, &mut out);
        assert_eq!(
            out,
            vec![TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('词'),
                KeyModifiers::NONE,
                KeyEventKind::Press
            )))]
        );
        out.clear();

        // Split bracketed paste containing \n + trailing normal key 'q'
        p.feed(b"0~hello\nworld\x1b[20", t0, &mut out);
        assert!(out.is_empty());
        p.feed(b"1~q", t0, &mut out);
        assert_eq!(
            out,
            vec![
                TtyInputItem::Event(Event::Paste("hello\nworld".to_string())),
                TtyInputItem::Event(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('q'),
                    KeyModifiers::NONE,
                    KeyEventKind::Press
                ))),
            ]
        );
    }

    #[test]
    fn split_after_space_gaps_splits_only_multi_space_runs_per_row() {
        let mut cell_icon = Cell::default();
        cell_icon.set_symbol("󰗊");
        let mut cell_sp = Cell::default();
        cell_sp.set_symbol(" ");
        let mut cell_t = Cell::default();
        cell_t.set_symbol("T");
        let mut cell_l = Cell::default();
        cell_l.set_symbol("l");
        let mut cell_r = Cell::default();
        cell_r.set_symbol("r");

        // Row 0: "󰗊 T  l    r"; Row 1: "  r"
        let items: Vec<(u16, u16, &Cell)> = vec![
            (0, 0, &cell_icon),
            (1, 0, &cell_sp),
            (2, 0, &cell_t),
            (3, 0, &cell_l),
            (4, 0, &cell_sp),
            (5, 0, &cell_sp),
            (6, 0, &cell_sp),
            (7, 0, &cell_sp),
            (8, 0, &cell_r),
            (0, 1, &cell_sp),
            (1, 1, &cell_sp),
            (2, 1, &cell_r),
        ];
        let chunks = split_after_space_gaps(&items);
        assert_eq!(chunks.len(), 3);
        // Single space after Nerd glyph stays intact in chunk 0, which ends right after the 4 spaces.
        assert_eq!(chunks[0].len(), 8);
        assert_eq!(chunks[0][2].2.symbol(), "T");
        // Chunk 1 starts at 'r' on row 0, and includes leading spaces on row 1.
        assert_eq!(chunks[1][0].0, 8);
        assert_eq!(chunks[1][0].2.symbol(), "r");
        // Chunk 2 starts at 'r' on row 1 after row 1's 2 spaces.
        assert_eq!(chunks[2].len(), 1);
        assert_eq!(chunks[2][0].0, 2);
        assert_eq!(chunks[2][0].1, 1);
        assert_eq!(chunks[2][0].2.symbol(), "r");
    }

    #[test]
    fn decodes_sgr_mouse_events() {
        let mut p = TtyInputParser::default();
        let mut out = Vec::new();
        // Left click at 1-based (12, 4), Left release, Ctrl+ScrollDown, ScrollUp, malformed SGR (4 fields)
        let seq = b"\x1b[<0;12;4M\x1b[<0;12;4m\x1b[<81;5;9M\x1b[<64;5;9M\x1b[<0;1;2;3M";
        p.feed(seq, Instant::now(), &mut out);
        assert_eq!(
            out,
            vec![
                TtyInputItem::Event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 11,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                })),
                TtyInputItem::Event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 11,
                    row: 3,
                    modifiers: KeyModifiers::NONE,
                })),
                TtyInputItem::Event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 4,
                    row: 8,
                    modifiers: KeyModifiers::CONTROL,
                })),
                TtyInputItem::Event(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 4,
                    row: 8,
                    modifiers: KeyModifiers::NONE,
                })),
            ]
        );
    }
}
