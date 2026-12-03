use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl LogLevel {
    fn parse(raw: &str) -> Option<Self> {
        let mut selected = None;
        for part in raw.split(',') {
            let token = part.trim();
            if token.is_empty() {
                continue;
            }
            let level_str = match token.split_once('=') {
                Some((target, lvl)) if target.trim().eq_ignore_ascii_case("konyac") => lvl.trim(),
                Some(_) => continue,
                None => token,
            };
            let parsed = match level_str.to_ascii_lowercase().as_str() {
                "error" => Some(Self::Error),
                "warn" | "warning" => Some(Self::Warn),
                "info" => Some(Self::Info),
                "debug" | "trace" => Some(Self::Debug),
                _ => None,
            };
            if parsed.is_some() {
                selected = parsed;
            }
        }
        selected
    }

    fn from_env() -> Self {
        std::env::var("KONYAC_LOG")
            .ok()
            .and_then(|v| Self::parse(&v))
            .or_else(|| std::env::var("RUST_LOG").ok().and_then(|v| Self::parse(&v)))
            .unwrap_or(Self::Warn)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

static LOG_LEVEL: OnceLock<LogLevel> = OnceLock::new();

pub fn init(verbose: bool) {
    let level = if verbose {
        LogLevel::Debug
    } else {
        LogLevel::from_env()
    };
    let _ = LOG_LEVEL.set(level);
}

#[inline]
pub fn enabled(level: LogLevel) -> bool {
    let current = *LOG_LEVEL.get_or_init(LogLevel::from_env);
    level <= current
}

#[inline]
pub fn emit(level: LogLevel, args: std::fmt::Arguments<'_>) {
    if enabled(level) {
        eprintln!("[konyac] {} {args}", level.label());
    }
}

macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::logging::emit($crate::logging::LogLevel::Error, format_args!($($arg)*))
    };
}

macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::logging::emit($crate::logging::LogLevel::Warn, format_args!($($arg)*))
    };
}

macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::logging::emit($crate::logging::LogLevel::Info, format_args!($($arg)*))
    };
}

macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::logging::emit($crate::logging::LogLevel::Debug, format_args!($($arg)*))
    };
}

pub(crate) use {log_debug, log_error, log_info, log_warn};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_log_levels_and_target_directives() {
        assert_eq!(LogLevel::parse("error"), Some(LogLevel::Error));
        assert_eq!(LogLevel::parse("WARN"), Some(LogLevel::Warn));
        assert_eq!(LogLevel::parse("info"), Some(LogLevel::Info));
        assert_eq!(LogLevel::parse("debug"), Some(LogLevel::Debug));
        assert_eq!(
            LogLevel::parse("hyper=warn,konyac=debug"),
            Some(LogLevel::Debug)
        );
        assert_eq!(LogLevel::parse("hyper=debug"), None);
        assert_eq!(LogLevel::parse(""), None);
    }
}
