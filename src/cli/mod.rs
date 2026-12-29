//! The non-interactive command surface: argument parsing, dispatch and the
//! themed `--help` output.
//!
//! Lives at `src/cli` (app level, not TUI level) and is declared by
//! `src/tui/main.rs` with an explicit `#[path]`, because the help screen is
//! painted with the user's active theme - a TUI asset - while everything else
//! (session lookup, update, paths) is plain command-line work.
//!
//! The grammar is deliberately small and hand-parsed: `morpheus` is an interactive
//! TUI first, and its CLI is a handful of flags plus a few commands. A parser
//! crate would be more surface than the surface it parses.
//!
//! ```text
//! morpheus                          start the TUI
//! morpheus -c | --continue          start in the most recently active session here
//! morpheus -s <id> | --session <id> start in a specific session
//! morpheus update [version] [-y]    install the latest (or a pinned) release
//! morpheus paths                    print the storage directories
//! morpheus server --stdio           serve local session history over JSON-RPC
//! morpheus whatsapp                 answer WhatsApp messages with the agent
//! morpheus workflow <action>        run a local workflow operation
//! morpheus -h | --help [command]    show help
//! morpheus -v | --version           print the version
//! ```

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub mod help;
pub mod paths;
pub mod resume;
pub mod style;
pub mod update;
pub mod workflow;

/// Program name used in usage lines and error hints.
pub const NAME: &str = "morpheus";

/// The version `--version` prints, the help header shows and `update` reports
/// against. Compile-time so it can never drift from the release tag.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Every command `morpheus --help` documents.
///
/// This list is also what `morpheus help <command>` validates against, so a
/// command cannot ship without a help page (the guard test in [`help`] keeps
/// the two in lockstep).
pub const COMMANDS: &[&str] = &["update", "paths", "whatsapp", "workflow", "server", "help"];

/// Options for the plain `morpheus` (TUI) start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// `-c` / `--continue`: resume the most recently active session of the
    /// current directory.
    pub continue_last: bool,
    /// `-s <id>` / `--session <id>`: resume one specific session.
    pub session_id: Option<String>,
    #[cfg(debug_assertions)]
    pub mock_issues: bool,
}

/// What this process should do, resolved from `argv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    /// Start the interactive TUI.
    Launch(LaunchOptions),
    /// `morpheus update [version]`
    Update(update::UpdateOptions),
    /// `morpheus paths`
    Paths,
    /// `morpheus whatsapp` - the WhatsApp interface without the TUI.
    WhatsApp,
    /// Serve application RPC on standard input and output.
    ServerStdio,
    /// Serve workspace history, edits, and turns over authenticated WSS.
    ServerWss(morpheus::server::WssOptions),
    /// Operate a durable local workflow.
    Workflow(workflow::Options),
    /// `morpheus --check-keyring` - the keyring diagnostic, unchanged.
    CheckKeyring,
    /// Print help and exit 0. `None` = the top-level page.
    Help(Option<String>),
    /// Print the version and exit 0.
    Version,
}

/// A malformed command line. Carries the message only: the caller prints it
/// and exits with the usage-error status, so no caller has to classify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    message: String,
}

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    fn unknown_flag(flag: &str) -> Self {
        Self::new(format!("unexpected argument '{flag}'"))
    }

    /// The same error plus the command it belongs to, for its help hint.
    fn in_command(mut self, command: &str) -> Self {
        self.message = format!("{} (in '{command}')", self.message);
        self
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Parse `argv` (without the program name).
pub fn parse<I>(args: I) -> Result<Invocation, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<_> = args.into_iter().collect();
    if args.first().is_some_and(|arg| arg == "workflow") {
        return workflow::parse(&args[1..]);
    }
    // Lossy on purpose: for the top-level flags and the session commands the
    // only values are an optional session id and a release version, both ASCII
    // by construction. A non-UTF-8 argument elsewhere is an unknown argument,
    // not a crash. `server` reads its paths from the raw arguments instead.
    let lossy: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();

    let mut launch = LaunchOptions::default();
    let mut index = 0;
    while index < lossy.len() {
        let arg = lossy[index].as_str();
        match arg {
            "-h" | "--help" => return Ok(Invocation::Help(help_subject(&lossy[index + 1..])?)),
            "-v" | "--version" => return Ok(Invocation::Version),
            "-c" | "--continue" => launch.continue_last = true,
            #[cfg(debug_assertions)]
            "--mock-issues" => launch.mock_issues = true,
            "-s" | "--session" => {
                let value = lossy.get(index + 1).ok_or_else(|| {
                    CliError::new("a session id is required: -s <id> / --session <id>")
                })?;
                if launch.session_id.replace(value.clone()).is_some() {
                    return Err(CliError::new("--session was given more than once"));
                }
                index += 1;
            }
            "--check-keyring" => return Ok(Invocation::CheckKeyring),
            _ => {
                if let Some(value) = arg.strip_prefix("--session=") {
                    if value.is_empty() {
                        return Err(CliError::new("a session id is required: --session=<id>"));
                    }
                    if launch.session_id.replace(value.to_string()).is_some() {
                        return Err(CliError::new("--session was given more than once"));
                    }
                } else if arg.starts_with('-') {
                    return Err(CliError::unknown_flag(arg));
                } else {
                    return parse_command(arg, &args[index + 1..]);
                }
            }
        }
        index += 1;
    }

    if launch.continue_last && launch.session_id.is_some() {
        return Err(CliError::new(
            "-c/--continue and -s/--session are mutually exclusive",
        ));
    }
    Ok(Invocation::Launch(launch))
}

/// Parse the first positional token as a command name plus that command's own
/// arguments.
fn parse_command(command: &str, rest: &[OsString]) -> Result<Invocation, CliError> {
    if command == "server" {
        return parse_server(rest);
    }
    let rest: Vec<String> = rest
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match command {
        "update" => parse_update(&rest),
        "paths" => {
            if let Some(arg) = rest.first() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Invocation::Help(Some("paths".to_string()))),
                    other => return Err(CliError::unknown_flag(other).in_command("paths")),
                }
            }
            Ok(Invocation::Paths)
        }
        "whatsapp" => {
            if let Some(arg) = rest.first() {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(Invocation::Help(Some("whatsapp".to_string()))),
                    other => return Err(CliError::unknown_flag(other).in_command("whatsapp")),
                }
            }
            Ok(Invocation::WhatsApp)
        }
        "help" => Ok(Invocation::Help(help_subject(&rest)?)),
        other => Err(CliError::new(format!(
            "unknown command '{other}' - available commands: {}",
            COMMANDS.join(", ")
        ))),
    }
}

/// Parse `morpheus server` from the raw arguments, so the certificate and
/// private-key paths reach the listener byte for byte.
fn parse_server(rest: &[OsString]) -> Result<Invocation, CliError> {
    let flag = |arg: &OsString, expected: &str| arg.to_str() == Some(expected);
    match rest {
        [stdio] if flag(stdio, "--stdio") => Ok(Invocation::ServerStdio),
        [help] if flag(help, "-h") || flag(help, "--help") => {
            Ok(Invocation::Help(Some("server".to_string())))
        }
        [wss, address] if flag(wss, "--wss") => {
            let address = parse_wss_address(address)?;
            if !address.ip().is_loopback() {
                return Err(CliError::new(
                    "cleartext WSS requires a loopback bind address; add --tls-cert and --tls-key for external listeners",
                ));
            }
            Ok(Invocation::ServerWss(morpheus::server::WssOptions {
                address,
                tls: None,
            }))
        }
        [wss, address, cert_flag, cert, key_flag, key]
            if flag(wss, "--wss")
                && flag(cert_flag, "--tls-cert")
                && flag(key_flag, "--tls-key") =>
        {
            let address = parse_wss_address(address)?;
            Ok(Invocation::ServerWss(morpheus::server::WssOptions {
                address,
                tls: Some(morpheus::server::WssTls {
                    certificate: PathBuf::from(cert),
                    private_key: PathBuf::from(key),
                }),
            }))
        }
        _ => Err(CliError::new(
            "usage: morpheus server --stdio | --wss <address:port> [--tls-cert <file> --tls-key <file>]",
        )),
    }
}

fn parse_wss_address(address: &OsString) -> Result<std::net::SocketAddr, CliError> {
    address
        .to_str()
        .and_then(|address| address.parse().ok())
        .ok_or_else(|| CliError::new("invalid WSS socket address"))
}

fn parse_update(rest: &[String]) -> Result<Invocation, CliError> {
    let mut options = update::UpdateOptions::default();
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "-h" | "--help" => return Ok(Invocation::Help(Some("update".to_string()))),
            "-y" | "--yes" => options.assume_yes = true,
            other if other.starts_with('-') => {
                return Err(CliError::unknown_flag(other).in_command("update"));
            }
            version => {
                if options.target.is_some() {
                    return Err(CliError::new("only one version can be installed at a time"));
                }
                options.target = Some(version.to_string());
            }
        }
        index += 1;
    }
    Ok(Invocation::Update(options))
}

/// The command named after `help` / `--help`, validated against [`COMMANDS`].
fn help_subject(rest: &[String]) -> Result<Option<String>, CliError> {
    let Some(subject) = rest.first() else {
        return Ok(None);
    };
    if subject.starts_with('-') {
        // `morpheus help --foo` is a mistake, not a request for global help.
        return Err(CliError::unknown_flag(subject));
    }
    if COMMANDS.contains(&subject.as_str()) {
        Ok(Some(subject.clone()))
    } else {
        Err(CliError::new(format!(
            "unknown command '{subject}' - available commands: {}",
            COMMANDS.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Invocation, CliError> {
        parse(args.iter().map(OsString::from))
    }

    fn launch(args: &[&str]) -> LaunchOptions {
        match parse_args(args).expect("expected a successful parse") {
            Invocation::Launch(options) => options,
            other => panic!("expected a TUI launch, got {other:?}"),
        }
    }

    #[test]
    fn no_arguments_starts_the_tui() {
        assert_eq!(launch(&[]), LaunchOptions::default());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn mock_issues_is_an_opt_in_for_the_tui() {
        assert!(launch(&["--mock-issues"]).mock_issues);
        assert!(!launch(&[]).mock_issues);
    }

    #[test]
    fn continue_flags_resume_the_last_session() {
        assert!(launch(&["-c"]).continue_last);
        assert!(launch(&["--continue"]).continue_last);
    }

    #[test]
    fn session_id_accepts_every_spelling() {
        for args in [
            vec!["-s", "123"],
            vec!["--session", "123"],
            vec!["--session=123"],
        ] {
            assert_eq!(
                launch(&args).session_id.as_deref(),
                Some("123"),
                "spelling {args:?}"
            );
        }
    }

    #[test]
    fn session_without_a_value_is_a_usage_error() {
        let error = parse_args(&["--session"]).unwrap_err();
        assert!(error.to_string().contains("session id"), "{error}");
    }

    #[test]
    fn continue_and_session_together_are_refused() {
        let error = parse_args(&["-c", "-s", "123"]).unwrap_err();
        assert!(error.to_string().contains("mutually exclusive"), "{error}");
    }

    #[test]
    fn help_takes_an_optional_documented_command() {
        assert_eq!(parse_args(&["--help"]).unwrap(), Invocation::Help(None));
        assert_eq!(parse_args(&["-h"]).unwrap(), Invocation::Help(None));
        assert_eq!(
            parse_args(&["help", "update"]).unwrap(),
            Invocation::Help(Some("update".into()))
        );
        assert_eq!(
            parse_args(&["--help", "paths"]).unwrap(),
            Invocation::Help(Some("paths".into()))
        );
    }

    #[test]
    fn help_refuses_an_unknown_command() {
        let error = parse_args(&["help", "frobnicate"]).unwrap_err();
        assert!(error.to_string().contains("unknown command"), "{error}");
    }

    #[test]
    fn version_short_and_long_forms() {
        assert_eq!(parse_args(&["-v"]).unwrap(), Invocation::Version);
        assert_eq!(parse_args(&["--version"]).unwrap(), Invocation::Version);
    }

    #[test]
    fn paths_takes_no_arguments() {
        assert_eq!(parse_args(&["paths"]).unwrap(), Invocation::Paths);
        let error = parse_args(&["paths", "--fast"]).unwrap_err();
        assert!(error.to_string().contains("--fast"), "{error}");
    }

    #[test]
    fn server_requires_the_stdio_transport_and_has_help() {
        assert_eq!(
            parse_args(&["server", "--stdio"]).unwrap(),
            Invocation::ServerStdio
        );
        assert!(parse_args(&["server"]).is_err());
        assert!(parse_args(&["server", "--stdio", "--extra"]).is_err());
        assert_eq!(
            parse_args(&["server", "--help"]).unwrap(),
            Invocation::Help(Some("server".into()))
        );
    }

    /// A key path is not text: the bytes reach the listener unchanged.
    #[cfg(unix)]
    #[test]
    fn server_keeps_the_byte_paths_of_the_key_files() {
        use std::os::unix::ffi::OsStringExt;
        let cert = OsString::from_vec(b"cert-\xff.pem".to_vec());
        let key = OsString::from_vec(b"key-\xfe.pem".to_vec());
        let args = [
            OsString::from("server"),
            OsString::from("--wss"),
            OsString::from("127.0.0.1:7443"),
            OsString::from("--tls-cert"),
            cert.clone(),
            OsString::from("--tls-key"),
            key.clone(),
        ];
        match parse(args).unwrap() {
            Invocation::ServerWss(options) => {
                let tls = options.tls.expect("TLS flags produce a TLS listener");
                assert_eq!(tls.certificate, PathBuf::from(cert));
                assert_eq!(tls.private_key, PathBuf::from(key));
            }
            other => panic!("expected a WSS server, got {other:?}"),
        }
    }

    #[test]
    fn server_allows_cleartext_only_on_loopback() {
        match parse_args(&["server", "--wss", "127.0.0.1:7443"]).unwrap() {
            Invocation::ServerWss(options) => {
                assert!(options.tls.is_none());
                assert_eq!(options.address.to_string(), "127.0.0.1:7443");
            }
            other => panic!("expected a WSS server, got {other:?}"),
        }
        assert!(parse_args(&["server", "--wss", "0.0.0.0:7443"]).is_err());
        assert!(
            parse_args(&[
                "server",
                "--wss",
                "0.0.0.0:7443",
                "--tls-cert",
                "cert.pem",
                "--tls-key",
                "key.pem"
            ])
            .is_ok()
        );
    }

    #[test]
    fn whatsapp_takes_no_arguments_and_has_help() {
        assert_eq!(parse_args(&["whatsapp"]).unwrap(), Invocation::WhatsApp);
        assert_eq!(
            parse_args(&["whatsapp", "--help"]).unwrap(),
            Invocation::Help(Some("whatsapp".into()))
        );
        let error = parse_args(&["whatsapp", "--pair"]).unwrap_err();
        assert!(error.to_string().contains("--pair"), "{error}");
    }

    #[test]
    fn update_accepts_a_pinned_version_and_yes() {
        let options = match parse_args(&["update"]).unwrap() {
            Invocation::Update(options) => options,
            other => panic!("expected update, got {other:?}"),
        };
        assert_eq!(options, update::UpdateOptions::default());

        let options = match parse_args(&["update", "v0.2.3", "-y"]).unwrap() {
            Invocation::Update(options) => options,
            other => panic!("expected update, got {other:?}"),
        };
        assert_eq!(options.target.as_deref(), Some("v0.2.3"));
        assert!(options.assume_yes);
    }

    #[test]
    fn update_refuses_two_versions() {
        let error = parse_args(&["update", "v0.2.3", "v0.2.4"]).unwrap_err();
        assert!(error.to_string().contains("only one version"), "{error}");
    }

    #[test]
    fn update_help_is_scoped_to_the_command() {
        assert_eq!(
            parse_args(&["update", "--help"]).unwrap(),
            Invocation::Help(Some("update".into()))
        );
    }

    #[test]
    fn unknown_flags_and_commands_are_refused() {
        assert!(parse_args(&["--nope"]).is_err());
        assert!(parse_args(&["frobnicate"]).is_err());
    }

    #[test]
    fn check_keyring_stays_available() {
        assert_eq!(
            parse_args(&["--check-keyring"]).unwrap(),
            Invocation::CheckKeyring
        );
    }
}
