//! The client-side runners `main` dispatches to: every invocation that
//! talks to (or merely names) a daemon without serving one — `--cmd`,
//! `status`, `--list-servers`, `observe`/`control`, `attach`, and the
//! no-socket one-shots `--gen-config`/`--install-skill` — plus the socket
//! resolution and reserved-name refusal they share.

use par_mux::mux::config::{self, write_file};

#[cfg(feature = "attach")]
use super::AttachCommand;
use super::{effective, Cli, StreamArgs};

/// `par-mux observe|control`: resolve the socket like every client verb,
/// then hand the stream to the library runner.
pub(super) fn run_pane_stream(
    cli: &mut Cli,
    args: StreamArgs,
    control: bool,
) -> std::process::ExitCode {
    let StreamArgs {
        target,
        no_seed,
        size,
        at,
    } = args;
    cli.name = at.name.or(cli.name.take());
    cli.socket = at.socket.or(cli.socket.take());
    cli.state_dir = at.state_dir.or(cli.state_dir.take());
    // Exit 2 is the mid-stream drop; a refused invocation is 1.
    if refuse_reserved_server_name(cli.name.as_deref(), cli.socket.as_ref()) {
        return std::process::ExitCode::from(1);
    }
    let size = match size.as_deref().map(parse_size).transpose() {
        Ok(size) => size,
        Err(message) => {
            eprintln!("par-mux: {message}");
            return std::process::ExitCode::from(1);
        }
    };
    let path = resolve_cli_socket(cli);
    let options = par_mux::mux::pane_stream::StreamOptions {
        control,
        size,
        no_seed,
        seed_timeout: None,
    };
    let code = par_mux::mux::pane_stream::run(&path, &target, &options);
    std::process::ExitCode::from(u8::try_from(code).unwrap_or(2))
}

/// `--size WxH`, both halves positive and within the daemon's cap.
fn parse_size(raw: &str) -> Result<(u16, u16), String> {
    raw.split_once('x')
        .and_then(|(c, r)| Some((c.parse::<u16>().ok()?, r.parse::<u16>().ok()?)))
        .filter(|(c, r)| *c > 0 && *r > 0)
        .ok_or_else(|| format!("--size expects WxH, got {raw:?}"))
        .and_then(par_mux::mux::pane_stream::check_size)
}

/// Run one control command against the daemon on `path` (client mode).
///
/// Returns the process exit code: 0 on `%end`, 1 on `%error` or when no
/// daemon owns the socket, 2 on an empty command or a transport failure.
pub(super) fn run_command(path: &std::path::Path, command: &str) -> std::process::ExitCode {
    run_command_budgeted(path, command, None)
}

/// [`run_command`] with the default reply budget — the one a command
/// without a budget of its own waits for — replaced by `default_budget`
/// when given, so a late reply can be driven in milliseconds.
fn run_command_budgeted(
    path: &std::path::Path,
    command: &str,
    default_budget: Option<std::time::Duration>,
) -> std::process::ExitCode {
    match command_output(path, command, default_budget) {
        Ok(text) => emit_stdout(&text),
        Err((code, message)) => {
            eprintln!("par-mux: {message}");
            std::process::ExitCode::from(code)
        }
    }
}

/// What [`run_command`] prints: the reply as stdout text, or the exit code
/// and the message that says why there is none.
fn command_output(
    path: &std::path::Path,
    command: &str,
    default_budget: Option<std::time::Duration>,
) -> Result<String, (u8, String)> {
    if command.trim().is_empty() {
        return Err((2, "empty command".into()));
    }
    // The wire is line-based: a newline would end this command and start
    // another, so text forwarded through a payload could run `kill-server`.
    if command.contains(['\n', '\r']) {
        return Err((
            2,
            "command contains a newline; one invocation carries one command (type \
             multi-line text one line per send-keys, or as bytes with -H)"
                .into(),
        ));
    }
    if command.trim() == "help" {
        let names = par_mux::mux::command::command_names();
        return Ok(format!("{}\n", names.join("\n")));
    }
    let budget = par_mux::mux::command::reply_timeout(command)
        .or(default_budget)
        .unwrap_or(par_mux::mux::client::REPLY_TIMEOUT);
    let deadline = std::time::Instant::now() + budget;
    let remaining = || deadline.saturating_duration_since(std::time::Instant::now());
    // A command that may block for hours still gives up on the connect after
    // the ordinary reply budget.
    let connect_budget = budget.min(par_mux::mux::client::REPLY_TIMEOUT);
    let mut client = connect_within(path, connect_budget).map_err(|err| match err {
        ConnectFailure::Busy(message) => (2, format!("{message}; command not sent")),
        ConnectFailure::NoDaemon(message) => (1, message),
    })?;
    client.discard_notifications();
    let liveness = LivenessProbe::start(path, remaining());
    match client.send_checked_timeout(par_mux::mux::client::COMMAND_ONLY_PRELUDE, remaining()) {
        Ok(reply) if reply.ok => {}
        Ok(reply) => {
            return Err((
                1,
                format!("command prelude rejected: {}", reply.body.join("\n")),
            ));
        }
        Err(err) => {
            // A close without a framed reply names itself: the probe
            // reconnects, asks `version`, and classifies the one-line
            // answer — a hook-only pane endpoint, or (PM-029) a daemon at
            // the reader limit, whose rc 2 would read as a reply-budget
            // timeout to agents.
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
            ) {
                match prelude_refusal(path, remaining()) {
                    Some(PreludeRefusal::HookOnly) => {
                        return Err((
                            1,
                            "this pane has hook-only access; start the daemon with \
                             --expose-control-socket"
                                .into(),
                        ));
                    }
                    Some(PreludeRefusal::Capacity(line)) => {
                        let text = line.trim();
                        let text = text.strip_prefix("{\"error\":\"").unwrap_or(text);
                        let text = text.strip_suffix("\"}").unwrap_or(text);
                        return Err((1, text.to_string()));
                    }
                    None => {}
                }
            }
            let found = if err.kind() == std::io::ErrorKind::TimedOut {
                liveness.verdict()
            } else {
                ""
            };
            return Err((
                2,
                format!("command prelude failed: {err}; command not sent{found}"),
            ));
        }
    }
    let remaining = remaining();
    if remaining.is_zero() {
        return Err((
            2,
            format!("reply budget expired during the command prelude; command not sent{ALIVE}"),
        ));
    }
    let reply = client
        .send_checked_timeout(command, remaining)
        .map_err(|err| {
            // Only the command name: arguments may carry set-environment
            // values, which can be secrets.
            let name = command.split_whitespace().next().unwrap_or_default();
            // A timed-out command was written to the daemon; only its
            // reply is late, so it may have run.
            let late = if err.kind() == std::io::ErrorKind::TimedOut {
                "; the daemon may have run it, so check before retrying"
            } else {
                ""
            };
            (2, format!("{name} failed: {err}{late}"))
        })?;
    if !reply.ok {
        return Err((1, reply.body.join("\n")));
    }
    Ok(body_text(&reply.body))
}

/// Why a client command has no connection, with the message that says so.
enum ConnectFailure {
    /// A daemon is there and did not take the connection in time.
    Busy(String),
    NoDaemon(String),
}

fn connect_within(
    path: &std::path::Path,
    budget: std::time::Duration,
) -> Result<par_mux::mux::MuxClient, ConnectFailure> {
    let deadline = std::time::Instant::now() + budget;
    par_mux::mux::MuxClient::connect_bounded(path, deadline).map_err(|err| {
        if err.kind() == std::io::ErrorKind::TimedOut {
            ConnectFailure::Busy(format!(
                "the daemon on {} is there but did not take the connection within {}ms",
                path.display(),
                budget.as_millis()
            ))
        } else {
            ConnectFailure::NoDaemon(format!(
                "no daemon running on {} ({err}) — start one with `par-mux` (or \
                 `par-mux --socket {}` for this socket)",
                path.display(),
                path.display()
            ))
        }
    })
}

/// The two endings of a "command not sent" message.
const ALIVE: &str = "; the daemon is alive but slow";
const SILENT: &str = "; the daemon answered nothing, so it may be hung or stopped";

/// The liveness probe's line: a hook frame with no method. Every daemon
/// refuses it with one JSON line, before it takes any lock a slow command
/// can hold.
const LIVENESS_LINE: &str = "{\"id\":\"liveness\"}";

/// Tells a slow daemon from a silent one while a command waits. It asks on
/// a connection of its own once half the budget has passed, so its answer
/// is in by the time the command gives up and it needs no time of its own.
/// Dropped earlier, it never connects.
struct LivenessProbe {
    answered: std::sync::mpsc::Receiver<()>,
    _waiting: std::sync::mpsc::Sender<()>,
}

impl LivenessProbe {
    fn start(path: &std::path::Path, budget: std::time::Duration) -> Self {
        use std::io::{BufRead as _, Write as _};
        use std::sync::mpsc::{channel, RecvTimeoutError};

        let (answer, answered) = channel();
        let (waiting, given_up) = channel::<()>();
        let path = path.to_path_buf();
        // A thread that cannot start leaves the daemon unproven: silent.
        let _ = std::thread::Builder::new()
            .name("par-mux-liveness".into())
            .spawn(move || {
                if given_up.recv_timeout(budget / 2) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
                let Ok(mut stream) = par_mux::mux::connect_local_stream(&path) else {
                    return;
                };
                if writeln!(stream, "{LIVENESS_LINE}")
                    .and_then(|()| stream.flush())
                    .is_err()
                {
                    return;
                }
                let mut line = String::new();
                if std::io::BufReader::new(stream)
                    .read_line(&mut line)
                    .is_ok_and(|n| n > 0)
                {
                    let _ = answer.send(());
                }
            });
        Self {
            answered,
            _waiting: waiting,
        }
    }

    fn verdict(&self) -> &'static str {
        match self.answered.try_recv() {
            Ok(()) => ALIVE,
            Err(_) => SILENT,
        }
    }
}

/// The reply body as stdout text: one newline-terminated line per body
/// line, and nothing at all for an empty body (`send-keys`, `kill-*`).
fn body_text(body: &[String]) -> String {
    body.iter().map(|line| format!("{line}\n")).collect()
}

/// Write `text` and flush. A closed pipe (`par-mux -c ... | head -1`) ends
/// the output quietly; any other failure is returned as the message to
/// report, because exit 0 must mean the output was delivered.
fn write_text(out: &mut dyn std::io::Write, text: &str) -> Result<(), String> {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => {
            Err(format!("write error: {err}"))
        }
        _ => Ok(()),
    }
}

/// [`write_text`] to stdout as an exit code: `println!` would panic (101)
/// on a write error.
pub(super) fn emit_stdout(text: &str) -> std::process::ExitCode {
    match write_text(&mut std::io::stdout().lock(), text) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            note!("par-mux: {message}");
            std::process::ExitCode::from(2)
        }
    }
}

/// `par-mux --list-servers`: enumerate and probe every known server under
/// the resolved state base, print one line per LIVE server, and prune the
/// dead ones SILENTLY — the enumeration owns cleanup, and the per-entry
/// "pruned a dead entry" notes were noise in every caller's output (Paul,
/// 2026-10-17). Registry entries whose probe failed are pruned as a side
/// effect. A `--socket`/NAME argument does
/// not narrow the list — discovery is user-wide, the flag pair is accepted
/// only so `par-mux --list-servers` reads uniformly with the other
/// client-mode flags.
pub(super) fn run_list_servers(cli: &Cli) -> std::process::ExitCode {
    let base = discovery_base(cli);
    let found = par_mux::mux::discovery::enumerate(&base);
    let default_socket = par_mux::mux::resolve_socket_path(None, None, None);
    let mut rows = String::new();
    for server in &found.live {
        let row = par_mux::mux::discovery::describe_server(server, Some(&default_socket));
        rows.push_str(&row);
        rows.push('\n');
    }
    if found.live.is_empty() {
        eprintln!("par-mux: no running par-mux servers");
    }
    emit_stdout(&rows)
}

/// The registry base this invocation reads and writes: `--state-dir`'s
/// value when given (tests), else the platform state base every
/// default-`--state-dir` daemon registers under.
fn discovery_base(cli: &Cli) -> std::path::PathBuf {
    match cli.state_dir.as_deref() {
        Some(dir) => dir.to_path_buf(),
        None => par_mux::mux::discovery::default_registry_base(),
    }
}

/// What the prelude-failure probe concluded about the peer.
#[derive(Debug, PartialEq)]
enum PreludeRefusal {
    /// The peer named the hook-only grammar (ENH-039): a pane endpoint.
    HookOnly,
    /// The peer named the reader limit (PM-029); the line carries it.
    Capacity(String),
}

/// Reconnect and ask the read-only `version` query, then classify the
/// FIRST line of the answer: a hook-only pane endpoint names the hook-only
/// grammar (ENH-039), a daemon at the reader limit names
/// max-active-readers (PM-029), a healthy control daemon answers a reply
/// block (no match). The write is allowed to fail — a capacity refusal is
/// written before the daemon reads anything, so the refusal line can sit
/// in the socket buffer ahead of a closed write side — and the read takes
/// its own thread (the stream's read timeout is not portable). It runs
/// only before the user command is sent.
fn prelude_refusal(path: &std::path::Path, budget: std::time::Duration) -> Option<PreludeRefusal> {
    if budget.is_zero() {
        return None;
    }
    let deadline = std::time::Instant::now() + budget;
    use interprocess::TryClone as _;
    use std::io::{BufRead, BufReader, Write as _};
    use std::sync::mpsc;

    let stream = par_mux::mux::ipc::connect_local_stream_bounded(path, deadline).ok()?;
    let Ok(mut writer) = stream.try_clone() else {
        return None;
    };
    let _ = writeln!(writer, "version");
    let _ = writer.flush();
    drop(writer);
    // The read takes its own thread: a control daemon that answered holds
    // the socket open, and the stream's read timeout is not portable.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stream).read_line(&mut line);
        if !read.is_ok_and(|n| n > 0) {
            let _ = tx.send(None);
            return;
        }
        let named = line.trim().to_string();
        let verdict = if named.contains("hook-only endpoint") {
            Some(PreludeRefusal::HookOnly)
        } else if named.contains("max-active-readers") {
            Some(PreludeRefusal::Capacity(named))
        } else {
            None
        };
        let _ = tx.send(verdict);
    });
    rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .unwrap_or(None)
}

/// The reserved daemon name "server" (`par-mux server stop` reads as
/// "stop the server" but addresses a daemon literally named "server" on
/// `par-mux-server.sock` — Paul, 2026-10-18). Returns true (after
/// printing the explanation) when the invocation must be refused; an
/// explicit `--socket` reads as deliberate and is allowed, and attach
/// keeps resolving any NAME normally.
pub(super) fn refuse_reserved_server_name(
    name: Option<&str>,
    socket: Option<&std::path::PathBuf>,
) -> bool {
    if socket.is_some() || name != Some("server") {
        return false;
    }
    eprintln!(
        "par-mux: \"server\" is reserved — `par-mux server …` addresses a daemon literally \
         named \"server\" (socket par-mux-server.sock), not \"the server\". The default \
         daemon takes no name: `par-mux stop`, `par-mux --stop`, `par-mux status`. To run \
         or address one named \"server\", pass --socket"
    );
    true
}

/// The socket-path resolution every client-side verb and the daemon
/// start share (the block main() used to inline): `--socket`, then NAME,
/// then `$PAR_MUX_CONTROL_SOCKET`/`$PAR_MUX_SOCKET`, then the unnamed
/// default. A relative path becomes absolute against the working
/// directory: the daemon seeds every pane's `PAR_MUX_SOCKET` from this
/// path, and a pane that changes directory cannot reach its daemon
/// through a relative one.
pub(super) fn resolve_cli_socket(cli: &Cli) -> std::path::PathBuf {
    let path = if cli.socket.is_some() || cli.name.is_some() {
        par_mux::mux::resolve_socket_path(cli.socket.as_deref(), cli.name.as_deref(), None)
    } else {
        let socket_env = std::env::var_os("PAR_MUX_SOCKET").filter(|v| !v.is_empty());
        let control_env = std::env::var_os("PAR_MUX_CONTROL_SOCKET").filter(|v| !v.is_empty());
        par_mux::mux::resolve_socket_path(None, None, control_env.or(socket_env).as_deref())
    };
    #[cfg(unix)]
    let path = std::path::absolute(&path).unwrap_or(path);
    path
}

/// The `state-dir` the daemon on `socket` runs with, through `show-options`.
/// `Ok(None)` when no daemon answers the socket; an empty string when one
/// does and uses the platform default this process resolves too (or is too old
/// to name its own). A daemon on another platform default names that
/// directory. `Err` when a daemon is there but did not say.
pub(super) fn daemon_state_dir(socket: &std::path::Path) -> std::io::Result<Option<String>> {
    let deadline = std::time::Instant::now() + par_mux::mux::client::REPLY_TIMEOUT;
    let mut client = match par_mux::mux::client::MuxClient::connect_bounded(socket, deadline) {
        Ok(client) => client,
        // A daemon too busy to take the connection is there and did not say.
        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => return Err(err),
        Err(_) => return Ok(None),
    };
    let reply = client.send_checked("show-options");
    // `--restart` forks next, which needs this process single-threaded.
    #[cfg(unix)]
    client.close_and_join();
    let reply = reply?;
    let value = |key: &str| {
        reply
            .body
            .iter()
            .filter(|_| reply.ok)
            .find_map(|line| line.strip_prefix(key))
    };
    value("state-dir=")
        .map(|dir| match value("platform-state-dir=") {
            Some(theirs)
                if dir.is_empty()
                    && std::path::Path::new(theirs)
                        != par_mux::mux::persist::platform_state_dir() =>
            {
                Some(theirs.to_string())
            }
            _ => Some(dir.to_string()),
        })
        .ok_or_else(|| {
            std::io::Error::other(format!(
                "show-options gave no state-dir: {}",
                reply.body.join(" ")
            ))
        })
}

/// `par-mux status` (R2): the one-shot orientation — build stamp,
/// workspaces, sessions, the displayed session, and the pane count, one
/// plain line each. Client-side composition over the existing queries:
/// no new wire surface, and a daemon too old to answer one of them
/// degrades that section to `?` instead of failing the whole reply.
pub(super) fn run_status(path: &std::path::Path) -> std::process::ExitCode {
    run_status_budgeted(path, STATUS_BUDGET)
}

/// Total time `status` spends waiting on replies across every section.
const STATUS_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

fn run_status_budgeted(
    path: &std::path::Path,
    budget: std::time::Duration,
) -> std::process::ExitCode {
    // One deadline bounds the connect and every section.
    let deadline = std::time::Instant::now() + budget;
    let mut client = match connect_within(path, budget) {
        Ok(client) => client,
        Err(ConnectFailure::Busy(message)) => {
            eprintln!("par-mux: {message}");
            return std::process::ExitCode::from(2);
        }
        Err(ConnectFailure::NoDaemon(message)) => {
            eprintln!("par-mux: {message}");
            return std::process::ExitCode::from(1);
        }
    };
    // Best-effort sections: each query's failure degrades to `?` so one
    // missing section never hides the rest. The first failure skips the
    // remaining queries: an unresponsive daemon costs `budget` instead of the
    // reply budget per section.
    let mut failed = false;
    let mut section = |client: &mut par_mux::mux::MuxClient, command: &str| -> Vec<String> {
        if failed {
            return vec!["?".to_string()];
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match client.send_checked_timeout(command, remaining) {
            Ok(reply) => reply.body,
            Err(_) => {
                failed = true;
                vec!["?".to_string()]
            }
        }
    };
    let stamp = section(&mut client, "version")
        .into_iter()
        .next()
        .unwrap_or_else(|| "?".to_string());
    let mut out = format!("par-mux {}  {}\n", path.display(), stamp);
    out.push_str("workspaces:\n");
    for line in section(&mut client, "list-workspaces") {
        out.push_str(&format!("  {line}\n"));
    }
    out.push_str("sessions:\n");
    for line in section(&mut client, "list-sessions") {
        out.push_str(&format!("  {line}\n"));
    }
    let displayed = section(&mut client, "switch-client")
        .into_iter()
        .next()
        .unwrap_or_else(|| "?".to_string());
    out.push_str(&format!("displayed: {displayed}\n"));
    let rows = section(&mut client, "list-panes");
    let panes = if rows == ["?"] {
        "?".to_string()
    } else {
        rows.iter()
            .filter(|l| l.starts_with('%'))
            .count()
            .to_string()
    };
    out.push_str(&format!("panes: {panes}\n"));
    // Present only while saves fail; an older daemon never says it.
    for line in section(&mut client, "show-options") {
        if let Some(reason) = line.strip_prefix("last-save-error=") {
            out.push_str(&format!("last state save failed: {reason}\n"));
        }
    }
    emit_stdout(&out)
}

/// par-mux attach: subcommand form — run the attach client and exit
/// with its code. The parsed --mode/--prefix ride above the config
/// file (flags > file); the mode/prefix/reload defaults come from the
/// resolved config; socket resolution lives in
/// AttachOptions::socket_path (same precedence as the daemon/--cmd).
#[cfg(feature = "attach")]
pub(super) fn run_attach(cli: &Cli, attach: &AttachCommand) -> std::process::ExitCode {
    // The client caps the facade at Error: its stderr IS the rendered
    // screen, and the emulator's per-sequence diagnostics (a chatty
    // TUI emits hundreds) would otherwise flood the display.
    log::set_max_level(log::LevelFilter::Error);
    let mut options = match attach.options() {
        Ok(options) => options,
        Err(message) => {
            // An unknown --mode spelling: fail loudly instead of
            // silently running the wrong mode (the manual-pass
            // `--mode rendered` report).
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "par-mux: {message}");
            return std::process::ExitCode::from(2);
        }
    };
    // The top-level `--socket` must reach the attach client: the
    // resolution ranks the explicit flag first (the documented
    // precedence), but the subcommand carries its own `--socket` and
    // silently dropped the global one, so `par-mux --socket PATH attach`
    // attached by `$PAR_MUX_SOCKET`/the default instead (found driving
    // the isolated-daemon drag repro, card 01a2301b).
    if options.socket.is_none() {
        options.socket = cli.socket.clone();
    }
    let eff = effective(cli, true);
    if options.prefix.is_none() {
        options.prefix = Some(eff.prefix.clone());
    }
    if options.reload.is_none() {
        options.reload = Some(eff.reload.clone());
    }
    let mode = match options.mode {
        Some(mode) => mode,
        None => {
            // The flag did not speak: the config file's mode tier (the
            // resolution defaults it to render). An unknown FILE value
            // falls back to the default with a warning — the file is
            // not a spelling error the user just typed.
            match eff.mode.to_ascii_lowercase().as_str() {
                "render" => par_mux::mux::attach::AttachMode::Render,
                "passthrough" => par_mux::mux::attach::AttachMode::Passthrough,
                other => {
                    use std::io::Write as _;
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "par-mux: unknown [client] mode {other:?} — using render"
                    );
                    par_mux::mux::attach::AttachMode::Render
                }
            }
        }
    };

    // Multi-server ambiguity guard: with NEITHER an explicit socket
    // NOR a name on the command line, enumerate under the resolved
    // registry base first. Multiple live servers: print the same
    // list `--list-servers` prints plus a hint, and refuse to pick
    // silently. Exactly one: attach there even when the default
    // resolution would name a different (dead) socket — "attach"
    // with one server running means that server. Zero or an
    // explicit target: unchanged behavior (the connect reports no
    // daemon on the resolved path).
    let explicit_target = attach_explicit_target(
        // The global `--socket` is plumbed into `options.socket` above, so
        // the guard sees it: an explicit flag (either spelling) must keep
        // the enumeration from overriding it (card 01a2301b — a global
        // `par-mux --socket PATH attach` silently attached the default
        // daemon).
        options.socket.as_deref(),
        attach.explicit_name(),
        std::env::var_os("PAR_MUX_SOCKET").as_deref(),
    );
    if explicit_target.is_none() {
        let base = discovery_base(cli);
        let found = par_mux::mux::discovery::enumerate(&base);
        if found.live.len() > 1 {
            use std::io::Write as _;
            let mut err = std::io::stderr().lock();
            let _ = writeln!(
                err,
                "par-mux: multiple par-mux servers are running — attach to one with \
                 `par-mux attach <name|path>` (append `-t <session>` when it holds \
                 several sessions):"
            );
            let default_socket = par_mux::mux::resolve_socket_path(None, None, None);
            for server in &found.live {
                let _ = writeln!(
                    err,
                    "  {}",
                    par_mux::mux::discovery::describe_server(server, Some(&default_socket))
                );
            }
            return std::process::ExitCode::from(1);
        }
        if let [single] = found.live.as_slice() {
            // Pre-resolve the socket so the attach client never needs
            // its own resolution: AttachOptions carries the explicit
            // path from here on.
            options.socket = Some(single.socket.clone());
        }
    }
    par_mux::mux::attach::run_with_mode(&options, mode)
}

/// --gen-config: write the effective config and exit. Resolution uses
/// the same function serve mode runs, so the generated file IS what
/// the daemon would resolve (modulo the socket flag tier, which this
/// path does see).
pub(super) fn run_gen_config(cli: &Cli) -> std::process::ExitCode {
    let eff = effective(cli, true);
    let Some(path) = config::config_file_path() else {
        eprintln!("par-mux: no config directory known (set PAR_MUX_CONFIG or XDG_CONFIG_HOME)");
        return std::process::ExitCode::FAILURE;
    };
    if let Err(err) = write_file(&path, &eff, cli.force) {
        eprintln!("par-mux: {err}");
        return std::process::ExitCode::FAILURE;
    }
    emit_stdout(&format!("par-mux: wrote {}\n", path.display()))
}

/// --install-skill: write the embedded agent skill and exit — no
/// socket, no daemon, so it also runs inside a pane.
pub(super) fn run_install_skill(cli: &Cli) -> std::process::ExitCode {
    let result = match cli.skills_dir.as_deref() {
        Some(dir) => par_mux::mux::skill_installer::install_skill_into(dir),
        None => par_mux::mux::skill_installer::install_skill(),
    };
    match result {
        Ok(path) => emit_stdout(&format!(
            "par-mux: installed agent skill to {}\n",
            path.display()
        )),
        Err(err) => {
            eprintln!("par-mux: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// Attach's explicit-target ladder: an explicit `--socket` first, then the
/// positional name — which may spell an absolute socket path, which
/// addresses that daemon directly — then `$PAR_MUX_SOCKET` (the pane
/// contract: panes spawn with it aimed at their hosting daemon, so an
/// env-only attach lands on the pane's own daemon instead of falling into
/// the multi-server chooser). `None` applies the chooser.
#[cfg(feature = "attach")]
fn attach_explicit_target(
    socket: Option<&std::path::Path>,
    name: Option<&str>,
    env_socket: Option<&std::ffi::OsStr>,
) -> Option<std::path::PathBuf> {
    socket
        .map(std::path::Path::to_path_buf)
        .or_else(|| name.map(|name| par_mux::mux::resolve_socket_path(None, Some(name), None)))
        .or_else(|| {
            env_socket
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from)
        })
}

#[cfg(test)]
mod write_text_tests {
    use super::write_text;

    struct FailWith(std::io::ErrorKind);

    impl std::io::Write for FailWith {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(self.0.into())
        }
    }

    #[test]
    fn a_full_disk_is_reported_and_a_closed_pipe_is_quiet() {
        let err = write_text(&mut FailWith(std::io::ErrorKind::StorageFull), "x\n").unwrap_err();
        assert!(err.starts_with("write error:"), "{err}");
        assert!(write_text(&mut FailWith(std::io::ErrorKind::BrokenPipe), "x\n").is_ok());
        let mut sink = Vec::new();
        assert!(write_text(&mut sink, "ok\n").is_ok());
        assert_eq!(sink, b"ok\n");
    }
}

#[cfg(all(test, feature = "attach"))]
mod attach_explicit_target_tests {
    use super::*;

    #[test]
    fn explicit_target_prefers_flag_then_name_then_env() {
        let flag = std::path::Path::new("/tmp/a.sock");
        assert_eq!(
            attach_explicit_target(
                Some(flag),
                Some("work"),
                Some(std::ffi::OsStr::new("/tmp/b.sock"))
            ),
            Some(flag.to_path_buf())
        );
        // A positional absolute path IS a path (card 01a1f5deb0: the chooser
        // used to join it under the named-socket convention instead). The
        // name-form arm needs a PLATFORM-absolute input: `is_absolute()`
        // demands a drive letter on Windows, where a bare `/tmp/x.sock` is
        // relative and resolves as a name (windows-latest CI, 2026-11-21).
        let expected = std::env::temp_dir().join("par-mux-explicit.sock");
        let absolute_str = expected.to_str().expect("temp dir is valid utf-8");
        assert_eq!(
            attach_explicit_target(
                None,
                Some(absolute_str),
                Some(std::ffi::OsStr::new("/tmp/b.sock"))
            ),
            Some(expected)
        );
        #[cfg(unix)]
        assert_eq!(
            attach_explicit_target(None, Some("/tmp/c.sock"), None),
            Some(std::path::PathBuf::from("/tmp/c.sock"))
        );
        assert_eq!(
            attach_explicit_target(None, None, Some(std::ffi::OsStr::new("/tmp/b.sock"))),
            Some(std::path::PathBuf::from("/tmp/b.sock"))
        );
        assert_eq!(attach_explicit_target(None, None, None), None);
    }

    #[test]
    fn resolve_socket_path_passes_absolute_names_through() {
        let expected = std::env::temp_dir().join("par-mux-explicit.sock");
        let absolute_str = expected.to_str().expect("temp dir is valid utf-8");
        let absolute = par_mux::mux::resolve_socket_path(None, Some(absolute_str), None);
        assert_eq!(absolute, expected);
        let named = par_mux::mux::resolve_socket_path(None, Some("feed"), None);
        assert!(named.ends_with("par-mux-feed.sock"));
    }
}

// The stand-ins below accept Unix-domain sockets, the transport the pane
// endpoints this probe tells apart are bound on.
#[cfg(all(test, unix))]
mod run_command_tests {
    use super::*;

    #[test]
    fn an_empty_reply_prints_nothing_and_lines_stay_newline_terminated() {
        assert_eq!(body_text(&[]), "");
        assert_eq!(body_text(&["a".to_string(), "b".to_string()]), "a\nb\n");
        assert_eq!(body_text(&[String::new()]), "\n", "a blank line is kept");
    }

    /// A daemon too busy to accept is there: `-c` and `status` give up at
    /// their budgets and say so, never "no daemon running".
    #[cfg(target_os = "linux")]
    #[test]
    fn a_daemon_that_does_not_accept_is_reported_busy_within_the_budget() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("full.sock");
        let _full = crate::daemon::full_backlog::listener(&path);
        // Off this thread, so an unbounded connect fails the test instead of
        // hanging it.
        let (answer, answered) = mpsc::channel();
        std::thread::spawn(move || {
            let command = command_output(&path, "list-panes", Some(TEST_BUDGET));
            let status = format!("{:?}", run_status_budgeted(&path, TEST_BUDGET));
            let _ = answer.send((command, status));
        });
        let (command, status) = answered
            .recv_timeout(std::time::Duration::from_secs(90))
            .expect("the connect ignored its budget");
        let (code, message) = command.expect_err("nothing answers");
        assert_eq!(code, 2, "{message}");
        assert!(
            message.contains("is there but did not take the connection"),
            "{message}"
        );
        assert!(message.contains("command not sent"), "{message}");
        assert!(!message.contains("no daemon running"), "{message}");
        assert_eq!(status, format!("{:?}", std::process::ExitCode::from(2)));
    }

    use interprocess::local_socket::traits::Listener as _;
    use par_mux::mux::ipc::{bind_local_listener, LocalStream};
    use std::io::{BufRead, BufReader, Write as _};
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::Duration;

    /// The reply budget the late-reply test drives: milliseconds, where
    /// production waits the ten-second default.
    const TEST_BUDGET: Duration = Duration::from_millis(400);

    /// How long the late-reply test keeps counting: past its stand-in's
    /// late answer, so a re-send arriving with that answer is still read.
    const NO_RESEND_GRACE: Duration = Duration::from_millis(1200);

    /// How long a test waits for `run_command` to return.
    const RETURN_BOUND: Duration = Duration::from_secs(10);

    const PRELUDE: &str = "refresh-client --no-pane-output";

    #[test]
    fn command_only_consumes_the_prelude_reply_then_sends_the_command_once() {
        let daemon = FakeDaemon::start("prelude", true, |_, _, mut reader| {
            let stream = reader.get_mut();
            write!(stream, "%begin 1 2 1\ncommand rejected\n%error 1 2 1\n").unwrap();
            stream.flush().unwrap();
        });
        assert_eq!(
            run_command(&daemon.path, "version"),
            std::process::ExitCode::from(1)
        );
        assert_eq!(daemon.lines(), [PRELUDE, "version"]);
    }

    #[test]
    fn command_only_stops_after_a_framed_prelude_rejection() {
        let (done, trailing) = mpsc::channel();
        let daemon = FakeDaemon::start("rejection", false, move |_, _, mut reader| {
            let stream = reader.get_mut();
            write!(stream, "%begin 1 1 1\nprelude rejected\n%error 1 1 1\n").unwrap();
            stream.flush().unwrap();
            let mut line = String::new();
            let _ = done.send(reader.read_line(&mut line));
        });
        assert_eq!(
            run_command(&daemon.path, "version"),
            std::process::ExitCode::from(1)
        );
        assert_eq!(trailing.recv_timeout(RETURN_BOUND).unwrap().unwrap(), 0);
        assert_eq!(daemon.lines(), [PRELUDE]);
    }

    /// A daemon stand-in on a fresh socket. Each connection is read on its
    /// own thread. Read lines are recorded, and the first connection can
    /// acknowledge the prelude before handing the next line to `answer`.
    /// Returning from `answer` drops the connection.
    struct FakeDaemon {
        _dir: tempfile::TempDir,
        path: PathBuf,
        lines: mpsc::Receiver<String>,
    }

    impl FakeDaemon {
        fn start(
            tag: &str,
            with_prelude: bool,
            answer: impl Fn(usize, &str, BufReader<LocalStream>) + Send + Sync + 'static,
        ) -> Self {
            let dir = tempfile::Builder::new()
                .prefix("par-mux-cmd-")
                .tempdir()
                .expect("create the stand-in's temp dir");
            let path = dir.path().join(tag);
            let listener = bind_local_listener(&path).expect("bind the stand-in's socket");
            let (tx, lines) = mpsc::channel();
            let answer = Arc::new(answer);
            std::thread::spawn(move || {
                for (index, stream) in std::iter::from_fn(|| listener.accept().ok()).enumerate() {
                    let tx = tx.clone();
                    let answer = Arc::clone(&answer);
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        if !reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                            return;
                        }
                        let _ = tx.send(line.trim_end().to_string());
                        if with_prelude && index == 0 && line.trim_end() == PRELUDE {
                            // The old daemon's no-op refresh-client still returns a framed success.
                            let stream = reader.get_mut();
                            if stream.write_all(b"%begin 1 1 1\n%end 1 1 1\n").is_err()
                                || stream.flush().is_err()
                            {
                                return;
                            }
                            line.clear();
                            if !reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                                return;
                            }
                            let _ = tx.send(line.trim_end().to_string());
                        }
                        answer(index, line.trim_end(), reader);
                    });
                }
            });
            Self {
                _dir: dir,
                path,
                lines,
            }
        }

        /// Every command line received so far.
        fn lines(&self) -> Vec<String> {
            self.lines.try_iter().collect()
        }
    }

    /// Answer like a control daemon: one `%begin`/`%end` reply block.
    fn reply_block(stream: &mut LocalStream, body: &str) {
        let _ = write!(stream, "%begin 1 1 1\n{body}\n%end 1 1 1\n");
        let _ = stream.flush();
    }

    /// Card 01a257fc96e2: one `par-mux -c new-window …` opened two worker
    /// windows. The daemon ran the command on the first send; on a loaded
    /// host its reply outlasted the client's budget, the hook-only
    /// re-probe re-sent the command, and the daemon ran it again.
    #[test]
    fn a_command_whose_reply_outlasts_its_budget_is_sent_once() {
        let daemon = FakeDaemon::start("lateanswer", true, move |_, _, mut reader| {
            // A loaded daemon: the command has run and its reply is late.
            std::thread::sleep(TEST_BUDGET * 2);
            reply_block(reader.get_mut(), "@9");
        });
        let command = "new-window -t $0 -- echo once";

        let code = run_command_budgeted(&daemon.path, command, Some(TEST_BUDGET));

        assert_eq!(
            code,
            std::process::ExitCode::from(2),
            "a reply past the budget fails the command"
        );
        std::thread::sleep(NO_RESEND_GRACE);
        let mut lines = daemon.lines();
        lines.retain(|line| line != LIVENESS_LINE);
        assert_eq!(
            lines,
            [PRELUDE, command],
            "the command reaches the daemon exactly once"
        );
    }

    /// A command that was not sent says whether the daemon is slow or
    /// silent: one stand-in answers the liveness line and never the prelude,
    /// the other answers nothing.
    #[test]
    fn an_unsent_command_names_a_slow_daemon_and_a_silent_one() {
        let hold = || std::thread::sleep(Duration::from_secs(30));
        let slow = FakeDaemon::start("slow", false, move |_, line, mut reader| {
            if line == LIVENESS_LINE {
                let _ = writeln!(reader.get_mut(), "{{\"error\":\"missing params\"}}");
            }
            hold();
        });
        let silent = FakeDaemon::start("mute", false, move |_, _, _reader| hold());

        for (daemon, ending) in [(&slow, ALIVE), (&silent, SILENT)] {
            let started = std::time::Instant::now();
            let (code, message) =
                command_output(&daemon.path, "list-panes", Some(TEST_BUDGET)).unwrap_err();
            assert_eq!(code, 2);
            assert!(
                message.ends_with(&format!("command not sent{ending}")),
                "{message}"
            );
            assert!(
                // timing: under the 10 s reply bound an added wait would take.
                started.elapsed() < Duration::from_secs(8),
                "the probe adds no wait"
            );
            assert_eq!(daemon.lines(), [PRELUDE, LIVENESS_LINE]);
        }
    }

    /// PM-047: `status` against a daemon that never answers waited the full
    /// reply budget once per section (51 s measured). One deadline bounds
    /// them all.
    #[test]
    fn status_against_an_unresponsive_daemon_returns_within_its_budget() {
        let daemon = FakeDaemon::start("silent", false, |_, _, stream| {
            // Hold the connection open and never answer.
            std::thread::sleep(Duration::from_secs(30));
            drop(stream);
        });
        // Long enough that one budget per section (20 s) cannot pass for one.
        let budget = std::time::Duration::from_secs(4);
        let started = std::time::Instant::now();

        let code = run_status_budgeted(&daemon.path, budget);

        assert_eq!(code, std::process::ExitCode::SUCCESS);
        assert!(
            // timing: one budget with room; per-section waits take five.
            started.elapsed() < budget * 3,
            "status waited {:?} for a {budget:?} budget",
            started.elapsed()
        );
    }

    /// A pane endpoint answers with one JSON line and closes; the message
    /// that names the condition is looked for by a probe, and the probe
    /// must not carry the user command at all.
    #[test]
    fn command_only_hook_endpoint_is_named_without_sending_the_command() {
        let daemon = FakeDaemon::start("hookonly", false, |_, _, mut reader| {
            let stream = reader.get_mut();
            let _ = writeln!(stream, "{{\"error\":\"hook-only endpoint\"}}");
            let _ = stream.flush();
        });

        let code = run_command(&daemon.path, "list-panes");

        assert_eq!(
            code,
            std::process::ExitCode::from(1),
            "the hook-only refusal takes the exit-1 path"
        );
        assert_eq!(daemon.lines(), [PRELUDE, "version"]);
    }

    /// The probe used to read until the peer closed. A control daemon
    /// answers and then keeps the connection open, so after any failed
    /// send the CLI stayed blocked on it.
    #[test]
    fn a_probe_against_a_control_daemon_returns() {
        let daemon = FakeDaemon::start("controlprobe", false, |index, _, mut reader| {
            if index == 0 {
                // The command's own connection: the daemon goes away
                // before it answers.
                return;
            }
            reply_block(reader.get_mut(), "par-mux 0.0.0");
            // A control daemon keeps serving the connection it answered.
            std::thread::sleep(Duration::from_secs(30));
        });
        let path = daemon.path.clone();
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(run_command(&path, "new-window -t $0"));
        });

        let code = finished
            .recv_timeout(RETURN_BOUND)
            .expect("run_command returns without waiting for the peer to close");

        assert_eq!(code, std::process::ExitCode::from(2));
        assert_eq!(
            daemon.lines(),
            [PRELUDE, "version"],
            "the failed prelude, then the read-only probe"
        );
    }

    /// A daemon that answers without naming its state dir is "unknown", not
    /// "the default": `--restart` must not stop it on a guess.
    #[test]
    fn a_reply_without_a_state_dir_is_an_error() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("mute.sock");
        let listener = bind_local_listener(&path).unwrap();
        let holder = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut stream), &mut line)
                .unwrap();
            stream
                .write_all(b"%begin 1 1 1\nunknown command\n%error 1 1 1\n")
                .unwrap();
        });
        assert!(daemon_state_dir(&path).is_err());
        holder.join().unwrap();
    }

    /// PM-029: the prelude probe classifies a peer that writes the
    /// reader-limit refusal (its write side closed) as Capacity, reading
    /// the line despite the failed version write.
    #[test]
    fn the_prelude_probe_names_the_capacity_refusal() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("cap.sock");
        let listener = bind_local_listener(&path).unwrap();
        let holder = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            writeln!(
                stream,
                "{{\"error\":\"daemon at max-active-readers (2); connection closed\"}}"
            )
            .unwrap();
        });
        match prelude_refusal(&path, Duration::from_secs(3)) {
            Some(PreludeRefusal::Capacity(line)) => {
                assert!(line.contains("max-active-readers (2)"), "{line}");
            }
            other => panic!("expected the capacity refusal, got {other:?}"),
        }
        holder.join().unwrap();
    }

    /// A peer that accepts and stays silent yields nothing within the
    /// budget — a control daemon that answered and holds the socket open
    /// must not hang the probe.
    #[test]
    fn the_prelude_probe_times_out_on_a_silent_peer() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("silent.sock");
        let listener = bind_local_listener(&path).unwrap();
        let (release, wait) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _stream = listener.accept().unwrap();
            let _ = wait.recv();
        });
        assert_eq!(
            prelude_refusal(&path, Duration::from_millis(300)),
            None,
            "silence is not a refusal"
        );
        release.send(()).unwrap();
        holder.join().unwrap();
    }
}

/// `--restart` forks right after asking for the state directory, and the fork
/// needs a single-threaded process.
#[cfg(all(test, unix))]
mod state_dir_thread_tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};

    #[test]
    fn asking_for_the_state_dir_leaves_no_reader_thread() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        let daemon = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(stream.try_clone().expect("clone"))
                .read_line(&mut line)
                .expect("command");
            stream
                .write_all(b"%begin 1 1 1\nstate-dir=/x\n%end 1 1 1\n")
                .expect("reply");
            stream
        });
        let answered = super::daemon_state_dir(&socket).expect("reply");
        assert_eq!(answered.as_deref(), Some("/x"));
        let mut peer = daemon.join().expect("daemon");
        // The reader thread holds the connection until it ends.
        peer.set_nonblocking(true).expect("nonblocking");
        let end = peer.read(&mut [0u8; 1]);
        assert!(matches!(end, Ok(0)), "still connected: {end:?}");
    }
}
