use crate::client::konyac::ThinkingLevel;
use crate::keymap::KeybindingsConfig;
use ratatui::style::Color;
use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde::Deserialize;
use std::fmt;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const DEFAULT_PORT: u16 = 16742;
const MAX_CONFIG_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum CefrLevel {
    A1,
    A2,
    B1,
    #[default]
    B2,
    C1,
    C2,
}

impl CefrLevel {
    pub const ALL: [Self; 6] = [Self::A1, Self::A2, Self::B1, Self::B2, Self::C1, Self::C2];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::A1 => "A1",
            Self::A2 => "A2",
            Self::B1 => "B1",
            Self::B2 => "B2",
            Self::C1 => "C1",
            Self::C2 => "C2",
        }
    }
}

impl fmt::Display for CefrLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccentColor {
    #[default]
    Cyan,
    Blue,
    Green,
    Yellow,
    Magenta,
    Red,
    White,
}

impl AccentColor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cyan => "cyan",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Magenta => "magenta",
            Self::Red => "red",
            Self::White => "white",
        }
    }

    pub fn to_ratatui(self) -> Color {
        match self {
            Self::Cyan => Color::Cyan,
            Self::Blue => Color::Blue,
            Self::Green => Color::Green,
            Self::Yellow => Color::Yellow,
            Self::Magenta => Color::Magenta,
            Self::Red => Color::Red,
            Self::White => Color::White,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IconMode {
    #[default]
    Nerd,
    Unicode,
    Ascii,
}

impl IconMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nerd => "nerd",
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    Ansi,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Ansi => "ansi",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StructuredThinking {
    #[default]
    Minimal,
    Low,
    Medium,
    High,
    Inherit,
}

impl StructuredThinking {
    pub fn resolve(self, explicit: Option<ThinkingLevel>) -> Option<ThinkingLevel> {
        match self {
            Self::Minimal => Some(ThinkingLevel::Minimal),
            Self::Low => Some(ThinkingLevel::Low),
            Self::Medium => Some(ThinkingLevel::Medium),
            Self::High => Some(ThinkingLevel::High),
            Self::Inherit => explicit,
        }
    }
}

fn default_history_max_entries() -> usize {
    200
}

fn default_mouse() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    pub secondary_lang: String,
    pub cefr_level: CefrLevel,
    pub default_extra: Option<String>,
    pub accent_color: AccentColor,
    pub theme: ThemeMode,
    pub icons: IconMode,
    #[serde(default = "default_mouse")]
    pub mouse: bool,
    pub auto_extract: bool,
    pub vocab_card_concurrency: usize,
    pub structured_thinking: StructuredThinking,
    pub history_max_entries: usize,
    /// Deprecated compatibility field for existing configuration files.
    #[serde(default)]
    pub vocab_bin: String,
    pub vocabd_socket: Option<PathBuf>,
    pub copy_cmd: Option<Vec<String>>,
    pub keybindings: KeybindingsConfig,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            secondary_lang: "en".into(),
            cefr_level: CefrLevel::B2,
            default_extra: None,
            accent_color: AccentColor::Cyan,
            theme: ThemeMode::Dark,
            icons: IconMode::Nerd,
            mouse: default_mouse(),
            auto_extract: false,
            vocab_card_concurrency: 4,
            structured_thinking: StructuredThinking::default(),
            history_max_entries: default_history_max_entries(),
            vocab_bin: "konyac-vocab".into(),
            vocabd_socket: None,
            copy_cmd: None,
            keybindings: KeybindingsConfig::default(),
        }
    }
}

impl TuiConfig {
    pub fn load(path: Option<&Path>) -> Result<Self, String> {
        let env_path = std::env::var_os("KONYAC_TUI_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let explicit = path.map(Path::to_path_buf).or(env_path);
        let config_path = match &explicit {
            Some(p) => p.clone(),
            None => default_tui_config_path()?,
        };
        let contents = match read_config_file(&config_path) {
            Ok(c) => c,
            Err(e) if explicit.is_none() && e.kind() == ErrorKind::NotFound => {
                let cfg = Self::default();
                cfg.validate()?;
                return Ok(cfg);
            }
            Err(e) => {
                return Err(format!(
                    "Failed to read TUI config from '{}': {e}",
                    config_path.display()
                ));
            }
        };
        let cfg: Self = toml::from_str(&contents)
            .map_err(|e| format_toml_error(&config_path, &contents, &e))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), String> {
        crate::schemas::validate_bcp47_lang(&self.secondary_lang)
            .map_err(|e| format!("Invalid TUI config 'secondary_lang': {e}"))?;
        if let Some(ref sock) = self.vocabd_socket
            && sock.as_os_str().is_empty()
        {
            return Err("TUI config 'vocabd_socket' cannot be empty".into());
        }
        if !(1..=8).contains(&self.vocab_card_concurrency) {
            return Err("TUI config 'vocab_card_concurrency' must be in 1..=8".into());
        }
        if let Some(ref cmd) = self.copy_cmd
            && (cmd.is_empty() || cmd[0].trim().is_empty())
        {
            return Err("TUI config 'copy_cmd' cannot have an empty command".into());
        }
        self.keybindings.validate()?;
        Ok(())
    }

    pub fn effective_vocabd_socket(&self) -> PathBuf {
        if let Some(ref p) = self.vocabd_socket {
            return p.clone();
        }
        if let Some(env) = std::env::var_os("KONYAC_VOCABD_SOCKET")
            && !env.is_empty()
        {
            return PathBuf::from(env);
        }
        default_vocabd_socket_path()
    }
}

/// Server listener configuration from `konyac/config.toml` `[server]`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub tcp: Option<String>,
    pub unix: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            tcp: Some(format!("127.0.0.1:{DEFAULT_PORT}")),
            unix: Some(default_konyac_socket_path()),
        }
    }
}

impl ServerConfig {
    pub fn load_for_client(path: Option<&Path>) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct ClientConfig {
            #[serde(default)]
            server: ServerConfig,
        }

        let env_path = std::env::var_os("KONYAC_CONFIG")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let explicit = path.map(Path::to_path_buf).or(env_path);
        let config_path = match &explicit {
            Some(p) => p.clone(),
            None => default_konyac_config_path()?,
        };
        let contents = match read_config_file(&config_path) {
            Ok(contents) => contents,
            Err(e) if explicit.is_none() && e.kind() == ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(e) => {
                return Err(format!(
                    "Failed to read konyac config from '{}': {e}",
                    config_path.display()
                ));
            }
        };
        let config: ClientConfig = toml::from_str(&contents)
            .map_err(|e| format_toml_error(&config_path, &contents, &e))?;
        config.server.validate().map_err(|e| {
            format!(
                "Invalid [server] config in '{}': {e}",
                config_path.display()
            )
        })?;
        Ok(config.server)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.tcp.is_none() && self.unix.is_none() {
            return Err("At least one server endpoint (tcp or unix) must be enabled".into());
        }
        if let Some(ref tcp) = self.tcp {
            parse_tcp_addr(tcp)?;
        }
        if let Some(ref unix) = self.unix
            && unix.as_os_str().is_empty()
        {
            return Err("Unix socket path cannot be empty".into());
        }
        Ok(())
    }
}

pub fn bearer_authorization(token: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let mut header = HeaderValue::try_from(format!("Bearer {token}"))?;
    header.set_sensitive(true);
    Ok(header)
}

pub fn tcp_authorization() -> Result<Option<HeaderValue>, String> {
    let token = match std::env::var("KONYAC_TCP_TOKEN") {
        Ok(token) => token,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(_) => return Err("KONYAC_TCP_TOKEN must be valid UTF-8".into()),
    };
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("KONYAC_TCP_TOKEN must be a non-empty ASCII token without whitespace".into());
    }
    bearer_authorization(&token)
        .map(Some)
        .map_err(|e| format!("Invalid KONYAC_TCP_TOKEN: {e}"))
}

pub fn split_tcp_addr(addr: &str) -> Result<(&str, u16), String> {
    let addr = addr.trim();
    if let Some(rest) = addr.strip_prefix('[') {
        let (host, port_part) = rest
            .split_once("]:")
            .ok_or_else(|| format!("Invalid TCP address '{addr}': expected [ipv6]:port"))?;
        if host.is_empty() {
            return Err(format!("Invalid TCP address '{addr}': empty host"));
        }
        let port = port_part
            .parse::<u16>()
            .map_err(|_| format!("Invalid TCP port in '{addr}'"))?;
        return Ok((host, port));
    }

    let (host, port_part) = addr
        .rsplit_once(':')
        .ok_or_else(|| format!("Invalid TCP address '{addr}': expected host:port"))?;
    if host.is_empty() || host.contains(':') {
        return Err(format!(
            "Invalid TCP address '{addr}': use [ipv6]:port for IPv6 addresses"
        ));
    }
    let port = port_part
        .parse::<u16>()
        .map_err(|_| format!("Invalid TCP port in '{addr}'"))?;
    Ok((host, port))
}

pub fn parse_tcp_addr(addr: &str) -> Result<(&str, u16), String> {
    let (host, port) = split_tcp_addr(addr)?;
    if port == 0 {
        return Err("Server TCP port cannot be 0".into());
    }
    Ok((host, port))
}

fn xdg_config_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("konyac"));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            "Failed to determine config directory ($XDG_CONFIG_HOME or $HOME not set)".to_string()
        })?;
    Ok(PathBuf::from(home).join(".config/konyac"))
}

pub fn default_konyac_config_path() -> Result<PathBuf, String> {
    Ok(xdg_config_dir()?.join("config.toml"))
}

pub fn default_tui_config_path() -> Result<PathBuf, String> {
    Ok(xdg_config_dir()?.join("tui.toml"))
}

pub fn default_history_path() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("KONYAC_HISTORY_PATH").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("konyac/history.jsonl"));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            "Failed to determine state directory ($XDG_STATE_HOME or $HOME not set)".to_string()
        })?;
    Ok(PathBuf::from(home).join(".local/state/konyac/history.jsonl"))
}

pub fn default_konyac_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("konyac.sock");
    }
    std::env::temp_dir()
        .join(format!("konyac-{}", rustix::process::geteuid().as_raw()))
        .join("konyac.sock")
}

pub fn default_vocabd_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("konyac-vocabd").join("vocabd.sock");
    }
    PathBuf::from("/tmp")
        .join(format!(
            "konyac-vocabd-{}",
            rustix::process::geteuid().as_raw()
        ))
        .join("vocabd.sock")
}

fn read_config_file(path: &Path) -> Result<String, std::io::Error> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "Config path is not a regular file",
        ));
    }
    let mut buf = Vec::new();
    file.take((MAX_CONFIG_BYTES as u64) + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_CONFIG_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "Config file exceeds 1 MiB limit",
        ));
    }
    String::from_utf8(buf).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
}

fn format_toml_error(path: &Path, contents: &str, err: &toml::de::Error) -> String {
    if let Some(span) = err.span() {
        let offset = span.start.min(contents.len());
        let prefix = contents.get(..offset).unwrap_or("");
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = prefix
            .rsplit_once('\n')
            .map_or(prefix.chars().count(), |(_, tail)| tail.chars().count())
            + 1;
        format!(
            "Failed to parse TOML in '{}' (line {line}, col {col}): {}",
            path.display(),
            err.message()
        )
    } else {
        format!(
            "Failed to parse TOML in '{}': {}",
            path.display(),
            err.message()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn structured_vocab_config_defaults_and_validates() {
        let defaults: TuiConfig = toml::from_str("").unwrap();
        assert!(!defaults.auto_extract);
        assert_eq!(defaults.vocab_card_concurrency, 4);
        assert_eq!(
            defaults
                .structured_thinking
                .resolve(Some(ThinkingLevel::High)),
            Some(ThinkingLevel::Minimal)
        );
        for (label, level) in [
            ("minimal", ThinkingLevel::Minimal),
            ("low", ThinkingLevel::Low),
            ("medium", ThinkingLevel::Medium),
            ("high", ThinkingLevel::High),
        ] {
            let config: TuiConfig =
                toml::from_str(&format!("structured_thinking = '{label}'")).unwrap();
            assert_eq!(config.structured_thinking.resolve(None), Some(level));
        }
        let inherit: TuiConfig = toml::from_str("structured_thinking = 'inherit'").unwrap();
        assert_eq!(inherit.structured_thinking.resolve(None), None);
        assert_eq!(
            inherit
                .structured_thinking
                .resolve(Some(ThinkingLevel::High)),
            Some(ThinkingLevel::High)
        );
        for (count, valid) in [(0, false), (1, true), (8, true), (9, false)] {
            let config: TuiConfig =
                toml::from_str(&format!("vocab_card_concurrency = {count}")).unwrap();
            assert_eq!(config.validate().is_ok(), valid);
        }
        assert!(toml::from_str::<TuiConfig>("structured_thinking = 'auto'").is_err());
        assert!(toml::from_str::<TuiConfig>("unknown = true").is_err());
    }

    #[test]
    fn default_tui_config_validates() {
        let cfg = TuiConfig::default();
        assert_eq!(cfg.secondary_lang, "en");
        assert_eq!(cfg.cefr_level, CefrLevel::B2);
        assert_eq!(cfg.vocab_bin, "konyac-vocab");
        cfg.keybindings.validate().unwrap();
    }

    #[test]
    fn explicit_missing_tui_config_errors() {
        let err = TuiConfig::load(Some(Path::new("/nonexistent/tui.toml"))).unwrap_err();
        assert!(err.contains("Failed to read TUI config"));
    }

    #[test]
    fn parses_custom_tui_config_and_rejects_unknown_fields() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            r#"
secondary_lang = "ja"
cefr_level = "C1"
accent_color = "magenta"
vocab_bin = "/usr/local/bin/konyac-vocab"

[keybindings.insert]
submit = "Ctrl+Enter"
"#
        )
        .unwrap();
        let cfg = TuiConfig::load(Some(f.path())).unwrap();
        assert_eq!(cfg.secondary_lang, "ja");
        assert_eq!(cfg.cefr_level, CefrLevel::C1);
        assert_eq!(cfg.accent_color, AccentColor::Magenta);
        assert_eq!(cfg.keybindings.insert.submit.to_string(), "Ctrl+Enter");
        cfg.keybindings.validate().unwrap();

        let mut bad = NamedTempFile::new().unwrap();
        writeln!(bad, "unknown_key = true").unwrap();
        assert!(TuiConfig::load(Some(bad.path())).is_err());

        let valid_copy_cmd: TuiConfig = toml::from_str("copy_cmd = [\"pbcopy\"]").unwrap();
        assert_eq!(valid_copy_cmd.copy_cmd, Some(vec!["pbcopy".into()]));
        valid_copy_cmd.validate().unwrap();

        let empty_copy_cmd: TuiConfig = toml::from_str("copy_cmd = []").unwrap();
        assert!(empty_copy_cmd.validate().unwrap_err().contains("copy_cmd"));

        let blank_copy_cmd: TuiConfig = toml::from_str("copy_cmd = [\"  \"]").unwrap();
        assert!(blank_copy_cmd.validate().unwrap_err().contains("copy_cmd"));
    }

    #[test]
    fn theme_and_mouse_config_defaults_and_overrides() {
        let defaults: TuiConfig = toml::from_str("").unwrap();
        assert_eq!(defaults.theme, ThemeMode::Dark);
        assert!(defaults.mouse);

        let light: TuiConfig = toml::from_str("theme = 'light'\nmouse = false").unwrap();
        assert_eq!(light.theme, ThemeMode::Light);
        assert!(!light.mouse);

        let ansi: TuiConfig = toml::from_str("theme = 'ansi'").unwrap();
        assert_eq!(ansi.theme, ThemeMode::Ansi);
        assert!(ansi.mouse);

        assert!(toml::from_str::<TuiConfig>("theme = 'solarized'").is_err());
    }
}
