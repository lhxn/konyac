use crate::client::konyac::ThinkingLevel;
use crate::schemas::validate_bcp47_lang;
use clap::Parser;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;

pub const MAX_STDIN_BYTES: usize = 12 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "konyac-tui",
    version,
    about = "Terminal UI for konyac translation, Wordbook, and FSRS-5 Review"
)]
pub struct Cli {
    /// Override konyac daemon endpoint (unix:/path or http(s)://host[:port])
    #[arg(long, env = "KONYAC_ENDPOINT")]
    pub endpoint: Option<String>,

    /// Path to konyac daemon config file (reads [server])
    #[arg(long, env = "KONYAC_CONFIG")]
    pub config: Option<PathBuf>,

    /// Path to konyac-tui config file
    #[arg(long, env = "KONYAC_TUI_CONFIG")]
    pub tui_config: Option<PathBuf>,

    /// Launch in popup mode
    #[arg(long)]
    pub popup: bool,

    /// Accept selection sessions on a private Unix socket
    #[arg(long, value_name = "PATH", requires = "popup", conflicts_with_all = ["vocab","review","output_file"])]
    pub listen: Option<PathBuf>,

    /// Send text to an existing popup without opening a terminal
    #[arg(long, value_name = "PATH", conflicts_with_all = ["listen", "popup", "vocab","review","output_file","extra","target_lang","service","model","thinking"])]
    pub send_selection: Option<PathBuf>,

    /// Write copied translation to file on copy-and-quit
    #[arg(long, value_name = "PATH")]
    pub output_file: Option<PathBuf>,

    /// Source app/window context metadata passed by hotkey script
    #[arg(long)]
    pub context: Option<String>,

    /// Trusted supplemental instructions appended to `extra`
    #[arg(long)]
    pub extra: Option<String>,

    /// Override default target language (BCP-47 tag, e.g. zh-CN, en, ja)
    #[arg(long)]
    pub target_lang: Option<String>,

    /// Override default konyac service
    #[arg(long)]
    pub service: Option<String>,

    /// Override default model
    #[arg(long)]
    pub model: Option<String>,

    /// Override reasoning/thinking depth (minimal, low, medium, high)
    #[arg(long)]
    pub thinking: Option<ThinkingLevel>,

    /// Open Wordbook directly
    #[arg(long, conflicts_with = "review")]
    pub vocab: bool,

    /// Open FSRS-5 Review directly
    #[arg(long)]
    pub review: bool,

    /// Override the vocabulary daemon socket
    #[arg(long, env = "KONYAC_VOCABD_SOCKET", value_name = "PATH", value_parser = clap::builder::OsStringValueParser::new())]
    pub vocabd_socket: Option<std::ffi::OsString>,

    /// Initial text to translate
    #[arg(value_name = "TEXT", conflicts_with_all = ["vocab", "review"])]
    pub text: Vec<String>,
}

impl Cli {
    pub fn parse_with_socket_override() -> (Self, Option<PathBuf>) {
        use clap::{CommandFactory, FromArgMatches, parser::ValueSource};
        let matches = Self::command().get_matches();
        let cli = Self::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
        let socket_override = (matches.value_source("vocabd_socket")
            == Some(ValueSource::CommandLine))
        .then(|| cli.vocabd_socket.as_ref().map(PathBuf::from))
        .flatten()
        .filter(|path| !path.as_os_str().is_empty());
        (cli, socket_override)
    }

    pub fn standalone_vocab_mode(&self) -> bool {
        self.vocab || self.review
    }
}

#[derive(Debug, Default)]
pub struct InitialCapture {
    pub text: String,
    pub auto_translate: bool,
    pub popup_mode: bool,
    pub warnings: Vec<String>,
}

pub fn capture_initial_input(cli: &Cli) -> Result<InitialCapture, String> {
    if let Some(ref lang) = cli.target_lang {
        validate_bcp47_lang(lang).map_err(|e| format!("Invalid --target-lang: {e}"))?;
    }
    if let Some(ref path) = cli.output_file
        && path.as_os_str().is_empty()
    {
        return Err("Invalid --output-file: path cannot be empty".into());
    }

    let mut capture = InitialCapture::default();

    if cli.standalone_vocab_mode() {
        capture.popup_mode = cli.popup;
        return Ok(capture);
    }

    if !cli.text.is_empty() {
        capture.text = cli.text.join(" ");
    } else if !std::io::stdin().is_terminal() {
        let mut buf = Vec::new();
        std::io::stdin()
            .take((MAX_STDIN_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("Failed to read piped stdin: {e}"))?;
        if buf.len() > MAX_STDIN_BYTES {
            return Err("Piped stdin exceeds 12 MiB limit".into());
        }
        let s = String::from_utf8(buf)
            .map_err(|_| "Piped stdin must be valid UTF-8 text".to_string())?;
        if !s.trim().is_empty() {
            capture.text = s;
        }
    }

    capture.auto_translate = !capture.text.trim().is_empty();
    capture.popup_mode = cli.popup || capture.auto_translate;

    Ok(capture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_vocab_flags_conflict_with_each_other_and_text() {
        let cli =
            Cli::try_parse_from(["konyac-tui", "--vocab", "--vocabd-socket", "/tmp/book.sock"])
                .unwrap();
        assert!(cli.vocab && !cli.review);
        assert_eq!(cli.vocabd_socket.unwrap(), "/tmp/book.sock");
        let cli = Cli::try_parse_from(["konyac-tui", "--review", "--vocabd-socket", ""]).unwrap();
        assert!(cli.review && !cli.vocab);
        assert!(cli.vocabd_socket.as_ref().unwrap().is_empty());
        let capture = capture_initial_input(&cli).unwrap();
        assert!(!capture.auto_translate);
        assert!(capture.text.is_empty());

        for flags in [
            ["--vocab", "translate-me"],
            ["--review", "translate-me"],
            ["--vocab", "--review"],
        ] {
            let error = Cli::try_parse_from(["konyac-tui", flags[0], flags[1]]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
    }

    #[test]
    fn cli_accepts_popup_and_output_file_and_rejects_removed_flags() {
        let cli = Cli::parse_from([
            "konyac-tui",
            "--popup",
            "--output-file",
            "/tmp/out.txt",
            "hello",
            "world",
        ]);
        let capture = capture_initial_input(&cli).unwrap();
        assert_eq!(capture.text, "hello world");
        assert!(capture.auto_translate);
        assert!(capture.popup_mode);

        let popup_empty = Cli::parse_from(["konyac-tui", "--popup"]);
        let empty_cap = capture_initial_input(&popup_empty).unwrap();
        assert!(!empty_cap.auto_translate);
        assert!(empty_cap.popup_mode);

        assert!(Cli::try_parse_from(["konyac-tui", "--selection"]).is_err());
        assert!(Cli::try_parse_from(["konyac-tui", "--clipboard"]).is_err());
        assert!(Cli::try_parse_from(["konyac-tui", "--selection-or-clipboard"]).is_err());
        assert!(Cli::try_parse_from(["konyac-tui", "--image", "a.png"]).is_err());
    }
}
