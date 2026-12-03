use crate::config::{AccentColor, ThemeMode};
use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemeKey {
    pub mode: ThemeMode,
    pub accent: AccentColor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub key: ThemeKey,
    pub accent: Color,
    // Surfaces
    pub topbar_bg: Color,
    pub capsule_bg: Color,
    pub capsule_active_bg: Color,
    pub selection_bg: Color,
    pub pill_fg: Color,
    pub insert_bg: Color,
    // Text
    pub text: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub topbar_muted: Color,
    pub text_dim: Color,
    // Chrome / Borders
    pub border_focused: Color,
    pub border_unfocused: Color,
    pub divider: Color,
    pub capsule_sep: Color,
    pub capsule_ascii_edge: Color,
    // Semantic status & card accents
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    pub spinner: Color,
    pub tag_pos: Color,
    pub tag_kind: Color,
    pub tip_badge: Color,
}

impl Theme {
    pub fn resolve(mode: ThemeMode, accent_color: AccentColor) -> Self {
        let key = ThemeKey {
            mode,
            accent: accent_color,
        };
        let accent = match (mode, accent_color) {
            (ThemeMode::Light, AccentColor::White) => Color::Black,
            (ThemeMode::Light, AccentColor::Yellow) => Color::Indexed(136),
            (ThemeMode::Light, AccentColor::Cyan) => Color::Indexed(30),
            (ThemeMode::Light, other) => other.to_ratatui(),
            (_, other) => other.to_ratatui(),
        };

        match mode {
            ThemeMode::Dark => Self {
                key,
                accent,
                topbar_bg: Color::Indexed(236),
                capsule_bg: Color::Indexed(234),
                capsule_active_bg: Color::Indexed(239),
                selection_bg: Color::Indexed(237),
                pill_fg: Color::Black,
                insert_bg: Color::Green,
                text: Color::White,
                text_secondary: Color::Gray,
                text_muted: Color::DarkGray,
                topbar_muted: Color::Indexed(250),
                text_dim: Color::Indexed(245),
                border_focused: accent,
                border_unfocused: Color::DarkGray,
                divider: Color::DarkGray,
                capsule_sep: Color::Indexed(244),
                capsule_ascii_edge: Color::Indexed(245),
                success: Color::LightGreen,
                warning: Color::LightYellow,
                error: Color::LightRed,
                info: Color::Cyan,
                spinner: Color::LightYellow,
                tag_pos: Color::Magenta,
                tag_kind: Color::Cyan,
                tip_badge: Color::Yellow,
            },
            ThemeMode::Light => Self {
                key,
                accent,
                topbar_bg: Color::Indexed(254),
                capsule_bg: Color::Indexed(252),
                capsule_active_bg: Color::Indexed(255),
                selection_bg: Color::Indexed(253),
                pill_fg: Color::White,
                insert_bg: Color::Green,
                text: Color::Black,
                text_secondary: Color::Indexed(238),
                text_muted: Color::Indexed(243),
                topbar_muted: Color::Indexed(240),
                text_dim: Color::Indexed(244),
                border_focused: accent,
                border_unfocused: Color::Indexed(247),
                divider: Color::Indexed(249),
                capsule_sep: Color::Indexed(246),
                capsule_ascii_edge: Color::Indexed(244),
                success: Color::Green,
                warning: Color::Indexed(136),
                error: Color::Red,
                info: Color::Blue,
                spinner: Color::Indexed(136),
                tag_pos: Color::Magenta,
                tag_kind: Color::Blue,
                tip_badge: Color::Indexed(136),
            },
            ThemeMode::Ansi => Self {
                key,
                accent,
                topbar_bg: Color::Reset,
                capsule_bg: Color::Reset,
                capsule_active_bg: Color::DarkGray,
                selection_bg: Color::DarkGray,
                pill_fg: Color::Black,
                insert_bg: Color::Green,
                text: Color::Reset,
                text_secondary: Color::Gray,
                text_muted: Color::DarkGray,
                topbar_muted: Color::Gray,
                text_dim: Color::DarkGray,
                border_focused: accent,
                border_unfocused: Color::DarkGray,
                divider: Color::DarkGray,
                capsule_sep: Color::DarkGray,
                capsule_ascii_edge: Color::Gray,
                success: Color::Green,
                warning: Color::Yellow,
                error: Color::Red,
                info: Color::Cyan,
                spinner: Color::Yellow,
                tag_pos: Color::Magenta,
                tag_kind: Color::Cyan,
                tip_badge: Color::Yellow,
            },
        }
    }

    pub fn border_style(&self, focused: bool) -> Style {
        Style::default().fg(if focused {
            self.border_focused
        } else {
            self.border_unfocused
        })
    }

    pub fn title_style(&self, focused: bool) -> Style {
        let fg = if focused {
            self.accent
        } else {
            self.text_secondary
        };
        Style::default().fg(fg).add_modifier(Modifier::BOLD)
    }

    pub fn selection_style(&self) -> Style {
        Style::default()
            .fg(self.accent)
            .bg(self.selection_bg)
            .add_modifier(Modifier::BOLD)
    }

    pub fn keycap_style(&self, dimmed: bool) -> Style {
        if dimmed {
            Style::default().fg(self.text_muted)
        } else {
            Style::default()
                .fg(self.accent)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn keycap_label_style(&self, dimmed: bool) -> Style {
        if dimmed {
            Style::default().fg(self.text_muted)
        } else {
            Style::default().fg(self.text_secondary)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_distinct_dark_light_and_ansi_palettes() {
        let dark = Theme::resolve(ThemeMode::Dark, AccentColor::Cyan);
        let light = Theme::resolve(ThemeMode::Light, AccentColor::Cyan);
        let ansi = Theme::resolve(ThemeMode::Ansi, AccentColor::Cyan);

        assert_eq!(dark.topbar_bg, Color::Indexed(236));
        assert_eq!(dark.text, Color::White);
        assert_eq!(light.topbar_bg, Color::Indexed(254));
        assert_eq!(light.text, Color::Black);
        assert_eq!(ansi.topbar_bg, Color::Reset);
        assert_eq!(ansi.text, Color::Reset);

        assert_ne!(dark.capsule_bg, light.capsule_bg);
        assert_ne!(dark.capsule_bg, ansi.capsule_bg);
        assert_ne!(light.selection_bg, dark.selection_bg);

        let light_white = Theme::resolve(ThemeMode::Light, AccentColor::White);
        assert_eq!(light_white.accent, Color::Black);
    }
}
