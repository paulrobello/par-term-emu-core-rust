//! Per-agent resume invocations (Phase 6, task 6.2 — `par-mux.md` D6.2).
//!
//! The resume invocation is NOT persisted: a stored argv would freeze a
//! vendor's CLI shape into a state file that newer par-mux code later
//! restores. The facts (agent + session ref) persist; the invocation is
//! rebuilt at restore time from this table, which ships with the binary and
//! is therefore always as current as the running code.
//!
//! Order at restore time: when the pane's launch is the agent itself and can
//! be read, [`compose_restore_argv`] keeps the launch arguments and appends
//! the resume shape (the table's, or the hook-reported argv's tail for an
//! agent outside the table). Otherwise [`resume_invocation`] answers: the
//! agent's own reported invocation
//! ([`PersistAgentSession::resume_argv`], a JSON argv string stored by the
//! hook endpoint, contract settled by card
//! 01a0c766bc567c30bc429c4e380554d3) verbatim, else the table.
//!
//! The table entries are cross-checked against herdr's `plan()`
//! (`~/Repos/herdr/src/agent_resume.rs:136`), a reference implementation to
//! check against rather than derive from:
//!
//! | agent | invocation | ref kinds |
//! |---|---|---|
//! | claude | `claude --resume <id>` | id |
//! | codex | `codex resume <id>` — a subcommand, not a flag | id |
//! | grok | `grok --resume <id>` | id |
//! | muse | `muse resume <id>`, or `muse resume --last` with no id | id (or none) |
//! | pi | `pi --session <value>` | id or path |
//! | omp | `omp --resume=<value>` — `=`-joined; omp has no `--session` | id or path |
//!
//! muse is the one deliberate no-ref entry: `muse resume --last` re-lands
//! the most recent session in the pane's workspace (a flag of the CLI
//! subcommand itself, verified against muse 1.4.9), so a pane whose session
//! id was never reported still resumes instead of spawning a fresh agent.
//! muse takes no transcript paths, so a path-only ref also resumes `--last`.
//!
//! Deliberate divergences from herdr, recorded per the design's cross-check
//! criterion:
//!
//! - herdr's table carries 15+ agents; par-mux carries the owner's supported
//!   five (decided 2026-09-21) and returns `None` — a fresh spawn, not an
//!   error — for everything else.
//! - herdr keys each entry on `(source, agent)` through
//!   `is_official_agent_source`; par-mux keys on the agent label alone, with
//!   `source` informational.
//! - herdr's `plan()` returns an `AgentResumePlan` carrying a dedupe key (a
//!   roster concern); par-mux returns bare argv.
//! - When a pi/omp session holds BOTH an id and a path, the table prefers the
//!   path — matching what our own extensions report ("transcript path else
//!   session id"); herdr takes whichever single kind its ref carries.

use crate::mux::persist::PersistAgentSession;

/// The resume invocation for a persisted agent session: hook-reported first,
/// table second (design criterion 6).
///
/// `None` means "no invocation derivable" — task 6.3's restore chain falls
/// back to the pane's original `spawn_command`, never a dead pane.
pub fn resume_invocation(session: &PersistAgentSession) -> Option<Vec<String>> {
    // Hook-reported argv is used verbatim. The endpoint validates shape at
    // report time, so a value failing the same check here is a hand-edited
    // state file — degrade to the table rather than spawn a broken command.
    if let Some(argv) = session
        .resume_argv
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .filter(|argv| !argv.is_empty() && argv.iter().all(|part| !part.trim().is_empty()))
    {
        return Some(argv);
    }
    resume_argv(&session.agent, session)
}

/// The per-agent table alone, ignoring any hook-reported invocation.
///
/// `None` means "no entry for this agent", which is a fresh spawn, NOT an
/// error. The three argv shapes are irreconcilable on purpose — subcommand
/// (codex), separate argument (claude/grok/pi), `=`-joined (omp) — which is
/// the concrete reason this is a table and not a format string.
pub fn resume_argv(agent: &str, session: &PersistAgentSession) -> Option<Vec<String>> {
    match agent {
        // Id-only: a transcript path is not a usable ref for these three.
        "claude" => Some(vec!["claude".into(), "--resume".into(), id_ref(session)?]),
        "codex" => Some(vec!["codex".into(), "resume".into(), id_ref(session)?]),
        "grok" => Some(vec!["grok".into(), "--resume".into(), id_ref(session)?]),
        // agy resumes a conversation by id; its hook also reports this argv.
        "agy" => Some(vec![
            "agy".into(),
            "--conversation".into(),
            id_ref(session)?,
        ]),
        // muse's subcommand takes an exact UUID or session name; without a
        // reported id the workspace-scoped --last flag still re-lands the
        // session that was running here.
        "muse" => Some(match id_ref(session) {
            Some(id) => vec!["muse".into(), "resume".into(), id],
            None => vec!["muse".into(), "resume".into(), "--last".into()],
        }),
        "pi" => Some(vec![
            "pi".into(),
            "--session".into(),
            id_or_path_ref(session)?,
        ]),
        "omp" => Some(vec![
            "omp".into(),
            format!("--resume={}", id_or_path_ref(session)?),
        ]),
        // No entry: a fresh spawn, not an error.
        _ => None,
    }
}

/// The session ref for the id-only agents; `None` when no id was persisted —
/// a transcript path is not a usable ref for claude/codex/grok.
fn id_ref(session: &PersistAgentSession) -> Option<String> {
    non_empty(session.session_id.as_deref())
}

/// Extend a resume argv with the pane agent's `[daemon.agent-append]`
/// words: each word is one argv element (the factory spawns structured
/// argv; [`render_argv`] does the shell quoting downstream), `{name}`
/// expands to the persisted cwd's basename — the pane id when no cwd was
/// persisted, mirroring `agent-start`'s fallback. A flag and the plain
/// words after it are one unit: the unit is skipped when the argv already
/// carries those words together, and appended whole otherwise.
pub(crate) fn argv_with_agent_append(
    mut argv: Vec<String>,
    agent: &str,
    append: &crate::mux::config::AgentAppend,
    persisted_cwd: Option<&str>,
    pane_id: u32,
) -> Vec<String> {
    let name = persisted_cwd
        .map(std::path::Path::new)
        .and_then(std::path::Path::file_name)
        .map(|base| base.to_string_lossy().into_owned())
        .unwrap_or_else(|| pane_id.to_string());
    let words: Vec<String> = append
        .entry(agent)
        .split_whitespace()
        .map(|word| word.replace("{name}", &name))
        .collect();
    let mut start = 0;
    while start < words.len() {
        let end = words[start + 1..]
            .iter()
            .position(|word| word.starts_with('-'))
            .map_or(words.len(), |offset| start + 1 + offset);
        let unit = &words[start..end];
        if !argv.windows(unit.len()).any(|present| present == unit) {
            argv.extend_from_slice(unit);
        }
        start = end;
    }
    argv
}

/// Agents whose verified resume CLI accepts a positional prompt after the
/// session id
/// (`claude --resume <id> "<prompt>"` begins the turn). The table above
/// exists to not guess vendor CLI shapes; the same rule gates this
/// injection, so an agent lands here only after its resume-prompt shape is
/// verified against the real CLI.
const AGENTS_THAT_TAKE_A_RESUME_PROMPT: [&str; 1] = ["claude"];

/// The continuation prompt for a resumed session, or `None` when the
/// config disables the injection. A persisted park message composes in
/// front of the configured text so the agent regains its own parked
/// context ("awaiting 2 background agents") before the assess-first
/// instruction.
#[must_use]
pub fn resume_prompt(session: &PersistAgentSession, configured: &str) -> Option<String> {
    if configured.is_empty() || !AGENTS_THAT_TAKE_A_RESUME_PROMPT.contains(&session.agent.as_str())
    {
        return None;
    }
    // A state file can hold a message saved before reports were stripped.
    let parked = session
        .message
        .as_deref()
        .map(crate::mux::strip_controls)
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty());
    Some(match parked {
        Some(message) => format!("You were parked as: {message}. {configured}"),
        None => configured.to_string(),
    })
}

/// Render an argv as a POSIX shell command line — the shape the factory's
/// `sh -c` spawn consumes (task 6.3). Every argument is single-quoted
/// unconditionally: the argv crosses from a validated structure into a
/// string a shell re-parses, and picking an "unquotable" alphabet is a
/// guess about vendor CLIs the table exists not to make.
pub fn render_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|part| format!("'{}'", part.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The spawn-command tail that keeps an exited resume from costing the pane
/// (unix only): whatever the invocation's exit — non-zero (an uninstalled
/// binary, a session id the CLI rejects) or clean — the pane falls through
/// to a live shell instead of exiting into the reaper, so the restored
/// screen, scrollback, and agent identity survive until an explicit
/// `kill-pane`. The printed line names which exit happened.
pub(crate) const SURVIVING_TAIL: &str = "; { if [ $? -ne 0 ]; then printf 'par-mux: agent resume failed; pane kept on a shell\\n' >&2; else printf 'par-mux: agent exited; pane kept on a shell\\n' >&2; fi; exec \"${SHELL:-sh}\"; }";

/// Render a resume invocation for the pane factory's `sh -c` spawn, shaped
/// so an exited resume cannot delete the pane (D6.3's "never a dead or
/// half-initialized pane"): the invocation runs; whatever its exit — failed
/// or clean — the pane drops into a live shell carrying the restored screen
/// and scrollback. On Windows the tail's POSIX syntax would reach cmd.exe
/// verbatim, so the invocation stays bare there — the Windows spawn itself
/// goes through [`crate::mux::win_resume`]'s structured-argv path, which
/// never renders through this function.
pub fn render_surviving(argv: &[String]) -> String {
    let rendered = render_argv(argv);
    if cfg!(windows) {
        return rendered;
    }
    format!("{rendered}{SURVIVING_TAIL}")
}

/// Whether `cmd` is a resume wrapper a par-mux restore GENERATED — the
/// frozen `--resume` invocation an earlier restore spawned. Not a user
/// start command: a pre-0.77.0 restore persisted it as the pane's
/// `spawn_command`, and every later fallback respawn re-ran its stale id,
/// resurrecting sessions that had exited long ago (card 01a1a75c). Two
/// signatures, one per renderer: the unix wrapper ends in
/// [`SURVIVING_TAIL`], and the Windows arm records the bare
/// [`render_argv`] form, whose per-token quoting (the `--resume` flag
/// itself single-quoted as its own token) no user-authored wrapper
/// carries — a supervised wrapper reads `PAR_MUX_RESUME_SESSION_ID` for a
/// fresh id instead of pinning a literal one.
pub(crate) fn is_generated_resume_wrapper(cmd: &str) -> bool {
    cmd.contains(SURVIVING_TAIL) || cmd.contains("' '--resume' '")
}

/// The session ref for pi/omp, which accept a transcript path as well as an
/// id. Path-first when both are present, matching what our own extensions
/// report.
fn id_or_path_ref(session: &PersistAgentSession) -> Option<String> {
    non_empty(session.session_path.as_deref()).or_else(|| non_empty(session.session_id.as_deref()))
}

/// Compose a restore argv from the agent's ORIGINAL launch arguments: every
/// flag it was launched with survives, the resume-shaped arguments are
/// stripped, and a fresh resume shape is appended, built from the persisted
/// session (the table for covered agents, the hook-reported argv otherwise).
/// `None` leaves the restore to the historical chain — a launch whose
/// program is not the agent itself (a supervised wrapper, an alias binary),
/// an agent neither table nor hook can shape, or an empty launch.
pub fn compose_restore_argv(
    launch: &[String],
    session: &PersistAgentSession,
) -> Option<Vec<String>> {
    let (program, rest) = launch.split_first()?;
    if program_basename(program).as_deref() != Some(session.agent.as_str()) {
        return None;
    }
    let rest = strip_resume_args(rest, &session.agent);
    // The resume shape minus its program token: the composed argv keeps the
    // ORIGINAL program word (a full path the agent was launched with), and
    // only the ref-carrying tail comes from the session.
    let tail = match resume_argv(&session.agent, session) {
        Some(shape) => Some(shape[1..].to_vec()),
        // Agents outside the table resume through their hook-reported argv,
        // whose ref IS the persisted session identity (identity re-keys
        // clear it at save), so it is "built based on the session" too.
        None => session
            .resume_argv
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .filter(|shape| shape.len() >= 2 && !shape[1..].iter().any(String::is_empty))
            .map(|shape| shape[1..].to_vec()),
    }?;
    let mut composed = vec![program.clone()];
    composed.extend(rest);
    composed.extend(tail);
    Some(composed)
}

/// How many plain words after a flag belong to it.
#[derive(Clone, Copy)]
enum Takes {
    Nothing,
    One,
    Many,
}

/// What the launch-argument filter knows about `flag`; `None` when it
/// knows nothing, and the words after the flag are then kept.
fn flag_takes(agent: &str, flag: &str) -> Option<Takes> {
    let (nothing, one, many): (&[&str], &[&str], &[&str]) = match agent {
        "claude" => (
            &[
                "--allow-account-switch",
                "--ax-screen-reader",
                "--debug",
                "--exclude-dynamic-system-prompt-sections",
                "--forward-subagent-text",
                "--include-hook-events",
                "--init",
                "--maintenance",
                "--restricted",
                "--safe-mode",
                "--allow-dangerously-skip-permissions",
                "--bare",
                "--chrome",
                "--dangerously-skip-permissions",
                "--disable-slash-commands",
                "--ide",
                "--include-partial-messages",
                "--mcp-debug",
                "--no-chrome",
                "--no-session-persistence",
                "--print",
                "-p",
                "--replay-user-messages",
                "--strict-mcp-config",
                "--verbose",
            ],
            &[
                "--advisor",
                "--append-subagent-system-prompt",
                "--append-subagent-system-prompt-file",
                "--autocompact",
                "--permission-prompts",
                "--remote-control-session-name-prefix",
                "--system-prompt-snapshot",
                "--teammate-mode",
                "--agent",
                "--agents",
                "--append-system-prompt",
                "--append-system-prompt-file",
                "--debug-file",
                "--effort",
                "--fallback-model",
                "--input-format",
                "--json-schema",
                "--max-budget-usd",
                "--max-turns",
                "--model",
                "--name",
                "-n",
                "--output-format",
                "--permission-mode",
                "--permission-prompt-tool",
                "--plugin-dir",
                "--setting-sources",
                "--settings",
                "--system-prompt",
                "--system-prompt-file",
            ],
            &[
                "--add-dir",
                "--allowedTools",
                "--allowed-tools",
                "--betas",
                "--channels",
                "--dangerously-load-development-channels",
                "--disallowedTools",
                "--disallowed-tools",
                "--file",
                "--mcp-config",
                "--tools",
            ],
        ),
        "codex" => (
            &[
                "--all",
                "--approve-for-me",
                "--dangerously-bypass-hook-trust",
                "--no-daemon",
                "--not-so-yolo",
                "--strict-config",
                "--worktree",
                "--dangerously-bypass-approvals-and-sandbox",
                "--full-auto",
                "--last",
                "--no-alt-screen",
                "--oss",
                "--search",
                "--yolo",
            ],
            &[
                "--add-dir",
                "--ask-for-approval",
                "-a",
                "--cd",
                "-C",
                "--config",
                "-c",
                "--disable",
                "--enable",
                "--local-provider",
                "--model",
                "-m",
                "--profile",
                "-p",
                "--remote",
                "--remote-auth-token-env",
                "--sandbox",
                "-s",
            ],
            &["--image", "-i"],
        ),
        _ => return None,
    };
    if nothing.contains(&flag) {
        Some(Takes::Nothing)
    } else if one.contains(&flag) {
        Some(Takes::One)
    } else if many.contains(&flag) {
        Some(Takes::Many)
    } else {
        None
    }
}

/// Agents whose CLI takes a launch prompt as a plain word. A restart must
/// not submit that prompt again, so for these a plain word survives only
/// where it can be a flag's value.
const AGENTS_THAT_TAKE_A_LAUNCH_PROMPT: [&str; 4] = ["claude", "codex", "pi", "omp"];

/// Strip the resume-shaped arguments and the launch prompt from an agent's
/// launch arguments, leaving every other flag in place. Token-level, per agent: the shapes
/// mirror [`resume_argv`]'s table (a separate value argument, a subcommand,
/// or an `=`-joined flag), and a value-taking shape consumes the following
/// token only when it does not itself start with `-`.
fn strip_resume_args(args: &[String], agent: &str) -> Vec<String> {
    // The resume shapes this agent's CLI carries: (flag, takes a value).
    // `--flag=value` forms of the same names strip whole regardless.
    let shapes: &[(&str, bool)] = match agent {
        "claude" => &[
            ("--resume", true),
            ("-r", true),
            ("--continue", false),
            ("-c", false),
            ("--session-id", true),
            ("--from-pr", true),
            ("--fork-session", false),
        ],
        "grok" => &[("--resume", true), ("-r", true)],
        "agy" => &[("--conversation", true)],
        "pi" => &[
            ("--session", true),
            ("--session-id", true),
            ("--fork", true),
            ("--continue", false),
            ("-c", false),
            ("--resume", false),
            ("-r", false),
        ],
        // omp's verified shape is `=`-joined; the space form is stripped
        // anyway so a hand-written `omp --resume id` launch cannot leak it.
        "omp" => &[
            ("--resume", true),
            ("-r", true),
            ("--session", true),
            ("--restore", true),
            ("--fork", true),
            ("--session-id", true),
            ("--continue", false),
            ("-c", false),
        ],
        "cursor-agent" | "copilot" | "droid" => &[("--resume", true), ("-r", true)],
        _ => &[],
    };
    // Subcommand agents: `codex resume <id>`, `muse resume <id|--last>` —
    // the shape leads the arguments rather than flagging them.
    let subcommand = matches!(agent, "codex" | "muse");
    // What a plain word is when no flag claims it.
    let unclaimed = if AGENTS_THAT_TAKE_A_LAUNCH_PROMPT.contains(&agent) {
        Takes::Nothing
    } else {
        Takes::Many
    };
    let mut plain = unclaimed;
    let mut kept = Vec::with_capacity(args.len());
    // The subcommand may stand after global flags, and flags may stand
    // between it and its ref.
    let mut resume_seen = false;
    let mut ref_pending = false;
    // An unknown flag has had the one word that may be its value.
    let mut unknown_fed = false;
    // A plain word no flag claims has gone by: a later one is prompt text.
    let mut unclaimed_seen = false;
    let mut iter = args.iter().peekable();
    while let Some(token) = iter.next() {
        if token == "--" && matches!(unclaimed, Takes::Nothing) {
            break; // only the prompt can follow
        }
        if subcommand && !resume_seen && token == "resume" {
            resume_seen = true;
            ref_pending = true;
            // The ref, or `--last` for muse: consumed with the subcommand.
            if iter
                .next_if(|next| !next.starts_with('-') || next.as_str() == "--last")
                .is_some()
            {
                ref_pending = false;
            }
            plain = unclaimed;
            continue;
        }
        if resume_seen && token == "--last" {
            ref_pending = false;
            continue;
        }
        if !token.starts_with('-') {
            let may_be_value = match plain {
                Takes::Nothing => false,
                Takes::One => true,
                Takes::Many => !unknown_fed,
            };
            unknown_fed = true;
            if matches!(plain, Takes::Nothing) && !resume_seen {
                // These subcommands accept flags `codex resume` refuses, so
                // nothing behind one may reach the resume.
                if agent == "codex"
                    && !unclaimed_seen
                    && matches!(token.as_str(), "exec" | "e" | "review")
                {
                    break;
                }
                unclaimed_seen = true;
            }
            if ref_pending && !may_be_value {
                ref_pending = false;
                continue;
            }
            match plain {
                Takes::Nothing => continue,
                Takes::One => plain = Takes::Nothing,
                Takes::Many => {}
            }
            kept.push(token.clone());
            continue;
        }
        let (name, value) = match token.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (token.as_str(), None),
        };
        if let Some((_, takes_value)) = shapes.iter().find(|(flag, _)| *flag == name) {
            if *takes_value && value.is_none() {
                iter.next_if(|next| !next.starts_with('-')); // consume the value token
            }
            plain = unclaimed;
            continue;
        }
        kept.push(token.clone());
        unknown_fed = flag_takes(agent, name).is_some();
        plain = match flag_takes(agent, name) {
            _ if value.is_some() => unclaimed,
            Some(Takes::One) => Takes::One,
            Some(Takes::Nothing) => unclaimed,
            Some(Takes::Many) | None => Takes::Many,
        };
    }
    kept
}

/// Split a shell command string into words the way `sh` would: whitespace
/// between words, single and double quotes grouping, backslash escaping
/// outside quotes. `None` on an unterminated quote, and on anything the
/// shell would act on rather than pass along (operators, redirections,
/// expansions, comments): those words are not the program's arguments, so
/// the caller must degrade to its fallback.
pub(crate) fn parse_shell_words(cmd: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            ';' | '&' | '|' | '<' | '>' | '(' | ')' | '$' | '`' | '\n' => return None,
            '~' | '#' if !in_word => return None,
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(inner) => word.push(inner),
                        None => return None,
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            // Inside double quotes a backslash escapes only
                            // `$ ` \" \\ and newline; anything else keeps both.
                            Some(c @ ('$' | '`' | '"' | '\\')) => word.push(c),
                            Some('\n') => {}
                            Some(other) => {
                                word.push('\\');
                                word.push(other);
                            }
                            None => return None,
                        },
                        Some('$' | '`') => return None,
                        Some(inner) => word.push(inner),
                        None => return None,
                    }
                }
            }
            '\\' => {
                let escaped = chars.next()?;
                // A backslash-newline continues the line: both vanish.
                if escaped != '\n' {
                    in_word = true;
                    word.push(escaped);
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

/// The invocation word a launch's program resolves to for the agent-kind
/// gate: basename, `.exe` stripped, lowercased — the same normalization
/// [`crate::mux::persist::restore::agent_of_invocation`] applies.
fn program_basename(program: &str) -> Option<String> {
    let lowered = program.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let base = lowered.strip_suffix(".exe").unwrap_or(&lowered);
    Some(base.to_string())
}

/// Empty strings read as absent — a hand-edited state file must not produce
/// an argv with an empty ref argument.
fn non_empty(value: Option<&str>) -> Option<String> {
    value.filter(|value| !value.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(agent: &str, id: Option<&str>, path: Option<&str>) -> PersistAgentSession {
        PersistAgentSession {
            agent: agent.to_string(),
            session_id: id.map(str::to_string),
            session_path: path.map(str::to_string),
            source: Some("par-mux:test".to_string()),
            resume_argv: None,
            agent_pid: None,
            superseded: false,
            agent_cwd: None,
            state: None,
            state_source: None,
            message: None,
            env: None,
        }
    }

    fn reported(session: PersistAgentSession, argv: &str) -> PersistAgentSession {
        PersistAgentSession {
            resume_argv: Some(argv.to_string()),
            ..session
        }
    }

    fn argv(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|part| part.to_string()).collect())
    }

    // --- the table: exact argv per agent, all three shapes (criteria 1-2) ---

    #[test]
    fn a_stored_control_character_stays_out_of_the_resume_prompt() {
        let mut parked = session("claude", Some("abc"), None);
        parked.message = Some("need\0 input".to_string());
        assert_eq!(
            resume_prompt(&parked, "Go.").as_deref(),
            Some("You were parked as: need input. Go.")
        );
        parked.message = Some("\0".to_string());
        assert_eq!(resume_prompt(&parked, "Go.").as_deref(), Some("Go."));
    }

    #[test]
    fn claude_resumes_with_a_separate_resume_argument() {
        assert_eq!(
            resume_argv("claude", &session("claude", Some("abc-123"), None)),
            argv(&["claude", "--resume", "abc-123"])
        );
    }

    #[test]
    fn codex_resumes_through_a_subcommand_not_a_flag() {
        assert_eq!(
            resume_argv("codex", &session("codex", Some("abc-123"), None)),
            argv(&["codex", "resume", "abc-123"])
        );
    }

    /// `exec`, `e` and `review` take flags `codex resume` refuses (`--json`),
    /// so the resume keeps only what stood before the subcommand.
    #[test]
    fn a_codex_exec_or_review_launch_keeps_only_what_stood_before_the_subcommand() {
        let resume = |launch: &str| {
            let launch: Vec<String> = launch.split(' ').map(str::to_string).collect();
            compose_restore_argv(&launch, &session("codex", Some("SID"), None))
                .expect("composes")
                .join(" ")
        };
        for (launch, expected) in [
            ("codex exec --json TASK", "codex resume SID"),
            ("codex e --json TASK", "codex resume SID"),
            ("codex review --uncommitted", "codex resume SID"),
            ("codex -m o3 exec --json TASK", "codex -m o3 resume SID"),
            ("codex --yolo exec TASK", "codex --yolo resume SID"),
            ("codex exec resume OLD", "codex resume SID"),
            ("codex exec --json resume --last", "codex resume SID"),
            ("codex -m o3 PROMPT", "codex -m o3 resume SID"),
            ("codex resume OLD --yolo", "codex --yolo resume SID"),
            ("codex -m exec TASK", "codex -m exec resume SID"),
            ("codex PROMPT review --yolo", "codex --yolo resume SID"),
        ] {
            assert_eq!(resume(launch), expected, "{launch}");
        }
    }

    #[test]
    fn grok_resumes_with_a_separate_resume_argument() {
        assert_eq!(
            resume_argv("grok", &session("grok", Some("abc-123"), None)),
            argv(&["grok", "--resume", "abc-123"])
        );
    }

    #[test]
    fn agy_resumes_a_conversation_by_id() {
        assert_eq!(
            resume_argv("agy", &session("agy", Some("c-1"), None)),
            argv(&["agy", "--conversation", "c-1"])
        );
        assert_eq!(resume_argv("agy", &session("agy", None, None)), None);
    }

    #[test]
    fn muse_resumes_the_reported_id_through_its_resume_subcommand() {
        assert_eq!(
            resume_argv("muse", &session("muse", Some("0c9f..."), None)),
            argv(&["muse", "resume", "0c9f..."])
        );
    }

    #[test]
    fn muse_without_an_id_resumes_last_in_the_workspace() {
        assert_eq!(
            resume_argv("muse", &session("muse", None, None)),
            argv(&["muse", "resume", "--last"])
        );
        // muse takes no transcript paths: a path-only ref is no better than
        // no ref at all.
        assert_eq!(
            resume_argv("muse", &session("muse", None, Some("/tmp/s.jsonl"))),
            argv(&["muse", "resume", "--last"])
        );
    }

    #[test]
    fn pi_takes_a_separate_session_argument() {
        assert_eq!(
            resume_argv("pi", &session("pi", Some("s-1"), None)),
            argv(&["pi", "--session", "s-1"])
        );
    }

    #[test]
    fn omp_joins_the_resume_flag_with_an_equals_sign() {
        assert_eq!(
            resume_argv("omp", &session("omp", Some("s-1"), None)),
            argv(&["omp", "--resume=s-1"])
        );
    }

    #[test]
    fn unknown_agent_has_no_entry_rather_than_an_error() {
        assert_eq!(
            resume_argv("cursor", &session("cursor", Some("s-1"), None)),
            None
        );
        assert_eq!(resume_argv("", &session("", Some("s-1"), None)), None);
    }

    // --- ref kinds: which agents resolve from a path (criterion 4) ---

    #[test]
    fn pi_and_omp_resolve_from_a_path_as_well_as_an_id() {
        for agent in ["pi", "omp"] {
            assert!(
                resume_argv(agent, &session(agent, None, Some("/tmp/s.jsonl"))).is_some(),
                "{agent} resolves from a path alone"
            );
        }
    }

    #[test]
    fn pi_and_omp_prefer_the_path_when_both_refs_are_present() {
        assert_eq!(
            resume_argv("pi", &session("pi", Some("s-1"), Some("/tmp/s.jsonl"))),
            argv(&["pi", "--session", "/tmp/s.jsonl"])
        );
        assert_eq!(
            resume_argv("omp", &session("omp", Some("s-1"), Some("/tmp/s.jsonl"))),
            argv(&["omp", "--resume=/tmp/s.jsonl"])
        );
    }

    #[test]
    fn the_other_three_use_the_id_only() {
        for agent in ["claude", "codex", "grok"] {
            assert_eq!(
                resume_argv(agent, &session(agent, None, Some("/tmp/s.jsonl"))),
                None,
                "{agent} must not resolve from a path alone"
            );
        }
        assert_eq!(resume_argv("claude", &session("claude", None, None)), None);
    }

    #[test]
    fn an_empty_ref_string_reads_as_absent() {
        assert_eq!(
            resume_argv("claude", &session("claude", Some(""), None)),
            None
        );
        assert_eq!(resume_argv("pi", &session("pi", None, Some(""))), None);
    }

    // --- hook-first precedence (criterion 5) ---

    #[test]
    fn a_reported_invocation_wins_over_the_table_entry() {
        let session = reported(
            session("pi", Some("s-1"), Some("/tmp/table.jsonl")),
            r#"["pi","--session","/tmp/reported.jsonl"]"#,
        );
        assert_eq!(
            resume_invocation(&session),
            argv(&["pi", "--session", "/tmp/reported.jsonl"])
        );
    }

    #[test]
    fn a_reported_invocation_wins_even_with_no_table_entry() {
        let session = reported(session("kimi", None, None), r#"["kimi","--resume","k-9"]"#);
        assert_eq!(
            resume_invocation(&session),
            argv(&["kimi", "--resume", "k-9"])
        );
    }

    #[test]
    fn a_malformed_reported_invocation_falls_through_to_the_table() {
        let session = reported(session("claude", Some("abc-123"), None), "not json");
        assert_eq!(
            resume_invocation(&session),
            argv(&["claude", "--resume", "abc-123"])
        );
    }

    #[test]
    fn a_structurally_empty_reported_invocation_falls_through_to_the_table() {
        // The endpoint never stores these shapes; a state file that carries
        // one anyway must degrade to the table, not spawn a broken command.
        for bad in ["[]", r#"[""]"#] {
            let session = reported(session("claude", Some("abc-123"), None), bad);
            assert_eq!(
                resume_invocation(&session),
                argv(&["claude", "--resume", "abc-123"]),
                "reported argv {bad} must not be used verbatim"
            );
        }
    }

    #[test]
    fn no_report_and_no_entry_is_none() {
        assert_eq!(
            resume_invocation(&session("cursor", Some("s-1"), None)),
            None
        );
    }

    // --- rendering for the factory's `sh -c` spawn (task 6.3) ---

    #[test]
    fn render_argv_single_quotes_every_argument() {
        let argv: Vec<String> = ["omp", "--resume=/tmp/s.jsonl", ""]
            .iter()
            .map(|part| part.to_string())
            .collect();
        assert_eq!(render_argv(&argv), "'omp' '--resume=/tmp/s.jsonl' ''");
    }

    #[test]
    fn render_argv_quotes_spaces_and_embedded_quotes_safely() {
        let argv: Vec<String> = ["pi", "--session", "/tmp/my session's file.jsonl"]
            .iter()
            .map(|part| part.to_string())
            .collect();
        assert_eq!(
            render_argv(&argv),
            "'pi' '--session' '/tmp/my session'\\''s file.jsonl'"
        );
    }

    // --- the surviving render: an exited resume must not cost the pane ---

    #[test]
    fn render_surviving_appends_the_surviving_tail_on_unix() {
        let argv: Vec<String> = ["pi", "--session", "s-1"]
            .iter()
            .map(|part| part.to_string())
            .collect();
        if cfg!(windows) {
            // cmd.exe cannot parse the POSIX tail; the invocation stays
            // bare here. Windows resume spawns never render through this
            // function — they take win_resume's structured-argv path.
            assert_eq!(render_surviving(&argv), render_argv(&argv));
        } else {
            assert_eq!(
                render_surviving(&argv),
                format!("'pi' '--session' 's-1'{SURVIVING_TAIL}")
            );
        }
    }

    // --- the [daemon.agent-append] ride-along ---

    // --- composing the original launch args with a session-built resume ---

    fn launch(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn compose_keeps_launch_flags_and_appends_the_session_resume() {
        let s = session("claude", Some("abc-123"), None);
        assert_eq!(
            compose_restore_argv(
                &launch(&[
                    "claude",
                    "--dangerously-skip-permissions",
                    "--model",
                    "opus"
                ]),
                &s
            ),
            argv(&[
                "claude",
                "--dangerously-skip-permissions",
                "--model",
                "opus",
                "--resume",
                "abc-123"
            ])
        );
    }

    #[test]
    fn compose_strips_the_old_resume_shape_from_the_launch() {
        // The launch itself was a resume (a previously restored pane); its
        // ref is stale and the persisted session's is current.
        let s = session("claude", Some("new-id"), None);
        assert_eq!(
            compose_restore_argv(
                &launch(&[
                    "claude",
                    "--resume",
                    "old-id",
                    "--dangerously-skip-permissions"
                ]),
                &s
            ),
            argv(&[
                "claude",
                "--dangerously-skip-permissions",
                "--resume",
                "new-id"
            ])
        );
    }

    /// r3-daemon-04: a launch flag that chooses a session does not stay
    /// beside the appended resume shape (pi, claude and omp refuse the pair).
    #[test]
    fn compose_strips_flags_that_choose_a_session() {
        let cases: [(&str, &[&str], &[&str]); 3] = [
            (
                "claude",
                &["--session-id", "--from-pr"],
                &["--fork-session"],
            ),
            (
                "pi",
                &["--session-id", "--fork"],
                &["--continue", "-c", "--resume", "-r"],
            ),
            (
                "omp",
                &["-r", "--session", "--restore", "--fork", "--session-id"],
                &["--continue", "-c"],
            ),
        ];
        for (agent, valued, bare) in cases {
            let s = session(agent, Some("sid"), None);
            let shape = resume_argv(agent, &s).expect("a table agent");
            let mut want = launch(&[agent, "--model", "opus"]);
            want.extend_from_slice(&shape[1..]);
            let mut olds: Vec<Vec<String>> = Vec::new();
            for flag in valued {
                olds.push(launch(&[flag, "old"]));
                if flag.starts_with("--") {
                    olds.push(vec![format!("{flag}=old")]);
                }
            }
            for flag in bare {
                olds.push(launch(&[flag]));
            }
            for old in olds {
                let mut before = launch(&[agent]);
                before.extend_from_slice(&old);
                before.extend(launch(&["--model", "opus"]));
                assert_eq!(
                    compose_restore_argv(&before, &s),
                    Some(want.clone()),
                    "{agent} {old:?}"
                );
            }
        }
    }

    #[test]
    fn compose_strips_short_flags_and_continue() {
        let s = session("claude", Some("id-1"), None);
        assert_eq!(
            compose_restore_argv(&launch(&["claude", "-r", "old", "-c"]), &s),
            argv(&["claude", "--resume", "id-1"])
        );
    }

    #[test]
    fn compose_strips_eq_joined_resume_flags() {
        let omp = session("omp", Some("s-1"), None);
        assert_eq!(
            compose_restore_argv(&launch(&["omp", "--resume=old", "--foo"]), &omp),
            argv(&["omp", "--foo", "--resume=s-1"])
        );
        let claude = session("claude", Some("id-1"), None);
        assert_eq!(
            compose_restore_argv(&launch(&["claude", "--resume=old"]), &claude),
            argv(&["claude", "--resume", "id-1"])
        );
    }

    #[test]
    fn compose_handles_the_subcommand_agents() {
        let codex = session("codex", Some("c-1"), None);
        assert_eq!(
            compose_restore_argv(
                &launch(&["codex", "resume", "old", "--profile", "main"]),
                &codex
            ),
            argv(&["codex", "--profile", "main", "resume", "c-1"])
        );
        let muse = session("muse", None, None);
        assert_eq!(
            compose_restore_argv(&launch(&["muse", "resume", "--last", "--foo"]), &muse),
            argv(&["muse", "--foo", "resume", "--last"])
        );
    }

    #[test]
    fn compose_falls_back_to_the_hook_shape_for_tableless_agents() {
        // cursor-agent is outside the resume table; its hook-reported argv
        // (the persisted session identity) shapes the resume tail instead.
        let s = reported(
            session("cursor-agent", None, None),
            r#"["cursor-agent","--resume","hook-id"]"#,
        );
        assert_eq!(
            compose_restore_argv(&launch(&["cursor-agent", "--foo"]), &s),
            argv(&["cursor-agent", "--foo", "--resume", "hook-id"])
        );
    }

    #[test]
    fn compose_bails_for_a_wrapper_program_or_unknown_agent() {
        // A supervised wrapper (program != agent) and an agent neither the
        // table nor the hook can shape leave the composition to None: the
        // restore falls through to the historical chain.
        let wrapper = session("claude", Some("id-9"), None);
        assert_eq!(
            compose_restore_argv(&launch(&["my-wrapper.sh", "claude"]), &wrapper),
            None
        );
        // A hook shape that is only the program word carries no tail to
        // resume with: unusable, so None.
        let unknown = reported(session("kimi", None, None), r#"["kimi"]"#);
        assert_eq!(
            compose_restore_argv(&launch(&["kimi", "--foo"]), &unknown),
            None
        );
        assert_eq!(compose_restore_argv(&[], &wrapper), None);
    }

    #[test]
    fn compose_prefers_the_table_shape_when_the_table_has_the_agent() {
        // claude is table-covered: the shape is built from the persisted
        // session ref, not the hook argv's — even when both exist.
        let s = reported(
            session("claude", Some("claim-id"), None),
            r#"["claude","--resume","hook-id"]"#,
        );
        assert_eq!(
            compose_restore_argv(&launch(&["claude", "--foo"]), &s),
            argv(&["claude", "--foo", "--resume", "claim-id"])
        );
    }

    #[test]
    fn parse_shell_words_splits_quotes_and_escapes() {
        assert_eq!(
            parse_shell_words("claude --model 'opus plan' \"x y\" z"),
            Some(argv(&["claude", "--model", "opus plan", "x y", "z"]).unwrap())
        );
        assert_eq!(
            parse_shell_words(r"claude 'it'\''s' b"),
            Some(argv(&["claude", "it's", "b"]).unwrap())
        );
        assert_eq!(parse_shell_words("claude 'unterminated"), None);
        assert_eq!(parse_shell_words("claude trailing \\"), None);
    }

    #[test]
    fn parse_shell_words_refuses_shell_syntax() {
        for cmd in [
            "claude --model opus; echo done",
            "claude && echo done",
            "claude || true",
            "claude | tee log",
            "claude & wait",
            "claude 2>/tmp/err.log",
            "claude < /tmp/in",
            "(claude)",
            "claude --add-dir $HOME/x",
            "claude --name `hostname`",
            "claude\necho done",
            "claude --add-dir ~/x",
            "claude --model opus # nightly",
            "claude --name \"$USER\"",
            "claude --name \"`hostname`\"",
        ] {
            assert_eq!(parse_shell_words(cmd), None, "{cmd:?} must not parse");
        }
        assert_eq!(
            parse_shell_words(
                r#"claude 'a && b' "c; d" e\;f "\$HOME" --model opus[1m] a~b c#d x*?"#
            ),
            argv(&[
                "claude", "a && b", "c; d", "e;f", "$HOME", "--model", "opus[1m]", "a~b", "c#d",
                "x*?"
            ])
        );
        assert_eq!(
            parse_shell_words("claude \\\n--foo"),
            argv(&["claude", "--foo"])
        );
    }

    #[test]
    fn compose_drops_a_launch_prompt_and_keeps_flag_values() {
        let s = session("claude", Some("S"), None);
        let composed = |parts: &[&str]| compose_restore_argv(&launch(parts), &s);
        for (launched, kept) in [
            (
                &["--model", "opus", "delete the old logs"][..],
                &["--model", "opus"][..],
            ),
            (&["delete the old logs"], &[]),
            (&["delete the old logs", "--verbose"], &["--verbose"]),
            (
                &["--dangerously-skip-permissions", "fix it"],
                &["--dangerously-skip-permissions"],
            ),
            (&["--model=opus", "fix it"], &["--model=opus"]),
            (&["--verbose", "--", "--model", "x"], &["--verbose"]),
            (&["-c", "fix it"], &[]),
            (&["--resume", "old", "fix it"], &[]),
            (&["--add-dir", "a", "b"], &["--add-dir", "a", "b"]),
            (
                &["--allowedTools", "Read", "Edit", "--model", "opus"],
                &["--allowedTools", "Read", "Edit", "--model", "opus"],
            ),
            (&["--new-flag", "value"], &["--new-flag", "value"]),
        ] {
            let mut launched_argv = vec!["claude"];
            launched_argv.extend(launched);
            let mut expected = vec!["claude"];
            expected.extend(kept);
            expected.extend(["--resume", "S"]);
            assert_eq!(composed(&launched_argv), argv(&expected), "{launched:?}");
        }
        let codex = session("codex", Some("S"), None);
        assert_eq!(
            compose_restore_argv(&launch(&["codex", "-m", "o3", "fix it"]), &codex),
            argv(&["codex", "-m", "o3", "resume", "S"])
        );
    }

    #[test]
    fn compose_removes_an_old_resume_subcommand_wherever_it_stands() {
        let codex = session("codex", Some("S"), None);
        for launched in [
            &["codex", "resume", "OLD", "--yolo"][..],
            &["codex", "--yolo", "resume", "OLD"],
            &["codex", "resume", "--yolo", "OLD"],
            &["codex", "--yolo", "resume", "--last"],
            &["codex", "resume", "--last", "--yolo"],
        ] {
            assert_eq!(
                compose_restore_argv(&launch(launched), &codex),
                argv(&["codex", "--yolo", "resume", "S"]),
                "{launched:?}"
            );
        }
        assert_eq!(
            compose_restore_argv(
                &launch(&["codex", "resume", "--profile", "resume", "OLD"]),
                &codex
            ),
            argv(&["codex", "--profile", "resume", "resume", "S"])
        );
    }

    #[test]
    fn append_keeps_a_flag_with_its_value() {
        let table = crate::mux::config::AgentAppend {
            claude: "--model sonnet --add-dir /b".into(),
            ..Default::default()
        };
        let appended = |parts: &[&str]| {
            Some(argv_with_agent_append(
                launch(parts),
                "claude",
                &table,
                None,
                1,
            ))
        };
        assert_eq!(
            appended(&["claude", "--model", "opus", "--add-dir", "/a"]),
            argv(&[
                "claude",
                "--model",
                "opus",
                "--add-dir",
                "/a",
                "--model",
                "sonnet",
                "--add-dir",
                "/b"
            ])
        );
        assert_eq!(
            appended(&["claude", "--model", "sonnet"]),
            argv(&["claude", "--model", "sonnet", "--add-dir", "/b"]),
            "an identical pair is not doubled"
        );
    }

    #[test]
    fn append_words_expand_name_and_skip_present_tokens() {
        let table = crate::mux::config::AgentAppend {
            claude: "--continue --name {name}".into(),
            ..Default::default()
        };
        let argv: Vec<String> = ["claude", "--resume", "abc-123"]
            .iter()
            .map(|part| part.to_string())
            .collect();
        assert_eq!(
            argv_with_agent_append(argv, "claude", &table, Some("/tmp/proj"), 7),
            vec![
                "claude".to_string(),
                "--resume".to_string(),
                "abc-123".to_string(),
                "--continue".to_string(),
                "--name".to_string(),
                "proj".to_string(),
            ],
            "the words land after the resume shape, name = the cwd stem"
        );
        let bare = argv_with_agent_append(
            vec!["claude".to_string(), "--continue".to_string()],
            "claude",
            &table,
            None,
            9,
        );
        assert_eq!(
            bare,
            vec![
                "claude".to_string(),
                "--continue".to_string(),
                "--name".to_string(),
                "9".to_string(),
            ],
            "a token the argv already carries is skipped; the rest still land"
        );
        let fallback =
            argv_with_agent_append(vec!["claude".to_string()], "claude", &table, None, 9);
        assert_eq!(
            fallback,
            vec![
                "claude".to_string(),
                "--continue".to_string(),
                "--name".to_string(),
                "9".to_string(),
            ],
            "no persisted cwd: name falls back to the pane id"
        );
    }
}
