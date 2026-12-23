//! Session, workspace, server, and environment command parsers.

use super::*;

/// tmux's value-taking `new-session` flags, so a tmux-shaped sender's
/// `-x 80` is not misread as a start command (QA-219). `-F`/`-f` are NOT
/// here: this parser rejects them loudly (nothing is silently dropped).
pub(super) const NEW_SESSION_VALUE_FLAGS: &[&str] =
    &["-s", "-e", "-c", "-n", "-t", "-x", "-y", "--restore"];

/// The flags `new-session` refuses rather than ignores (R3): `-F`
/// (format) and `-f` have no meaning on a create command, and a silent
/// drop once ran the user's session without what they asked for.
pub(super) const NEW_SESSION_REJECT_FLAGS: &[(&str, &str)] = &[("-F", ""), ("-f", "")];

/// The valueless `new-session` flags: `-d` (detached), and tmux's `-P`,
/// which asks for the reply this command always gives. Any other one is
/// refused, so a flag this parser does not act on is never a silent no-op.
const NEW_SESSION_BARE_FLAGS: &[&str] = &["-d", "-P"];

/// Reject the first positional word of a command that takes none (QA-219):
/// `new-window sleep 5` used to succeed and silently drop `sleep 5`.
/// Words are read with [`next_shell_word`], so a quoted value stays one
/// word; a word in `value_flags` also consumes the next word (absent is
/// fine — the flag parsers report that). Any other `-x` word is tolerated
/// as a bare flag, as before. Everything after `--` is positional.
pub(super) fn reject_positionals(a: &Args<'_>, value_flags: &[&str]) -> Result<(), String> {
    let rest = a.line.trim_start().strip_prefix(a.name).unwrap_or_default();
    let mut pos = a.line.len() - rest.len();
    let mut after_dashes = false;
    while let Some((_, end, word)) = next_shell_word(a.line, pos) {
        pos = end;
        if !after_dashes && word == "--" {
            after_dashes = true;
            continue;
        }
        if after_dashes || !(word.len() > 1 && word.starts_with('-')) {
            return Err(format!("{}: unexpected argument {word:?}", a.name));
        }
        if value_flags.contains(&word.as_str()) {
            if let Some((_, value_end, _)) = next_shell_word(a.line, pos) {
                pos = value_end;
            }
        }
    }
    Ok(())
}

/// Refuse a session, window, or workspace name that would be stored empty, or
/// spelled like an id (`$5`,
/// `@1`, `%0`, `+0`): a `-t` value of that shape always means the id, so such
/// a name could never be addressed and `kill-session -t '$5'` would hit the
/// object whose id is 5 instead.
pub(super) fn refuse_id_lookalike(command: &str, name: &str) -> Result<(), String> {
    // Judged as the tree will store it: control characters are dropped there.
    let stored = crate::mux::strip_controls(name);
    if stored.is_empty() {
        return Err(format!("{command}: invalid name {name:?}: it is empty"));
    }
    let mut chars = stored.chars();
    let looks_like_id = matches!(chars.next(), Some('$' | '@' | '%' | '+'))
        && !chars.as_str().is_empty()
        && chars.all(|c| c.is_ascii_digit());
    if looks_like_id {
        return Err(format!(
            "{command}: invalid name {name:?}: it looks like an id, which a target would read \
             as the id"
        ));
    }
    Ok(())
}

/// [`Args::quoted_flag`] for a flag whose value is a session, window, or
/// workspace name ([`refuse_id_lookalike`]).
pub(super) fn quoted_name_flag(a: &Args<'_>, flag: &str) -> Result<Option<String>, String> {
    let name = a.quoted_flag(flag)?;
    if let Some(name) = &name {
        refuse_id_lookalike(a.name, name)?;
    }
    Ok(name)
}

pub(super) fn parse_new_session(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (command, a) = a.start_command(NEW_SESSION_VALUE_FLAGS, NEW_SESSION_REJECT_FLAGS)?;
    reject_leftovers(&a, NEW_SESSION_BARE_FLAGS)?;
    let env = a
        .quoted_values("-e")
        .into_iter()
        .map(|assignment| {
            // The rejected word is not echoed: it may be a secret value
            // missing its NAME= (the error reaches the daemon log, SEC-006).
            let (name, value) = assignment.split_once('=').ok_or_else(|| {
                format!(
                    "new-session: -e expects NAME=VALUE, got a {}-byte word with no '='",
                    assignment.len()
                )
            })?;
            validate_env_name(name, a.name)?;
            Ok((name.to_string(), value.to_string()))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let name = quoted_name_flag(&a, "-s")?;
    let workspace = a.workspace_opt("-t")?;
    // `-n`/`-c`/`-x`/`-y` gain their tmux meanings here (R3/R4): the
    // first window's name, the first pane's start directory, and the
    // initial grid extents — parity with `new-window`'s flag set.
    let window_name = quoted_name_flag(&a, "-n")?;
    let start_dir = a.quoted_flag("-c")?;
    let cols = a.size("-x", MAX_CLIENT_COLS)?;
    let rows = a.size("-y", MAX_CLIENT_ROWS)?;
    let restore_start_command = parse_restore_start_command(&a, command.as_deref())?;
    Ok(MuxCommand::NewSession {
        name,
        env,
        workspace,
        window_name,
        start_dir,
        cols,
        rows,
        command,
        restore_start_command,
        detached: a.has_flag("-d"),
    })
}

/// The create commands' `--restore start-command` flag: the pane keeps
/// its start command across restarts (the supervised-wrapper contract) —
/// a restore re-runs the start command instead of an agent resume
/// invocation, and the hook-reported session id reaches it as
/// `PAR_MUX_RESUME_SESSION_ID`. A value other than `start-command` is
/// refused loudly, and so is the flag without a start command: a default
/// shell has nothing to keep.
fn parse_restore_start_command(a: &Args<'_>, command: Option<&str>) -> Result<bool, String> {
    match a.flag("--restore") {
        None => Ok(false),
        Some(value) if value.trim() == "start-command" => {
            command.is_some().then_some(true).ok_or_else(|| {
                format!(
                    "{}: --restore start-command requires a start command",
                    a.name
                )
            })
        }
        Some(other) => Err(format!(
            "{}: --restore expects start-command, got {other:?}",
            a.name
        )),
    }
}

/// Refuse every word of `a` that is neither one of its value flags (with
/// its value) nor one of `bare_flags`: a tmux flag this parser does not
/// read must fail loudly, not be dropped. Words are read as in
/// [`reject_positionals`]; the error names the flag the way
/// [`Args::start_command`]'s refusal does.
pub(super) fn reject_leftovers(a: &Args<'_>, bare_flags: &[&str]) -> Result<(), String> {
    let rest = a.line.trim_start().strip_prefix(a.name).unwrap_or_default();
    let mut pos = a.line.len() - rest.len();
    while let Some((start, end, word)) = next_shell_word(a.line, pos) {
        pos = end;
        let raw = &a.line[start..end];
        if a.value_flags.contains(&raw) {
            if let Some((_, value_end, _)) = next_shell_word(a.line, pos) {
                pos = value_end;
            }
        } else if bare_flags.contains(&raw) {
        } else if raw.len() > 1 && raw.starts_with('-') {
            return Err(format!("{}: the {raw} flag is not supported here", a.name));
        } else {
            return Err(format!("{}: unexpected argument {word:?}", a.name));
        }
    }
    Ok(())
}

/// `has-session -t <session>`: the bare existence probe.
pub(super) fn parse_has_session(a: &Args<'_>) -> Result<MuxCommand, String> {
    let session = a
        .session("-t")?
        .ok_or_else(|| format!("{} requires -t", a.name))?;
    reject_positionals(a, &["-t"])?;
    Ok(MuxCommand::HasSession { session })
}

/// `show-options`: dump the applied daemon settings. Only tmux's `-g`
/// (global) is tolerated, because every option here is daemon-wide.
pub(super) fn parse_show_options(a: &Args<'_>) -> Result<MuxCommand, String> {
    reject_leftovers(a, &["-g"])?;
    Ok(MuxCommand::ShowOptions)
}

/// The flags that lead a `-t`-targeted line, and the [`shell_split`] words
/// after them: the flags are read only until the first other word or `--`
/// ([`split_leading_flags`]), so a key, name, or value spelled `-t` (or a
/// quoted `'-t'`) is that word rather than the target flag.
fn target_then_words<'a>(a: &Args<'a>) -> Result<(LeadingFlags<'a>, Vec<String>), String> {
    let lead = split_leading_flags(a.line, a.name, &[LeadingFlag::Valued("-t")])?;
    let words = shell_split(lead.tail);
    Ok((lead, words))
}

/// The required `-t` value [`target_then_words`] read, with
/// [`Args::quoted_flag`]'s wording for an absent or empty one.
fn required_target<'l>(a: &Args<'_>, lead: &'l LeadingFlags<'_>) -> Result<&'l str, String> {
    match lead.value("-t") {
        None => Err(format!("{} requires -t", a.name)),
        Some("") => Err(format!("{}: -t requires a non-empty name", a.name)),
        Some(raw) => Ok(raw),
    }
}

/// `set-option [-t target] <key> <value>`: exactly two positional words.
/// `-t` is accepted and ignored — every option is daemon-wide.
pub(super) fn parse_set_option(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (_, positional) = target_then_words(a)?;
    let [key, value] = positional.as_slice() else {
        return Err(format!("{} requires <key> <value>", a.name));
    };
    Ok(MuxCommand::SetOption {
        key: key.clone(),
        value: value.clone(),
    })
}

/// Reject a variable name no environment can hold (PM-031): empty,
/// containing `=` or NUL, outside the portable grammar
/// `[A-Za-z_][A-Za-z0-9_]*`, or carrying a control character. A name the
/// portable grammar cannot address is useless anyway, and control bytes
/// in a name reach terminals through the child's `env`.
pub(crate) fn validate_env_name(name: &str, command: &str) -> Result<(), String> {
    let portable = !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !portable || name.contains('\0') || name.chars().any(char::is_control) {
        return Err(format!(
            "{command}: invalid environment variable name: {name:?}"
        ));
    }
    Ok(())
}

/// `set-environment -t $N NAME VALUE` or `set-environment -t $N -u NAME`.
/// Flags lead ([`split_leading_flags`]), so a VALUE that is literally `-u`
/// or `-t` stays the value. The words after the flags go through
/// [`shell_split`], so a quoted value may contain spaces; exactly one value
/// word is accepted.
pub(super) fn parse_set_environment(a: &Args<'_>) -> Result<MuxCommand, String> {
    use LeadingFlag::{Bare, Valued};
    let lead = split_leading_flags(a.line, a.name, &[Valued("-t"), Bare("-u")])?;
    let raw = match lead.value("-t") {
        None => return Err(format!("{} requires -t", a.name)),
        Some("") => return Err(format!("{}: -t requires a non-empty name", a.name)),
        Some(raw) => raw,
    };
    let session = Target::parse(raw).map_err(|_| format!("invalid session target: {raw}"))?;
    let unset = lead.has("-u");
    let positional = shell_split(lead.tail);
    let (name, value) = match (unset, positional.as_slice()) {
        (true, [name]) => (name.clone(), None),
        (false, [name, value]) => (name.clone(), Some(value.clone())),
        (true, _) => return Err(format!("{}: -u takes exactly one NAME", a.name)),
        (false, _) => return Err(format!("{} requires NAME VALUE", a.name)),
    };
    validate_env_name(&name, a.name)?;
    if value.as_deref().is_some_and(|v| v.contains('\0')) {
        return Err(format!("{}: value contains NUL", a.name));
    }
    Ok(MuxCommand::SetEnvironment {
        session,
        name,
        value,
    })
}

pub(super) fn parse_list_sessions(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-t", "-F"]);
    reject_leftovers(&a, &[])?;
    Ok(MuxCommand::ListSessions {
        workspace: a.workspace_opt("-t")?,
        format: a.quoted_flag("-F")?,
    })
}

/// `new-workspace [-d] [-n name] [--session-name name]` — create a workspace
/// and, without `-d`, select it.
pub(super) fn parse_new_workspace(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-n", "--session-name"]);
    let name = quoted_name_flag(&a, "-n")?;
    let session_name = quoted_name_flag(&a, "--session-name")?;
    reject_leftovers(&a, &["-d"])?;
    Ok(MuxCommand::NewWorkspace {
        name,
        session_name,
        detached: a.has_flag("-d"),
    })
}

pub(super) fn parse_list_workspaces(_a: &Args<'_>) -> Result<MuxCommand, String> {
    Ok(MuxCommand::ListWorkspaces)
}

pub(super) fn parse_select_workspace(a: &Args<'_>) -> Result<MuxCommand, String> {
    Ok(MuxCommand::SelectWorkspace {
        workspace: a.workspace("-t")?,
    })
}

/// `switch-client [-t <session|window|pane>]` — move the displayed session
/// (tmux's client-session switch; par-mux has one shared display). Bare,
/// it is the read-only query for the displayed session.
pub(super) fn parse_switch_client(a: &Args<'_>) -> Result<MuxCommand, String> {
    // Only `-t` exists: tmux's other switch-client flags (-n/-p/-l/…) must
    // fail loudly, not silently degrade into the read-only query.
    let rest = a.line.trim_start().strip_prefix(a.name).unwrap_or_default();
    let mut pos = a.line.len() - rest.len();
    while let Some((_, end, word)) = next_shell_word(a.line, pos) {
        pos = end;
        if word != "-t" {
            return Err(format!("{}: unexpected argument {word:?}", a.name));
        }
        if let Some((_, value_end, _)) = next_shell_word(a.line, pos) {
            pos = value_end;
        }
    }
    Ok(MuxCommand::SwitchClient {
        target: a.any_target_opt("-t", "session")?,
    })
}

/// `rename-workspace -t +N <name>` — the same single-name grammar
/// `rename-session` uses (shell_split, exactly one name word).
pub(super) fn parse_rename_workspace(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (lead, mut positional) = target_then_words(a)?;
    let raw = required_target(a, &lead)?;
    let workspace = Target::parse(raw).map_err(|_| format!("invalid workspace target: {raw}"))?;
    match positional.len() {
        0 => Err("rename-workspace requires a new name".to_string()),
        1 => {
            refuse_id_lookalike(a.name, &positional[0])?;
            Ok(MuxCommand::RenameWorkspace {
                workspace,
                name: positional.remove(0),
            })
        }
        _ => Err("rename-workspace takes exactly one name".to_string()),
    }
}

/// `set-workspace-respawn -t +N [on|off|toggle]` — at most one value
/// word; none is the query form.
pub(super) fn parse_set_workspace_respawn(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (lead, positional) = target_then_words(a)?;
    let raw = required_target(a, &lead)?;
    let workspace = Target::parse(raw).map_err(|_| format!("invalid workspace target: {raw}"))?;
    let change = match positional.as_slice() {
        [] => None,
        [value] => Some(match value.as_str() {
            "on" => RespawnChange::On,
            "off" => RespawnChange::Off,
            "toggle" => RespawnChange::Toggle,
            other => {
                return Err(format!(
                    "set-workspace-respawn: expected on, off, or toggle, got {other:?}"
                ))
            }
        }),
        _ => return Err("set-workspace-respawn takes at most one value".to_string()),
    };
    Ok(MuxCommand::SetWorkspaceRespawn { workspace, change })
}

/// `set-exit-action -t +N [remove|hold|shell]` — at most one value
/// word; none is the query form.
pub(super) fn parse_set_exit_action(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (lead, positional) = target_then_words(a)?;
    let raw = required_target(a, &lead)?;
    let workspace = Target::parse(raw).map_err(|_| format!("invalid workspace target: {raw}"))?;
    let action = match positional.as_slice() {
        [] => None,
        [value] => Some(crate::mux::config::ExitAction::parse(value).ok_or_else(|| {
            format!("set-exit-action: expected remove, hold, or shell, got {value:?}")
        })?),
        _ => return Err("set-exit-action takes at most one value".to_string()),
    };
    Ok(MuxCommand::SetExitAction { workspace, action })
}

/// `set-workspace-restore-policy -t +N [start-command|agent-resume|none]`
/// — at most one value word; none is the query form.
pub(super) fn parse_set_workspace_restore_policy(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (lead, positional) = target_then_words(a)?;
    let raw = required_target(a, &lead)?;
    let workspace = Target::parse(raw).map_err(|_| format!("invalid workspace target: {raw}"))?;
    let policy = match positional.as_slice() {
        [] => None,
        [value] => Some(
            crate::mux::config::RestorePolicy::parse(value).ok_or_else(|| {
                format!(
                    "set-workspace-restore-policy: expected start-command, agent-resume, or none, got {value:?}"
                )
            })?,
        ),
        _ => {
            return Err(
                "set-workspace-restore-policy takes at most one value".to_string(),
            )
        }
    };
    Ok(MuxCommand::SetWorkspaceRestorePolicy { workspace, policy })
}

/// `kill-workspace -t +N [-g]`.
pub(super) fn parse_kill_workspace(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-t"]);
    Ok(MuxCommand::KillWorkspace {
        workspace: a.workspace("-t")?,
        group: a.has_flag("-g"),
    })
}

pub(super) fn parse_kill_server(_a: &Args<'_>) -> Result<MuxCommand, String> {
    Ok(MuxCommand::KillServer)
}

/// `rename-session -t $N <name>`. The name goes through [`shell_split`],
/// so a quoted name may contain spaces; exactly one name word is accepted
/// (the same grammar `set-environment` uses for its value).
pub(super) fn parse_rename_session(a: &Args<'_>) -> Result<MuxCommand, String> {
    let (lead, mut positional) = target_then_words(a)?;
    let raw = required_target(a, &lead)?;
    let session = Target::parse(raw).map_err(|_| format!("invalid session target: {raw}"))?;
    match positional.len() {
        0 => Err("rename-session requires a new name".to_string()),
        1 => {
            refuse_id_lookalike(a.name, &positional[0])?;
            Ok(MuxCommand::RenameSession {
                session,
                name: positional.remove(0),
            })
        }
        _ => Err("rename-session takes exactly one name".to_string()),
    }
}

/// `kill-session -t $N`.
pub(super) fn parse_kill_session(a: &Args<'_>) -> Result<MuxCommand, String> {
    // tmux's `-a` kills every OTHER session: dropping it would kill the target.
    let a = a.with_value_flags(&["-t"]);
    reject_leftovers(&a, &[])?;
    let session = a
        .session("-t")?
        .ok_or_else(|| format!("{} requires -t", a.name))?;
    Ok(MuxCommand::KillSession { session })
}
