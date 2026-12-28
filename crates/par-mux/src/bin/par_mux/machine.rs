//! The `--machine` relay and the `machine` subcommand handlers: the SSH
//! thin client's two halves. The profiles live in `[machines.<label>]`
//! (see `mux::machine_config`); ssh owns every credential.

use std::process::ExitCode;

use par_mux::mux::config::{config_file_path, MachineProfile};
use par_mux::mux::machine_config::{
    machines_from, remove_machine, rename_machine, set_machine, ssh_relay_command, Machines,
};

use super::{Cli, MachineArgs, MachineCommand, Sub};

/// The config file's path for machine edits — resolved the same way every
/// other config read resolves it (the `PAR_MUX_CONFIG` override included).
fn config_path_or_err() -> Result<std::path::PathBuf, String> {
    config_file_path().ok_or_else(|| "no config file location resolves on this machine".to_string())
}

/// `par-mux machine <VERB>`. Errors print to stderr and exit 2; every
/// success is one line on stdout.
pub(super) fn run_machine_command(args: MachineArgs) -> ExitCode {
    match run_machine(args.command) {
        Ok(output) => super::runners::emit_stdout(&output),
        Err(err) => {
            eprintln!("par-mux: {err}");
            ExitCode::from(2)
        }
    }
}

/// The config text, empty when there is no file. Any other read failure is an
/// error: the caller must not take it for a config with nothing in it.
fn config_text(path: &std::path::Path) -> Result<String, String> {
    match par_mux::mux::config::read_config_text(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// The machines in `text`, with a warning for each damaged entry other than
/// `named`, whose reason the verb reports itself.
fn load_machines(text: &str, named: Option<&str>) -> Result<Machines, String> {
    let machines = machines_from(text)?;
    for (label, why) in &machines.bad {
        if Some(label.as_str()) != named {
            eprintln!("par-mux: warning: {why}");
        }
    }
    Ok(machines)
}

/// The usable profile saved under `label`.
fn lookup<'a>(machines: &'a Machines, label: &str) -> Result<&'a MachineProfile, String> {
    if let Some(why) = machines.bad.get(label) {
        return Err(why.clone());
    }
    machines
        .good
        .get(label)
        .ok_or_else(|| unknown(label, &machines.good))
}

fn run_machine(command: MachineCommand) -> Result<String, String> {
    let path = config_path_or_err()?;
    let text = config_text(&path)?;
    match command {
        MachineCommand::Add {
            target,
            label,
            session,
        } => {
            refuse_option_target(&target)?;
            let label = label.unwrap_or_else(|| default_label(&target));
            let profile = MachineProfile {
                target: target.clone(),
                session,
                enabled: true,
            };
            load_machines(&text, Some(&label))?;
            write_config(&path, &set_machine(&text, &label, &profile)?)?;
            Ok(format!("machine {label} saved: {target}\n"))
        }
        MachineCommand::List => {
            let machines = load_machines(&text, None)?;
            if machines.good.is_empty() {
                return Ok("no saved machines; add one with par-mux machine add <target>\n".into());
            }
            let mut out = String::new();
            for (label, profile) in &machines.good {
                out.push_str(&list_row(label, profile));
            }
            Ok(out)
        }
        MachineCommand::Remove { label } => {
            let machines = load_machines(&text, Some(&label))?;
            if !machines.bad.contains_key(&label) {
                lookup(&machines, &label)?;
            }
            write_config(&path, &remove_machine(&text, &label)?)?;
            Ok(format!("machine {label} removed\n"))
        }
        MachineCommand::Rename { label, to } => {
            lookup(&load_machines(&text, Some(&label))?, &label)?;
            write_config(&path, &rename_machine(&text, &label, &to)?)?;
            Ok(format!("machine {label} renamed to {to}\n"))
        }
        MachineCommand::Enable { label } => set_enabled(&text, &path, &label, true),
        MachineCommand::Disable { label } => set_enabled(&text, &path, &label, false),
    }
}

/// A target starting with `-` would be parsed by ssh as an option, and any
/// whitespace or control character would break `machine list`'s
/// one-line-per-machine contract (PM-036) — a target is a single argv word
/// (user@host, an alias, or the documented host:port shapes).
fn refuse_option_target(target: &str) -> Result<(), String> {
    if target.starts_with('-') {
        return Err(format!(
            "machine target {target:?} begins with '-', which ssh would read as an option"
        ));
    }
    if target.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "machine targets are one word (user@host, an alias, or host:port); whitespace \
             and control characters are refused: {target:?}"
        ));
    }
    Ok(())
}

/// One `machine list` row in the column order the verb's help documents:
/// `label  target  session  enabled|disabled`.
fn list_row(label: &str, profile: &MachineProfile) -> String {
    let session = profile.session.as_deref().unwrap_or("-");
    let state = if profile.enabled {
        "enabled"
    } else {
        "disabled"
    };
    format!("{label}  {}  {session}  {state}\n", profile.target)
}

fn set_enabled(
    text: &str,
    path: &std::path::Path,
    label: &str,
    enabled: bool,
) -> Result<String, String> {
    let machines = load_machines(text, Some(label))?;
    let mut profile = lookup(&machines, label)?.clone();
    profile.enabled = enabled;
    write_config(path, &set_machine(text, label, &profile)?)?;
    Ok(format!(
        "machine {label} {}\n",
        if enabled { "enabled" } else { "disabled" }
    ))
}

fn write_config(path: &std::path::Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    par_mux::mux::integrations::save_config_atomic(path, contents)
        .map_err(|err| format!("{}: {err}", path.display()))
}

fn unknown(label: &str, machines: &std::collections::BTreeMap<String, MachineProfile>) -> String {
    let known: Vec<&str> = machines.keys().map(String::as_str).collect();
    if known.is_empty() {
        format!("no saved machine {label:?} (none are saved yet)")
    } else {
        format!("no saved machine {label:?} (known: {})", known.join(", "))
    }
}

/// The host part of an ssh target — `user@host:port` → `host` — as the
/// default label for `machine add`.
fn default_label(target: &str) -> String {
    // Strip `:port` only when it is exactly one colon plus digits — an
    // IPv6 literal or a malformed target keeps its full spelling.
    let without_port = target.rsplit_once(':').map_or(target, |(host, port)| {
        if !port.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) && !host.contains(':') {
            host
        } else {
            target
        }
    });
    let host = without_port
        .rsplit_once('@')
        .map_or(without_port, |(_, host)| host);
    if host.is_empty() {
        target.to_string()
    } else {
        host.to_string()
    }
}

/// The `--machine <LABEL>` relay: re-run this invocation on the machine's
/// host through ssh. The relayed command line is the original argv minus
/// the binary name and the `--machine` pair, so every flag crosses
/// verbatim; `attach` forces `--mode passthrough` (the render TUI needs a
/// local terminal driver; the passthrough client under `ssh -tt` is the
/// thin client) and, naming no target, gets the machine's saved session.
/// One-shot commands run under `BatchMode=yes`: a scripted relay fails fast
/// instead of hanging on a prompt.
pub(super) fn run_machine_relay(label: &str, cli: &Cli) -> ExitCode {
    match machine_relay(label, cli) {
        Ok(mut child) => match child.wait() {
            Ok(status) => match status.code() {
                Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                None => ExitCode::FAILURE,
            },
            Err(err) => {
                eprintln!("par-mux: ssh relay failed: {err}");
                ExitCode::from(2)
            }
        },
        Err(err) => {
            eprintln!("par-mux: {err}");
            ExitCode::from(2)
        }
    }
}

/// The local-only verbs and flags have no remote meaning; they are refused up
/// front with the reason instead of a confusing remote error.
fn refuse_local_only(cli: &Cli) -> Result<(), String> {
    let mut foreground = cli.foreground;
    let verb = match &cli.sub {
        Some(Sub::Update(_)) => {
            return Err("update manages the machine it runs on; ssh in and run it there".into())
        }
        Some(Sub::Restart(_)) => Some("restart"),
        Some(Sub::Config(_)) => Some("config"),
        Some(Sub::Machine(_)) => Some("machine"),
        Some(Sub::Start(args)) => {
            foreground |= args.foreground;
            None
        }
        _ => None,
    };
    let flag = [
        (cli.gen_config, "--gen-config"),
        (cli.install_agent_hooks, "--install-agent-hooks"),
        (cli.uninstall_agent_hooks, "--uninstall-agent-hooks"),
        (cli.install_agent_extensions, "--install-agent-extensions"),
        (
            cli.uninstall_agent_extensions,
            "--uninstall-agent-extensions",
        ),
        (cli.install_skill, "--install-skill"),
        (cli.agent_hooks_status, "--agent-hooks-status"),
        (cli.integration_status, "--integration-status"),
        (cli.heal_agent_hooks, "--heal-agent-hooks"),
        (foreground, "--foreground"),
        (cli.restart, "--restart"),
    ]
    .into_iter()
    .find_map(|(given, name)| given.then_some(name));
    match verb.or(flag) {
        Some(word) => Err(format!(
            "{word} manages this machine; it does not relay over --machine"
        )),
        None => Ok(()),
    }
}

fn machine_relay(label: &str, cli: &Cli) -> Result<std::process::Child, String> {
    refuse_local_only(cli)?;

    let path = config_path_or_err()?;
    let machines = load_machines(&config_text(&path)?, Some(label))?;
    let profile = lookup(&machines, label)?;

    // PM-020: lossy argv — see main's args_os note.
    let mut raw = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned());
    let mut relayed = Vec::new();
    while let Some(arg) = raw.next() {
        if arg == "--machine" {
            raw.next();
            continue;
        }
        if arg.strip_prefix("--machine=") == Some(label) {
            continue;
        }
        relayed.push(arg);
    }
    let mut interactive = false;
    if let Some(Sub::Attach(attach)) = &cli.sub {
        interactive = true;
        let mut extra = Vec::new();
        if attach.target.is_none() {
            if let Some(session) = &profile.session {
                extra.extend(["-t".to_string(), session.clone()]);
            }
        }
        // The thin client rides passthrough; an explicit --mode wins.
        if attach.mode.is_none() {
            extra.extend(["--mode".to_string(), "passthrough".to_string()]);
        }
        // Behind a `--`, they would be read as positionals.
        let end = relayed
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(relayed.len());
        relayed.splice(end..end, extra);
    }

    let command = ssh_relay_command(&profile.target, &relayed, interactive);
    std::process::Command::new(&command[0])
        .args(&command[1..])
        .spawn()
        .map_err(|err| format!("cannot run ssh (is it installed?): {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_rows_follow_the_documented_column_order() {
        let profile = MachineProfile {
            target: "user@127.0.0.1".to_string(),
            session: Some("work".to_string()),
            enabled: true,
        };
        assert_eq!(
            list_row("box", &profile),
            "box  user@127.0.0.1  work  enabled\n"
        );
    }

    #[test]
    fn add_refuses_a_target_ssh_would_read_as_an_option() {
        let err = refuse_option_target("-oFoo=bar").unwrap_err();
        assert!(err.contains("-oFoo=bar"), "{err}");
        assert!(refuse_option_target("user@host").is_ok());
    }

    /// PM-036: whitespace and control characters break `machine list`'s
    /// one-line-per-machine contract; the target is one argv word.
    #[test]
    fn add_refuses_targets_with_whitespace_or_control_characters() {
        let err = refuse_option_target("a\nb").unwrap_err();
        assert!(err.contains("one word"), "{err}");
        assert!(refuse_option_target("x -oFoo=bar").is_err());
        assert!(refuse_option_target("a\u{7}b").is_err());
        // The documented shapes stay legal.
        for target in ["user@host", "myalias", "host:2222", "[::1]:2200"] {
            assert!(refuse_option_target(target).is_ok(), "{target}");
        }
    }

    #[test]
    fn labels_default_to_the_target_host() {
        assert_eq!(default_label("paul@10.0.0.4:2222"), "10.0.0.4");
        assert_eq!(default_label("lab"), "lab");
        assert_eq!(default_label("paul@lab"), "lab");
        assert_eq!(default_label("host:port:weird"), "host:port:weird");
    }
}
