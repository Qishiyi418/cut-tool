//! Command-line flag parsing for `cuttool.exe`.

/// Parsed startup options for the resident tray daemon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliOptions {
    /// `--memory-probe`: create hidden message window, trim working set, and idle
    /// without tray icon, hotkey registration, or auto-launch sync.
    pub memory_probe: bool,
    /// `--capture`: trigger a capture immediately (or signal the running instance).
    pub trigger_capture: bool,
    /// `--settings`: open settings immediately (or forward `OpenSettings` to the running instance).
    pub open_settings: bool,
    /// `--quit` / `--exit`: ask a running instance to shut down cleanly and exit.
    pub quit_existing: bool,
}

/// Parses process command-line arguments (excluding argv[0]).
pub fn parse_args<I, S>(args: I) -> CliOptions
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut opts = CliOptions::default();

    for raw in args {
        let arg = raw.as_ref().trim();
        if arg.eq_ignore_ascii_case("--memory-probe") {
            opts.memory_probe = true;
        } else if arg.eq_ignore_ascii_case("--capture") || arg.eq_ignore_ascii_case("-c") {
            opts.trigger_capture = true;
        } else if arg.eq_ignore_ascii_case("--settings") || arg.eq_ignore_ascii_case("-s") {
            opts.open_settings = true;
        } else if arg.eq_ignore_ascii_case("--quit") || arg.eq_ignore_ascii_case("--exit") {
            opts.quit_existing = true;
        }
    }

    opts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_args_produce_defaults() {
        let opts = parse_args(Vec::<&str>::new());
        assert_eq!(opts, CliOptions::default());
    }

    #[test]
    fn parses_all_supported_flags_case_insensitively() {
        let opts = parse_args(["--MEMORY-PROBE", "--Capture", "--settings"]);
        assert!(opts.memory_probe);
        assert!(opts.trigger_capture);
        assert!(opts.open_settings);
        assert!(!opts.quit_existing);
    }

    #[test]
    fn parses_short_and_quit_flags_ignoring_unknown_args() {
        let opts = parse_args(["--unknown", "foo", "-c", "--exit"]);
        assert!(!opts.memory_probe);
        assert!(opts.trigger_capture);
        assert!(!opts.open_settings);
        assert!(opts.quit_existing);
    }
}
