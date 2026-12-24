pub use crate::app::EditorLayoutCache;
use crate::config::IconMode;
use crate::markdown::IncrementalMarkdownCache;
use crate::ui::theme::ThemeKey;
use ratatui::layout::Rect;
use ratatui::text::{Line, Text};

#[derive(Debug, Clone)]
pub struct DetailRenderCache {
    pub key: String,
    pub rev: u64,
    pub width: u16,
    pub theme: ThemeKey,
    pub icon_mode: IconMode,
    pub rendered: Text<'static>,
}

/// Ready preview content is immutable for the lifetime of its allocated ID.
#[derive(Debug)]
pub struct PreviewBodyCache {
    pub heading: Vec<Line<'static>>,
    pub preview_id: u64,
    pub rev: u64,
    pub width: u16,
    pub theme: ThemeKey,
    pub icon_mode: IconMode,
    pub rendered: Text<'static>,
}

#[derive(Debug, Default)]
pub struct EntryListView {
    pub first: usize,
    pub cache: Option<EntryListCache>,
}

#[derive(Debug)]
pub struct EntryListCache {
    pub key: (u64, usize, usize, u16, IconMode, ThemeKey),
    pub rows: Vec<Line<'static>>,
}

#[derive(Debug)]
pub struct DetailCache {
    pub width: u16,
    pub theme: ThemeKey,
    pub icon_mode: IconMode,
    pub tip: Option<usize>,
    pub detail_gen: u64,
    pub lines: Vec<Line<'static>>,
}

#[derive(Debug, Default)]
pub struct FollowupTurnCache {
    pub rev: u64,
    pub text: Text<'static>,
}

#[derive(Debug, Default)]
pub struct FollowupRenderCache {
    pub key: Option<(bool, u16, ThemeKey)>,
    pub turns: Vec<FollowupTurnCache>,
    pub turn_ranges: Vec<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct LayoutMetrics {
    pub input_inner_width: u16,
    pub source_max_scroll: u16,
    pub output_max_scroll: u16,
    pub output_viewport_height: u16,
    pub help_max_scroll: u16,
    pub help_viewport_height: u16,
    pub card_preview_viewport_height: u16,
    pub tip_preview_viewport_height: u16,
    pub tip_edit_content_width: u16,
    pub workbench_detail_viewport_height: u16,
    pub workbench_detail_max_scroll: u16,
    pub workbench_list_scroll: u16,
    pub workbench_wide: bool,
    pub history_wide: bool,
    pub history_preview_viewport_height: u16,
    pub history_preview_max_scroll: u16,
    pub history_list_scroll: u16,
    pub vocab_detail_max_scroll: u16,
    pub vocab_detail_height: u16,
    pub vocab_review_max_scroll: u16,
    pub vocab_review_height: u16,
    pub followup_max_scroll: u16,
    pub followup_viewport_height: u16,
    pub followup_turn_ranges: Vec<(usize, usize)>,
    pub followup_for_word: bool,
}

impl Default for LayoutMetrics {
    fn default() -> Self {
        Self {
            input_inner_width: 80,
            source_max_scroll: 0,
            output_max_scroll: 0,
            output_viewport_height: 16,
            help_max_scroll: 0,
            help_viewport_height: 16,
            card_preview_viewport_height: 16,
            tip_preview_viewport_height: 16,
            tip_edit_content_width: 60,
            workbench_detail_viewport_height: 16,
            workbench_detail_max_scroll: 0,
            workbench_list_scroll: 0,
            workbench_wide: false,
            history_wide: false,
            history_preview_viewport_height: 16,
            history_preview_max_scroll: 0,
            history_list_scroll: 0,
            vocab_detail_max_scroll: 0,
            vocab_detail_height: 16,
            vocab_review_max_scroll: 0,
            vocab_review_height: 16,
            followup_max_scroll: 0,
            followup_viewport_height: 16,
            followup_turn_ranges: Vec::new(),
            followup_for_word: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListHitArea {
    pub rect: Rect,
    pub first_row: usize,
    pub row_count: usize,
}

impl ListHitArea {
    pub fn hit_row(self, col: u16, row: u16) -> Option<usize> {
        if !contains(self.rect, col, row) {
            return None;
        }
        let dy = usize::from(row.saturating_sub(self.rect.y));
        if dy < self.row_count {
            Some(self.first_row + dy)
        } else {
            None
        }
    }
}

pub fn contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewClickAction {
    Reveal,
    Master,
    Suspend,
    Retry,
}

#[derive(Debug, Clone, Default)]
pub struct HitMap {
    pub session_tabs: Vec<(Rect, usize)>,
    pub tabs: Vec<(Rect, crate::app::View)>,
    pub followup_back: Option<Rect>,
    pub translate_source: Option<Rect>,
    pub translate_output: Option<Rect>,
    pub translate_workbench_strip: Option<Rect>,
    pub followup_turns: Option<Rect>,
    pub followup_turns_body: Option<Rect>,
    pub followup_scroll: u16,
    pub followup_input: Option<Rect>,
    pub wordbook_search: Option<Rect>,
    pub wordbook_list: Option<ListHitArea>,
    pub wordbook_detail: Option<Rect>,
    pub review_card: Option<Rect>,
    pub review_ratings: Vec<(Rect, u8)>,
    pub review_actions: Vec<(Rect, ReviewClickAction)>,
    pub overlay_rect: Option<Rect>,
    pub overlay_input: Option<Rect>,
    pub overlay_list: Option<ListHitArea>,
    pub overlay_scroll: Option<Rect>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.session_tabs.clear();
        self.tabs.clear();
        self.followup_back = None;
        self.translate_source = None;
        self.translate_output = None;
        self.translate_workbench_strip = None;
        self.followup_turns = None;
        self.followup_turns_body = None;
        self.followup_scroll = 0;
        self.followup_input = None;
        self.wordbook_search = None;
        self.wordbook_list = None;
        self.wordbook_detail = None;
        self.review_card = None;
        self.review_ratings.clear();
        self.review_actions.clear();
        self.overlay_rect = None;
        self.overlay_input = None;
        self.overlay_list = None;
        self.overlay_scroll = None;
    }
}

#[derive(Debug, Default)]
pub struct UiState {
    pub session_tabs: Vec<super::widgets::session_tabs::SessionTab>,
    pub translation_md_cache: IncrementalMarkdownCache,
    pub translation_md_key: Option<(u64, ThemeKey)>,
    pub source_editor_cache: Option<EditorLayoutCache>,
    pub followup_editor_cache: Option<EditorLayoutCache>,
    pub followup_render_cache: FollowupRenderCache,
    pub workbench_detail_cache: Option<DetailRenderCache>,
    pub history_preview_cache: Option<DetailRenderCache>,
    pub preview_body_cache: Option<PreviewBodyCache>,
    pub wordbook_list_view: EntryListView,
    pub wordbook_detail_cache: Option<DetailCache>,
    pub review_detail_cache: Option<DetailCache>,
    pub metrics: LayoutMetrics,
    pub hit_map: HitMap,
}
