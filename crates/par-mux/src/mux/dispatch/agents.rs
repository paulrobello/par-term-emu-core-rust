//! Agent lifecycle handlers: agent-start, agent-prompt, agent-explain
//! (herdr `agent start` / `agent prompt --wait` / `agent explain`).
//!
//! The two blocking verbs park only the issuing connection's thread, the
//! `wait-output` discipline: agent state lives in pane metadata (hook
//! reports and scrape ticks write it without PTY output), so each poll
//! takes the tree lock briefly and no lock is held while sleeping or while
//! writing to the PTY.

use super::*;
use crate::mux::command::AGENT_START_DEFAULT_TIMEOUT_MS;
use crate::mux::scrape::{PaneSnapshot, ScrapeEngine};
use par_term_emu_core::pty_session::PtyInputHandle;
use par_term_emu_core::terminal::Terminal;
use parking_lot::RwLock;
use std::time::{Duration, Instant};

/// How often a blocked agent verb re-reads the pane's claim.
const AGENT_POLL: Duration = Duration::from_millis(100);

/// How long `agent-start` re-checks a pane whose foreground is not a shell
/// (herdr's `PANE_SHELL_READINESS_RETRY_TIMEOUT`).
const SHELL_READY_RETRY: Duration = Duration::from_secs(2);

/// How long after typing the command `agent-start` refuses a scrape `idle`
/// that only the idle fallback produced: a TUI still drawing its first
/// frame matches no rule either (herdr's `AGENT_START_SETTLE_DELAY`).
const START_SETTLE: Duration = Duration::from_secs(3);

/// Give the shell time to start the typed command before probing for a return.
const START_SHELL_PROBE: Duration = Duration::from_secs(1);

/// The gap between a prompt's text and its Enter, so a TUI that reads a
/// fast paste as typing commits the text before the submit key (herdr's
/// `AGENT_PROMPT_SUBMIT_DELAY`).
const PROMPT_SUBMIT_DELAY: Duration = Duration::from_millis(300);

/// The anti-stall window: a prompt that produces no `working` or `blocked`
/// state within this long is reported stalled instead of waited on
/// (herdr's `AGENT_PROMPT_EFFECT_TIMEOUT_MS`).
pub(super) const PROMPT_EFFECT_TIMEOUT: Duration = Duration::from_millis(5_000);

/// How `agent-prompt` hands `text` to the agent (card 01a192b57).
#[derive(Debug, Clone)]
pub(super) enum PromptDelivery {
    /// The default: a bracketed paste when the agent enabled it, then
    /// Enter, written into the pane PTY.
    Pty,
    /// Non-invasive: a par-mesh message to the pane agent's registration —
    /// the prompt arrives as an agent turn and the input box is never
    /// touched. `to` names the address explicitly; without it the address
    /// resolves from the pane cwd's project in the par-mesh registry.
    Mesh { to: Option<String> },
}

/// The states `agent-prompt -w` ends on when `-u` names none.
const DEFAULT_PROMPT_UNTIL: &[&str] = &["idle", "done", "blocked", "question"];

/// The agent group's router; `route_command` sends only this group's
/// variants here.
pub(super) fn route_agent_command(ctx: &Ctx<'_>, command: MuxCommand) -> Outcome {
    match command {
        MuxCommand::AgentStart {
            pane,
            kind,
            program,
            args,
            timeout_ms,
        } => cmd_agent_start(ctx, pane, &kind, program, &args, timeout_ms),
        MuxCommand::AgentPrompt {
            pane,
            text,
            wait,
            until,
            timeout_ms,
            mesh,
            mesh_to,
        } => cmd_agent_prompt(
            ctx,
            pane,
            &text,
            wait,
            &until,
            timeout_ms,
            if mesh {
                PromptDelivery::Mesh { to: mesh_to }
            } else {
                PromptDelivery::Pty
            },
        ),
        MuxCommand::AgentExplain { pane } => cmd_agent_explain(ctx, pane),
        MuxCommand::AdoptPane { pane, kind } => cmd_adopt_pane(ctx, pane, &kind),
        MuxCommand::ReportState {
            pane,
            agent,
            state,
            message,
        } => cmd_report_state(ctx, pane, agent, state, message),
        other => unreachable!("route_command sent {other:?} to the agent group"),
    }
}

/// The engine the daemon's scrape tick runs, or the bundled set.
fn engine_of(tree: &MuxTree) -> Arc<ScrapeEngine> {
    tree.scrape_engine
        .clone()
        .unwrap_or_else(ScrapeEngine::bundled)
}

/// Whether a claim's label names the requested kind: equal, or both keys
/// of one pattern set (`claude` / `claude-code`).
fn same_agent(engine: &ScrapeEngine, kind: &str, label: &str) -> bool {
    kind == label
        || matches!(
            (engine.set_for(kind), engine.set_for(label)),
            (Some(a), Some(b)) if a.origin() == b.origin()
        )
}

/// Whether a process name is an interactive shell (herdr's
/// `is_pane_shell_process_name`, with the login-shell `-` stripped).
fn is_shell_name(name: &str) -> bool {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(name)
        .trim_start_matches('-')
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "ksh"
            | "mksh"
            | "csh"
            | "tcsh"
            | "elvish"
            | "xonsh"
            | "nu"
            | "pwsh"
            | "powershell"
            | "cmd"
    )
}

/// One word quoted for the pane's shell. On Unix [`quote_for_shell`]; on
/// Windows (cmd/PowerShell) double quotes — `cmd_agent_start` refuses a
/// word carrying `"` there, since no escape is portable across both.
///
/// [`quote_for_shell`]: crate::mux::foreground::quote_for_shell
fn shell_word(word: &str) -> String {
    if !cfg!(windows) {
        return crate::mux::foreground::quote_for_shell(word);
    }
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("\"{word}\"")
    }
}

/// The checks every parked agent verb repeats between polls: daemon
/// shutdown and the issuing client hanging up. Returns the error message
/// when interrupted.
fn interrupted(ctx: &Ctx<'_>, verb: &str) -> Option<String> {
    if ctx.shutdown.is_some_and(ShutdownSignal::requested) {
        return Some(format!("{verb}: the daemon is shutting down"));
    }
    if ctx
        .client_id
        .is_some_and(|id| !ctx.clients.lock().iter().any(|(c, ..)| *c == id))
    {
        return Some(format!("{verb}: client disconnected"));
    }
    None
}

/// What a poll read about the pane's agent under one brief tree lock.
enum Observed {
    /// The pane is gone.
    Closed,
    /// The pane's process exited.
    Exited,
    /// The pane is live; its claim's label, state, source, and scrape rule
    /// (any may be absent), and its activity counter.
    Live {
        agent: Option<String>,
        state: Option<String>,
        source: Option<String>,
        rule: Option<String>,
        activity: u64,
    },
}

fn observe(tree: &Arc<Mutex<MuxTree>>, pane: PaneId) -> Observed {
    // ARC-005: scoped lock; the closure extent is the old guard's scope —
    // the owned snapshot still leaves the lock before the caller sleeps.
    crate::mux::tree::with_tree(tree, |guard| {
        let Some(target) = guard.pane(pane) else {
            return Observed::Closed;
        };
        if !target.is_running() || target.dead() {
            return Observed::Exited;
        }
        let get = |key: &str| target.metadata().get(key).cloned();
        Observed::Live {
            agent: get("agent"),
            state: get("agent_state"),
            source: get("agent_state_source"),
            rule: get("agent_state_rule"),
            activity: target.agent_activity,
        }
    })
}

/// `agent-start`: type the agent's command into a pane sitting at its
/// shell prompt, tag the pane's agent label so the scrape tier watches it,
/// and reply once a hook claim or a scrape rule reports the agent ready
/// (`idle` or `done`) under that label. A start that ends without
/// detection removes the tag again, unless something else claimed the
/// pane meanwhile.
pub(super) fn cmd_agent_start(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    kind: &str,
    program: Option<String>,
    args: &[String],
    timeout_ms: Option<u64>,
) -> Outcome {
    // The `[daemon.agent-append]` words for this kind ride along on every
    // start; each word is shell-quoted below, so a configured value can
    // never close the quoting and run shell syntax. `{name}` is the one
    // template var, expanded daemon-side below.
    let append_words: Vec<String> = ctx
        .config
        .map(|config| {
            let config = config.lock();
            config
                .agent_append
                .entry(kind)
                .split_whitespace()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if cfg!(windows)
        && std::iter::once(program.as_deref().unwrap_or(kind))
            .chain(args.iter().map(String::as_str))
            .chain(append_words.iter().map(String::as_str))
            .any(|word| word.contains('"'))
    {
        return Outcome::err(
            ctx,
            "agent-start: arguments must not contain '\"' on Windows",
        );
    }
    let timeout = Duration::from_millis(timeout_ms.unwrap_or(AGENT_START_DEFAULT_TIMEOUT_MS));
    let deadline = Instant::now() + timeout;
    let (pane, child_pid, input, pane_cwd, engine) = {
        let guard = ctx.tree.lock();
        let id = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        let Some(target) = guard.pane(id) else {
            return Outcome::err(ctx, &format!("no such pane: {id}"));
        };
        if !target.is_running() || target.dead() {
            return Outcome::err(ctx, &format!("agent-start: pane {id} has exited"));
        }
        if let Some(agent) = target.metadata().get("agent") {
            return Outcome::err(
                ctx,
                &format!("agent-start: pane {id} already hosts agent {agent}"),
            );
        }
        let input = match target.input_handle() {
            Ok(input) => input,
            Err(err) => return Outcome::err(ctx, &format!("agent-start: {err}")),
        };
        let pane_cwd = target.persistence_cwd();
        (id, target.child_pid(), input, pane_cwd, engine_of(&guard))
    };
    // Phase 1: the shell-readiness retry — the process table reads the
    // whole OS process list off the lock ([`wait_for_shell_prompt`]).
    // Failure exits before the tag goes on.
    if let Some(name) = wait_for_shell_prompt(child_pid, timeout) {
        return Outcome::err(
            ctx,
            &format!("agent-start: pane {pane} is not at a shell prompt (running {name})"),
        );
    }
    // Phase 2: tag under the lock, re-checking the pane did not change
    // hands. From here on every failure untags via [`fail`].
    if let Err(msg) = tag_pane(ctx.tree, pane, kind, program.as_deref(), args) {
        return Outcome::err(ctx, &msg);
    }
    // Phase 3: type the launch line (append words expanded, shell-quoted).
    let line = compose_launch_line(
        program.as_deref(),
        kind,
        args,
        &append_words,
        pane_cwd.as_deref(),
        pane,
    );
    if let Err(err) = input.write(line.as_bytes()) {
        return fail(ctx, pane, kind, format!("agent-start: {err}"));
    }
    // Phase 4: wait for a hook claim or scrape rule to report the agent
    // ready under the tag.
    let typed_at = Instant::now();
    await_detection(
        ctx,
        pane,
        kind,
        &engine,
        typed_at,
        deadline,
        timeout,
        child_pid,
        program.as_deref().unwrap_or(kind),
    )
}

/// Phase 1 of `agent-start`: whether the pane's foreground is an
/// interactive shell. The process table reads the whole OS process list:
/// off the lock. An unreadable table (Windows) cannot prove the pane busy.
/// A shell still initializing runs short-lived helpers, so a busy answer
/// is re-checked for up to SHELL_READY_RETRY (herdr's retry window).
/// Returns the blocking process's name when the pane never reached a
/// shell prompt.
fn wait_for_shell_prompt(child_pid: Option<u32>, timeout: Duration) -> Option<String> {
    let retry_until = Instant::now() + SHELL_READY_RETRY.min(timeout);
    loop {
        let foreground = child_pid.and_then(|pid| {
            crate::mux::foreground::ProcessTable::snapshot()
                .and_then(|table| table.foreground_command(pid))
        });
        let name = foreground.filter(|name| !is_shell_name(name))?;
        if Instant::now() >= retry_until {
            return Some(name);
        }
        std::thread::sleep(AGENT_POLL);
    }
}

/// Phase 2 of `agent-start`: write the `agent` tag plus the launch argv
/// the pane's resume is composed from, under one lock. Errors mean the
/// pane closed or changed hands between the shell check and here.
fn tag_pane(
    tree: &Arc<Mutex<MuxTree>>,
    pane: PaneId,
    kind: &str,
    program: Option<&str>,
    args: &[String],
) -> Result<(), String> {
    let mut guard = tree.lock();
    let Some(target) = guard.pane_mut(pane) else {
        return Err(format!("agent-start: pane {pane} closed"));
    };
    if let Some(agent) = target.metadata().get("agent") {
        return Err(format!(
            "agent-start: pane {pane} already hosts agent {agent}"
        ));
    }
    target.set_metadata("agent", kind);
    // The typed words survive the session: restore composes the pane's
    // resume from them (the launch arguments the agent was started with),
    // with the resume shape itself rebuilt from the persisted session.
    // The append words ride from config at restore time.
    if let Ok(json) = serde_json::to_string(
        &std::iter::once(program.unwrap_or(kind))
            .chain(args.iter().map(String::as_str))
            .collect::<Vec<_>>(),
    ) {
        target.set_metadata("agent_launch_argv", &json);
    }
    Ok(())
}

/// Phase 3 of `agent-start`: the shell command typed into the pane —
/// program, args, and the `[daemon.agent-append]` words with `{name}`
/// expanded to the pane cwd's basename (the shell's `$PWD` stem, what an
/// alias's `$(basename "$PWD")` sees; a pane with no readable cwd falls
/// back to its id, and any other `{token}` stays literal), each word
/// shell-quoted, terminated by the Enter that submits it.
fn compose_launch_line(
    program: Option<&str>,
    kind: &str,
    args: &[String],
    append_words: &[String],
    pane_cwd: Option<&std::path::Path>,
    pane: PaneId,
) -> String {
    let pane_name = pane_cwd
        .and_then(std::path::Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| pane.to_string());
    let append: Vec<String> = append_words
        .iter()
        .map(|word| word.replace("{name}", &pane_name))
        .collect();
    let mut line = std::iter::once(program.unwrap_or(kind))
        .chain(args.iter().map(String::as_str))
        .chain(append.iter().map(String::as_str))
        .map(shell_word)
        .collect::<Vec<_>>()
        .join(" ");
    line.push('\r');
    line
}

/// Phase 4 of `agent-start`: wait for detection and remove an undetected
/// launch's tag on failure.
#[allow(clippy::too_many_arguments)]
fn await_detection(
    ctx: &Ctx<'_>,
    pane: PaneId,
    kind: &str,
    engine: &ScrapeEngine,
    typed_at: Instant,
    deadline: Instant,
    timeout: Duration,
    child_pid: Option<u32>,
    program: &str,
) -> Outcome {
    let mut still_working = false;
    let mut settling = false;
    let mut next_shell_probe = typed_at + START_SHELL_PROBE;
    loop {
        match observe(ctx.tree, pane) {
            Observed::Closed => {
                return fail(ctx, pane, kind, format!("agent-start: pane {pane} closed"));
            }
            Observed::Exited => {
                return fail(
                    ctx,
                    pane,
                    kind,
                    format!("agent-start: pane {pane} exited before {kind} was detected"),
                );
            }
            Observed::Live {
                agent,
                state,
                source,
                rule,
                ..
            } => match (agent, state) {
                (None, _) => {
                    return fail(
                        ctx,
                        pane,
                        kind,
                        format!("agent-start: {kind} released pane {pane} during startup"),
                    );
                }
                (Some(agent), _) if !same_agent(engine, kind, &agent) => {
                    return fail(
                        ctx,
                        pane,
                        kind,
                        format!("agent-start: expected {kind}, detected {agent} on {pane}"),
                    );
                }
                (Some(_), Some(state)) if matches!(state.as_str(), "blocked" | "question") => {
                    return fail(
                        ctx,
                        pane,
                        kind,
                        format!(
                            "agent-start: {kind} on {pane} is blocked during startup and is not ready for prompts"
                        ),
                    );
                }
                // herdr parity: `working` is startup still running (a
                // spinner), not readiness — replying then would let the
                // next `agent-prompt -w` mistake startup's end for its turn.
                (Some(_), Some(state)) if state == "working" => still_working = true,
                (Some(_), Some(_))
                    if source.as_deref() == Some("scrape")
                        && rule.as_deref() == Some(crate::mux::scrape::IDLE_FALLBACK_RULE)
                        && typed_at.elapsed() < START_SETTLE =>
                {
                    settling = true;
                }
                (Some(agent), Some(state)) => {
                    let source = source.unwrap_or_else(|| "hook".to_string());
                    return Outcome::ok(ctx, &format!("{pane} {agent} {state} {source}"));
                }
                (Some(_), None) => {
                    let now = Instant::now();
                    if now >= next_shell_probe && now < deadline {
                        next_shell_probe = now + START_SHELL_PROBE;
                        let returned = child_pid.is_some_and(|root| {
                            crate::mux::foreground::ProcessTable::snapshot()
                                .and_then(|table| table.foreground_process(root))
                                .is_some_and(|(pid, name)| pid == root && is_shell_name(&name))
                        });
                        if returned && untag_undetected(ctx.tree, pane, kind) {
                            return Outcome::err(
                                ctx,
                                &format!(
                                    "agent-start: pane {pane} returned to its shell before {program:?} was detected; check the command and pane output"
                                ),
                            );
                        }
                    }
                }
            },
        }
        if Instant::now() >= deadline {
            let still = if still_working {
                " (still working)"
            } else if settling {
                " (still settling)"
            } else {
                ""
            };
            return fail(
                ctx,
                pane,
                kind,
                format!(
                    "agent-start: timed out after {}ms waiting for {kind} on {pane}{still}",
                    timeout.as_millis()
                ),
            );
        }
        if let Some(msg) = interrupted(ctx, "agent-start") {
            return fail(ctx, pane, kind, msg);
        }
        std::thread::sleep(AGENT_POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// The tagged pane's failure path: remove the `agent` tag `agent-start`
/// wrote when no hook or scrape ever claimed the pane under it (a no-op
/// when something else already claimed it), then reply with `msg`. One
/// cleanup path so a new exit cannot forget the untag.
fn fail(ctx: &Ctx<'_>, pane: PaneId, kind: &str, msg: String) -> Outcome {
    untag_undetected(ctx.tree, pane, kind);
    Outcome::err(ctx, &msg)
}

/// Remove the `agent` tag `agent-start` wrote when no hook or scrape ever
/// claimed the pane under it, so a failed start does not linger in the
/// persisted label set.
fn untag_undetected(tree: &Arc<Mutex<MuxTree>>, pane: PaneId, kind: &str) -> bool {
    let mut guard = tree.lock();
    if let Some(target) = guard.pane_mut(pane) {
        let metadata = target.metadata();
        if metadata.get("agent").map(String::as_str) == Some(kind)
            && !metadata.contains_key("agent_state")
            && !metadata.contains_key("agent_seq")
        {
            crate::mux::hooks::clear_agent_claim(target);
            target.clear_metadata(&["agent_launch_argv"]);
            return true;
        }
    }
    false
}

/// `agent-prompt`: submit `text` to the pane's agent, and with `-w` block
/// until the agent reaches an `until` state. The default delivery writes a
/// bracketed paste (when the agent enabled it) plus Enter to the pane PTY;
/// `--mesh` hands the same text to the par-mesh CLI as a message for the
/// pane agent's mesh address instead — the prompt arrives as an agent turn
/// and the input box is never touched, so a human typing there cannot
/// collide (card 01a192b57). The anti-stall
/// gate requires evidence the prompt landed: recorded activity, an agent
/// already working, or a fresh scrape verdict from changed terminal output.
/// With no evidence within [`PROMPT_EFFECT_TIMEOUT`], the prompt is
/// reported stalled instead of being mistaken for a finished turn.
pub(super) fn cmd_agent_prompt(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    text: &str,
    wait: bool,
    until: &[String],
    timeout_ms: Option<u64>,
    delivery: PromptDelivery,
) -> Outcome {
    let started = Instant::now();
    let deadline = timeout_ms.and_then(|ms| started.checked_add(Duration::from_millis(ms)));
    let (mesh, mesh_to) = match delivery {
        PromptDelivery::Pty => (false, None),
        PromptDelivery::Mesh { to } => (true, to),
    };
    // Phase 1: read the pane's prompt state under one tree lock.
    let target = match resolve_prompt_pane(ctx, pane, mesh, wait) {
        Ok(target) => target,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    let PromptTarget {
        pane,
        agent,
        prior_state,
        activity,
        project,
        input,
        paste,
        focus,
        mut scrape,
    } = target;
    // Phase 2: deliver — the par-mesh CLI for --mesh, otherwise the PTY
    // paste/Enter write.
    let delivery = if mesh {
        mesh_deliver(&mesh_bin(), &agent, &project, mesh_to.as_deref(), text)
    } else {
        let Some(input) = input else {
            return Outcome::err(ctx, "agent-prompt: internal: no PTY input for PTY delivery");
        };
        pty_deliver(&input, paste, &focus, text, scrape.as_mut())
    };
    if let Err(err) = delivery {
        return Outcome::err(ctx, &format!("agent-prompt: {err}"));
    }
    // Phase 3: with -w, park until the agent reaches an `until` state.
    if !wait {
        return Outcome::ok(ctx, "");
    }
    let until: Vec<&str> = if until.is_empty() {
        DEFAULT_PROMPT_UNTIL.to_vec()
    } else {
        until.iter().map(String::as_str).collect()
    };
    await_prompt_state(
        ctx,
        pane,
        &agent,
        prior_state.as_deref(),
        activity,
        &until,
        deadline,
        started,
        timeout_ms,
        scrape,
    )
}

/// What `agent-prompt` reads about the pane under one tree lock before
/// delivering (`resolve_prompt_pane`).
struct PromptTarget {
    pane: PaneId,
    agent: String,
    prior_state: Option<String>,
    activity: u64,
    project: Option<String>,
    /// Only for the default PTY delivery; mesh delivery never touches the
    /// PTY.
    input: Option<PtyInputHandle>,
    paste: bool,
    focus: Vec<u8>,
    scrape: Option<PromptScrape>,
}

/// Phase 1 of `agent-prompt`: the pane's prompt state under one tree
/// lock — the agent claim, its prior state (a blocked or asking agent
/// refuses the prompt), the baseline activity counter the wait gate
/// compares against, the mesh project, and for PTY delivery the input
/// handle plus the pane's paste mode and focus report.
fn resolve_prompt_pane(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    mesh: bool,
    wait: bool,
) -> Result<PromptTarget, String> {
    let guard = ctx.tree.lock();
    let id = match guard.resolve_pane_target(pane) {
        Ok(id) => id,
        Err(err) => return Err(err.to_string()),
    };
    let Some(target) = guard.pane(id) else {
        return Err(format!("agent-prompt: no such pane: {id}"));
    };
    if !target.is_running() || target.dead() {
        return Err(format!("agent-prompt: pane {id} has exited"));
    }
    let metadata = target.metadata();
    let Some(agent) = metadata.get("agent").cloned() else {
        return Err(format!("agent-prompt: pane {id} has no agent"));
    };
    let state = metadata.get("agent_state").cloned();
    match state.as_deref() {
        Some("blocked") => {
            return Err(format!(
                "agent-prompt: {agent} on {id} is blocked and requires interactive input"
            ));
        }
        Some("question") => {
            return Err(format!(
                "agent-prompt: {agent} on {id} is asking a question and requires interactive input"
            ));
        }
        _ => {}
    }
    let project = target
        .persistence_cwd()
        .and_then(|cwd| cwd.file_name().map(|n| n.to_string_lossy().into_owned()));
    let input = if mesh {
        None
    } else {
        Some(match target.input_handle() {
            Ok(input) => input,
            Err(err) => return Err(format!("agent-prompt: {err}")),
        })
    };
    let (paste, focus) = if mesh {
        (false, Vec::new())
    } else {
        let terminal = target.terminal();
        let term = terminal.read();
        // Copilot ignores a synthetic Enter after a focus loss until it
        // sees focus gained (herdr's submit quirk).
        let focus = if agent == "copilot" {
            term.report_focus_in()
        } else {
            Vec::new()
        };
        (term.bracketed_paste(), focus)
    };
    let scrape = if wait
        && !matches!(
            metadata.get("agent_state_source").map(String::as_str),
            Some("hook" | "self")
        ) {
        let engine = engine_of(&guard);
        engine
            .set_for(&agent)
            .is_some()
            .then(|| PromptScrape::new(target, engine))
    } else {
        None
    };
    Ok(PromptTarget {
        pane: id,
        agent,
        prior_state: state,
        activity: target.agent_activity,
        project,
        input,
        paste,
        focus,
        scrape,
    })
}

/// The waiter can see a completed turn before the heartbeat ever sees it
/// working. Classify a changed screen locally, without changing claim authority.
struct PromptScrape {
    terminal: Arc<RwLock<Terminal>>,
    engine: Arc<ScrapeEngine>,
    child_pid: Option<u32>,
    generation: u64,
    snapshot: PaneSnapshot,
    /// Outer None means no evidence since submission, inner None means unknown.
    state: Option<Option<String>>,
}

impl PromptScrape {
    fn new(pane: &crate::mux::pane::MuxPane, engine: Arc<ScrapeEngine>) -> Self {
        let terminal = pane.terminal();
        let (generation, snapshot) = Self::sample(&terminal.read());
        Self {
            terminal,
            engine,
            child_pid: pane.child_pid(),
            generation,
            snapshot,
            state: None,
        }
    }

    fn sample(term: &Terminal) -> (u64, PaneSnapshot) {
        (
            term.damage_generation(),
            PaneSnapshot {
                title: term.title().to_string(),
                screen: term.content(),
            },
        )
    }

    fn before_submit(&mut self) {
        (self.generation, self.snapshot) = Self::sample(&self.terminal.read());
    }

    fn classify(&mut self, agent: &str) -> Option<Option<&str>> {
        let set = self.engine.set_for(agent)?;
        let term = self.terminal.read();
        if term.damage_generation() != self.generation || term.title() != self.snapshot.title {
            let (generation, snapshot) = Self::sample(&term);
            drop(term);
            self.generation = generation;
            if snapshot.title != self.snapshot.title || snapshot.screen != self.snapshot.screen {
                let state = set.explain(&snapshot).0.map(|rule| rule.state).or_else(|| {
                    if !set.idle_fallback() {
                        return None;
                    }
                    let table = crate::mux::foreground::ProcessTable::snapshot();
                    set.fallback(agent, self.child_pid, table.as_ref())
                        .map(|(state, _)| state)
                });
                self.state = Some(state.map(str::to_string));
                self.snapshot = snapshot;
            }
        }
        self.state.as_ref().map(|state| state.as_deref())
    }
}

/// The bytes of an `agent-prompt` paste: `focus`, then `text`, framed when
/// `paste` is set.
fn prompt_body(paste: bool, focus: &[u8], text: &str) -> Vec<u8> {
    let mut body = focus.to_vec();
    if paste {
        // The paste end marker inside the text would end the paste early
        // and let the rest arrive as typed keys.
        body.extend_from_slice(b"\x1b[200~");
        body.extend_from_slice(&par_term_emu_core::terminal::Terminal::strip_paste_end(
            text.as_bytes(),
        ));
        body.extend_from_slice(b"\x1b[201~");
    } else {
        body.extend_from_slice(text.as_bytes());
    }
    body
}

/// Phase 2 of `agent-prompt`, PTY delivery: a bracketed paste (when the
/// agent enabled it) with the end marker stripped from the text, then the
/// Enter that submits it after [`PROMPT_SUBMIT_DELAY`].
fn pty_deliver(
    input: &PtyInputHandle,
    paste: bool,
    focus: &[u8],
    text: &str,
    scrape: Option<&mut PromptScrape>,
) -> Result<(), String> {
    let body = prompt_body(paste, focus, text);
    input
        .write(&body)
        .and_then(|()| {
            std::thread::sleep(PROMPT_SUBMIT_DELAY);
            if let Some(scrape) = scrape {
                scrape.before_submit();
            }
            input.write(b"\r")
        })
        .map_err(|err| err.to_string())
}

/// Phase 3 of `agent-prompt`: wait for an `until` state after the prompt
/// has shown an effect, never on the idle state left by the previous turn.
#[allow(clippy::too_many_arguments)]
fn await_prompt_state(
    ctx: &Ctx<'_>,
    pane: PaneId,
    agent: &str,
    prior_state: Option<&str>,
    activity: u64,
    until: &[&str],
    deadline: Option<Instant>,
    started: Instant,
    timeout_ms: Option<u64>,
    mut scrape: Option<PromptScrape>,
) -> Outcome {
    let mut scraped_active = false;
    // The gate: a working agent already proves the prompt has a turn to
    // join; otherwise wait for a fresh entry into working/blocked.
    let mut gated = prior_state == Some("working");
    let gate_deadline = started + PROMPT_EFFECT_TIMEOUT;
    loop {
        let (mut state, mut source, now_activity) = match observe(ctx.tree, pane) {
            Observed::Closed => {
                return Outcome::err(ctx, &format!("agent-prompt: pane {pane} closed"));
            }
            Observed::Exited => {
                return Outcome::err(
                    ctx,
                    &format!("agent-prompt: pane {pane} exited while waiting"),
                );
            }
            Observed::Live {
                agent: current,
                state,
                source,
                activity: now,
                ..
            } => {
                if current.as_deref() != Some(agent) {
                    return Outcome::err(
                        ctx,
                        &format!("agent-prompt: {agent} is no longer running in pane {pane}"),
                    );
                }
                (state, source, now)
            }
        };
        gated |= now_activity != activity;
        let fresh = if matches!(source.as_deref(), Some("hook" | "self")) {
            None
        } else {
            scrape.as_mut().and_then(|probe| probe.classify(agent))
        };
        if let Some(fresh) = fresh {
            // Fresh output is not itself a completed turn. Use only the
            // classification of that output, never the pre-tick idle state.
            if let Some(fresh) = fresh {
                gated = true;
                scraped_active |= matches!(fresh, "working" | "blocked" | "question");
                let prior = if scraped_active {
                    Some("working")
                } else {
                    state.as_deref()
                };
                let in_view = matches!(fresh, "idle" | "done")
                    && crate::mux::tree::with_tree(ctx.tree, |tree| {
                        crate::mux::hooks::pane_in_view(tree, pane)
                    });
                state = Some(crate::mux::hooks::derive_state(prior, fresh, in_view).to_string());
                source = Some("scrape".to_string());
            } else {
                state = None;
            }
        }
        let now = Instant::now();
        if gated {
            if let Some(state) = state.as_deref().filter(|state| until.contains(state)) {
                let source = source.as_deref().unwrap_or("hook");
                return Outcome::ok(ctx, &format!("{pane} {agent} {state} {source}"));
            }
        } else if now >= gate_deadline && deadline.is_none_or(|d| d > gate_deadline) {
            return Outcome::err(
                ctx,
                &format!(
                    "agent-prompt: stalled: no working, blocked, or question state on {pane} within {}ms of the prompt; current state is {}",
                    PROMPT_EFFECT_TIMEOUT.as_millis(),
                    state.as_deref().unwrap_or("unknown")
                ),
            );
        }
        if deadline.is_some_and(|d| now >= d) {
            return Outcome::err(
                ctx,
                &format!(
                    "agent-prompt: timed out after {}ms on {pane}; current state is {}",
                    timeout_ms.unwrap_or_default(),
                    state.as_deref().unwrap_or("unknown")
                ),
            );
        }
        if let Some(msg) = interrupted(ctx, "agent-prompt") {
            return Outcome::err(ctx, &msg);
        }
        let park = deadline.map_or(AGENT_POLL, |d| {
            AGENT_POLL.min(d.saturating_duration_since(now))
        });
        std::thread::sleep(park);
    }
}

/// The par-mesh CLI used by `agent-prompt --mesh`: `PAR_MUX_MESH_BIN` for
/// tests and nonstandard installs, then the bun link (`~/.bun/bin/par-mesh`
/// — the launchd daemon's PATH carries homebrew but not `~/.bun/bin`),
/// then PATH.
fn mesh_bin() -> String {
    #[cfg(test)]
    if let Some(bin) = test_mesh_bin_override() {
        return bin;
    }
    if let Ok(bin) = std::env::var("PAR_MUX_MESH_BIN") {
        if !bin.is_empty() {
            return bin;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let linked = std::path::Path::new(&home).join(".bun/bin/par-mesh");
        if linked.is_file() {
            return linked.to_string_lossy().into_owned();
        }
    }
    "par-mesh".to_string()
}

/// Tests inject the fake CLI here instead of mutating process env (QA-196:
/// process env is shared by parallel tests). Compiled only for tests.
#[cfg(test)]
fn test_mesh_bin_override() -> Option<String> {
    test_mesh_bin_state().lock().clone()
}

#[cfg(test)]
fn test_mesh_bin_state() -> &'static parking_lot::Mutex<Option<String>> {
    static OVERRIDE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
    &OVERRIDE
}

/// Pick the pane agent's mesh address out of `par-mesh list` output: a
/// registry line's first field is `name@host:project` and its `project=`
/// field scopes the registry. Zero matches refuses (naming the `--to`
/// escape hatch); several matches refuse listing them, since delivering to
/// the wrong agent is worse than delivering to none.
fn resolve_mesh_addr(list_output: &str, project: &str) -> Result<String, String> {
    let mut matches: Vec<String> = Vec::new();
    for line in list_output.lines() {
        let mut fields = line.split_whitespace();
        let Some(addr) = fields.next() else {
            continue;
        };
        let Some(proj) = fields.find_map(|f| f.strip_prefix("project=")) else {
            continue;
        };
        if proj == project && !matches.iter().any(|m| m == addr) {
            matches.push(addr.to_string());
        }
    }
    match matches.as_slice() {
        [] => Err(format!(
            "no par-mesh agent registered for project {project:?} (pass --to name@host:project to name one)"
        )),
        [one] => Ok(one.clone()),
        many => Err(format!(
            "several par-mesh agents registered for project {project:?}: {}; pass --to name@host:project to name one",
            many.join(", ")
        )),
    }
}

/// Deliver `text` as a par-mesh message: resolve the address unless
/// `mesh_to` names one, then run `par-mesh send` to completion (send is
/// fire-and-forget unless the caller passes --wait upstream of the daemon).
/// `bin` is injected so tests never mutate process env (QA-196).
fn mesh_deliver(
    bin: &str,
    agent: &str,
    project: &Option<String>,
    mesh_to: Option<&str>,
    text: &str,
) -> Result<(), String> {
    let addr = match mesh_to {
        Some(addr) => addr.to_string(),
        None => {
            let Some(project) = project.as_deref() else {
                return Err(format!(
                    "{agent} on this pane has no cwd to scope a project from; pass --to name@host:project"
                ));
            };
            let list = crate::mux::subprocess::output(
                std::process::Command::new(bin)
                    .arg("list")
                    .stdin(std::process::Stdio::null()),
            )
            .map_err(|err| format!("par-mesh list failed: {err}"))?;
            if !list.status.success() {
                return Err(format!(
                    "par-mesh list failed: {}",
                    String::from_utf8_lossy(&list.stderr).trim()
                ));
            }
            resolve_mesh_addr(&String::from_utf8_lossy(&list.stdout), project)?
        }
    };
    let sent = crate::mux::subprocess::output(
        std::process::Command::new(bin)
            .args(["send", &addr, text])
            .stdin(std::process::Stdio::null()),
    )
    .map_err(|err| format!("par-mesh send to {addr} failed: {err}"))?;
    if !sent.status.success() {
        return Err(format!(
            "par-mesh send to {addr} failed: {}",
            String::from_utf8_lossy(&sent.stderr).trim()
        ));
    }
    Ok(())
}

/// `agent-explain`: how the pane's agent state is detected — `key value`
/// lines naming the stored state and its source (`hook` claim, `scrape`
/// rule, or `none`), the claim's reporting script for a hook, and for the
/// scrape tier the rule matching the live screen now with its pattern
/// file. A hook-authoritative pane is never scraped, which the reply says.
pub(super) fn cmd_agent_explain(ctx: &Ctx<'_>, pane: Target<PaneId>) -> Outcome {
    let (pane, metadata, snapshot, engine) = {
        let guard = ctx.tree.lock();
        let id = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        let Some(target) = guard.pane(id) else {
            return Outcome::err(ctx, &format!("no such pane: {id}"));
        };
        let terminal = target.terminal();
        let snapshot = {
            let term = terminal.read();
            PaneSnapshot {
                title: term.title().to_string(),
                screen: term.content(),
            }
        };
        (id, target.metadata().clone(), snapshot, engine_of(&guard))
    };
    let Some(agent) = metadata.get("agent") else {
        return Outcome::err(
            ctx,
            &format!("agent-explain: pane {pane} has no agent label"),
        );
    };
    let get = |key: &str| metadata.get(key).map(String::as_str);
    let source = get("agent_state_source").unwrap_or(if get("agent_state").is_some() {
        "hook"
    } else {
        "none"
    });
    let mut lines = vec![
        format!("pane {pane}"),
        format!("agent {agent}"),
        format!("state {}", get("agent_state").unwrap_or("unknown")),
        format!("source {source}"),
    ];
    if let Some(reporter) = get("agent_source") {
        lines.push(format!("hook-source {reporter}"));
    }
    if let Some(seq) = get("agent_seq") {
        lines.push(format!("hook-seq {seq}"));
    }
    // A hook pane's state can carry the screen override's evidence
    // (`hook+scrape:<rule>`, scrape/tick.rs): the roster source stays
    // `hook`, so the rule line is the only place the override shows.
    let screen_override = get("agent_state_rule").filter(|rule| rule.starts_with("hook+scrape:"));
    if source == "scrape" || screen_override.is_some() {
        if let Some(rule) = get("agent_state_rule") {
            lines.push(format!("rule {rule}"));
        }
    }
    match engine.set_for(agent) {
        None => lines.push("patterns none".to_string()),
        Some(set) => {
            lines.push(format!("patterns {}", set.origin()));
            lines.push(format!("patterns-version {}", set.version()));
            if source == "hook" {
                lines.push(match screen_override {
                    Some(_) => "scrape skipped hook-authoritative, bounded screen override applied"
                        .to_string(),
                    None => "scrape skipped hook-authoritative".to_string(),
                });
            } else {
                let (matched, rules) = set.explain(&snapshot);
                lines.push(format!("rules-evaluated {rules}"));
                match matched {
                    Some(rule) => lines.push(format!(
                        "live-rule {} state={} priority={} region={}",
                        rule.id, rule.state, rule.priority, rule.region
                    )),
                    None => lines.push("live-rule none".to_string()),
                }
            }
        }
    }
    Outcome::ok(ctx, &lines.join("\n"))
}

/// `adopt-pane -t %N <kind>`: label a pane the user launched an agent in
/// by hand — the `agent` tag `agent-start` writes, minus the launch. The
/// pane keeps its process; the scrape tier gains it, exactly like a
/// TUI-started pane, and the roster shows the row. The classification
/// runs once, now — the reply carries the state the tick would take up to
/// its cadence to find — and the `%agent-state-changed` broadcast rides
/// with the reply so attached clients re-read the roster at once.
pub(super) fn cmd_adopt_pane(ctx: &Ctx<'_>, pane: Target<PaneId>, kind: &str) -> Outcome {
    let engine = {
        let guard = ctx.tree.lock();
        engine_of(&guard)
    };
    if engine.set_for(kind).is_none() {
        return Outcome::err(
            ctx,
            &format!(
                "adopt-pane: no scrape patterns for {kind:?} — an adopted pane is visible only through the scrape tier's rules"
            ),
        );
    }
    // The process table reads the whole OS process list: off the lock,
    // the order the scrape tick keeps.
    let table = crate::mux::foreground::ProcessTable::snapshot();
    let (id, ws, state) = {
        let mut guard = ctx.tree.lock();
        let id = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        let Some(target) = guard.pane(id) else {
            return Outcome::err(ctx, &format!("no such pane: {id}"));
        };
        if !target.is_running() || target.dead() {
            return Outcome::err(ctx, &format!("adopt-pane: pane {id} has exited"));
        }
        if let Some(agent) = target.metadata().get("agent") {
            return Outcome::err(
                ctx,
                &format!("adopt-pane: pane {id} already hosts agent {agent}"),
            );
        }
        // The tick's borrow order: viewed/workspace reads before pane_mut.
        let in_view = crate::mux::hooks::pane_in_view(&guard, id);
        let ws = guard
            .workspace_of_pane(id)
            .map(|w| w.to_string())
            .unwrap_or_default();
        let target = guard.pane_mut(id).expect("pane checked alive above");
        target.set_metadata("agent", kind);
        let prior = target.metadata().get("agent_state").map(String::as_str);
        let classified = crate::mux::scrape::evaluate_pane(target, kind, &engine, table.as_ref())
            .map(|(state, rule)| {
                let state = crate::mux::hooks::derive_state(prior, &state, in_view);
                (state.to_string(), rule)
            });
        match classified {
            Some((state, rule)) => {
                target.set_metadata("agent_state", &state);
                target.set_metadata("agent_state_source", "scrape");
                target.set_metadata("agent_state_rule", &rule);
                (id, ws, Some(state))
            }
            None => (id, ws, None),
        }
    };
    match state {
        Some(state) => Outcome::ok(ctx, &format!("{id} {kind} {state} scrape")).notifying(
            TmuxNotification::AgentStateChanged {
                pane_id: id.to_string(),
                agent: kind.to_string(),
                state,
                source: "scrape".to_string(),
                ws,
                msg: String::new(),
            },
        ),
        None => Outcome::ok(ctx, &format!("{id} {kind} unknown none")),
    }
}

/// `report-state -t %N [-a agent] [-s state] [-m message]`: the pane's own
/// agent-state report — the control-verb spelling of the hook
/// `pane.report_agent`. The write goes through
/// [`crate::mux::hooks::handle_self_state_report`], so validation,
/// derive-state, the per-source staleness rule, the activity stamp, and
/// the `%agent-state-changed` broadcast are the hook path's by
/// construction; only the provenance differs (`self` in the roster's
/// source column, and the scrape tier skips the state exactly as it skips
/// a hook's). `-s` omitted reports idle — the roster's resting state, and
/// the same derive-state path a hook's idle takes — so a pane parks a
/// `working` with `-s working -m '…'` while harness-tracked background
/// work runs and clears it with the bare form when the work drains; the
/// next hook report re-takes the state (its source wins back the column).
pub(super) fn cmd_report_state(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    agent: Option<String>,
    state: Option<String>,
    message: Option<String>,
) -> Outcome {
    let pane_id = match ctx.tree.lock().resolve_pane_target(pane) {
        Ok(id) => id,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    // The roster label: the explicit `-a`, else the claim the pane already
    // carries. A pane with neither has nothing to report under.
    let agent = match agent {
        Some(agent) => agent,
        None => match ctx.tree.lock().pane(pane_id).and_then(|p| p.agent_claim()) {
            Some(claim) => claim.agent,
            None => {
                return Outcome::err(
                    ctx,
                    &format!("report-state: pane {pane_id} carries no agent label; pass -a"),
                )
            }
        },
    };
    // The clear form: idle through the same report path (see the handler
    // doc). The state set was validated at parse; the report path
    // re-validates.
    let clearing = state.is_none();
    let state = state.unwrap_or_else(|| "idle".to_string());
    let mut params = serde_json::json!({
        "pane_id": pane_id.to_string(),
        "agent": agent,
        "state": state,
    });
    if let Some(message) = message {
        params["message"] = serde_json::json!(message);
    }
    match crate::mux::hooks::handle_self_state_report(params, ctx.tree) {
        Ok(mut notification) => {
            // The bare clear ends the park: a pane no hook ever reported on
            // goes back to the scrape tier, which tracks the agent from the
            // screen again (a `self` claim is never scraped, so without
            // this the row froze at the clear's state for good).
            let source = if clearing && release_to_scrape(ctx.tree, pane_id) {
                if let Some(TmuxNotification::AgentStateChanged { source, .. }) =
                    notification.as_mut()
                {
                    *source = "scrape".to_string();
                }
                "scrape"
            } else {
                "self"
            };
            // The reply mirrors the roster row shape, source included, so a
            // scripting agent reads back what the roster now shows.
            let body = ctx
                .tree
                .lock()
                .pane(pane_id)
                .and_then(|p| p.agent_claim())
                .map(|claim| {
                    format!(
                        "{} {} {} {source}",
                        pane_id,
                        claim.agent,
                        claim.state.as_deref().unwrap_or("unknown")
                    )
                })
                .unwrap_or_default();
            let outcome = Outcome::ok(ctx, &body);
            match notification {
                Some(notification) => outcome.notifying(notification),
                None => outcome,
            }
        }
        Err(message) => Outcome::err(ctx, &message),
    }
}

/// Hand a cleared `self` claim back to the scrape tier when no hook has
/// reported on the pane since the claim began (the per-source sequence
/// buckets hold only the verb's own `self` stamp). A pane any hook has
/// reported on keeps `self` authority: the hook's next report re-takes the
/// state, as documented. The buckets are volatile, so after a daemon
/// restart a hook-tracked pane reads as hookless until its next report.
fn release_to_scrape(tree: &Arc<Mutex<MuxTree>>, pane: PaneId) -> bool {
    let mut guard = tree.lock();
    let Some(target) = guard.pane_mut(pane) else {
        return false;
    };
    if target.seq_by_source.keys().any(|source| source != "self") {
        return false;
    }
    target.set_metadata("agent_state_source", "scrape");
    true
}

#[cfg(all(test, unix))]
#[path = "agents_tests.rs"]
mod tests;
