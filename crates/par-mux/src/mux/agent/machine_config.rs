//! Saved machines (herdr's machine parity, the thin slice): SSH profiles
//! under `[machines.<label>]` and the ssh invocation a `--machine` relay
//! runs. Credentials never enter the file — the user's ssh config, agent,
//! and askpass own authentication.
//!
//! The config edits are surgical (`toml_edit`), the same comment-preserving
//! discipline the attach settings writer uses: an existing entry is edited in
//! place, so its comments and unknown keys stay, and every other line is left
//! byte-equal.

use std::collections::BTreeMap;

use crate::mux::config::MachineProfile;
use crate::mux::toml_comments::{carry_comments, set_apart_comments};

/// The `[machines]` entries `text` declares.
#[derive(Debug, Default)]
pub struct Machines {
    /// The usable entries, label → profile.
    pub good: BTreeMap<String, MachineProfile>,
    /// The damaged entries, label → why it is unusable.
    pub bad: BTreeMap<String, String>,
}

/// The machines `text` declares. A damaged entry costs only itself; `Err` is
/// a file that does not parse or a `machines` that is not a table.
pub fn machines_from(text: &str) -> Result<Machines, String> {
    let doc = parse(text)?;
    let mut machines = Machines::default();
    let Some(table) = doc.get("machines") else {
        return Ok(machines);
    };
    let table = table
        .as_table_like()
        .ok_or_else(|| "config.toml's `machines` is not a table".to_string())?;
    for (label, value) in table.iter() {
        match profile_from(label, value) {
            Ok(profile) => {
                machines.good.insert(label.to_string(), profile);
            }
            Err(why) => {
                machines.bad.insert(label.to_string(), why);
            }
        }
    }
    Ok(machines)
}

fn profile_from(label: &str, value: &toml_edit::Item) -> Result<MachineProfile, String> {
    let item = value
        .as_table_like()
        .ok_or_else(|| format!("machine `{label}` is not a table"))?;
    let field = |name: &str| -> Option<String> {
        item.get(name)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };
    Ok(MachineProfile {
        target: field("target").ok_or_else(|| format!("machine `{label}` has no target"))?,
        session: field("session"),
        enabled: item
            .get("enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
    })
}

fn parse(text: &str) -> Result<toml_edit::DocumentMut, String> {
    text.parse()
        .map_err(|err| format!("config.toml does not parse: {err}"))
}

fn check_label(label: &str) -> Result<(), String> {
    if label.is_empty() || !label.chars().all(is_label_char) {
        return Err(format!(
            "machine labels are letters, digits, dashes, dots, and underscores: {label:?}"
        ));
    }
    Ok(())
}

/// `text` with `[machines.<label>]` upserted to `profile`. An existing entry
/// is edited where its values differ; everything else, comments and unknown
/// keys included, stays. `Err` names a parse failure; the caller writes
/// nothing then.
pub fn set_machine(text: &str, label: &str, profile: &MachineProfile) -> Result<String, String> {
    check_label(label)?;
    let mut doc = parse(text)?;
    let machines = doc
        .entry("machines")
        .or_insert_with(|| {
            let mut table = toml_edit::Table::new();
            table.set_implicit(true);
            toml_edit::Item::Table(table)
        })
        .as_table_like_mut()
        .ok_or_else(|| "config.toml's `machines` is not a table".to_string())?;
    match machines
        .get_mut(label)
        .and_then(|item| item.as_table_like_mut())
    {
        Some(entry) => edit_entry(entry, profile),
        None => {
            let mut table = toml_edit::Table::new();
            edit_entry(&mut table, profile);
            machines.insert(label, toml_edit::Item::Table(table));
        }
    }
    Ok(doc.to_string())
}

fn edit_entry(entry: &mut dyn toml_edit::TableLike, profile: &MachineProfile) {
    set_string(entry, "target", &profile.target);
    match profile.session.as_deref() {
        Some(session) => set_string(entry, "session", session),
        None => {
            entry.remove("session");
        }
    }
    let written = entry.get("enabled").map(|item| item.as_bool());
    match (written, profile.enabled) {
        (None, true) => {}
        (Some(Some(current)), wanted) if current == wanted => {}
        (_, true) => {
            entry.remove("enabled");
        }
        (_, false) => set_value(entry, "enabled", false.into()),
    }
}

fn set_string(entry: &mut dyn toml_edit::TableLike, key: &str, new: &str) {
    if entry.get(key).and_then(|item| item.as_str()) != Some(new) {
        set_value(entry, key, new.into());
    }
}

/// `entry[key] = new`, keeping the decor (an inline comment) of a value that
/// was there.
fn set_value(entry: &mut dyn toml_edit::TableLike, key: &str, mut new: toml_edit::Value) {
    match entry.get_mut(key) {
        Some(toml_edit::Item::Value(old)) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        _ => {
            entry.insert(key, toml_edit::Item::Value(new));
        }
    }
}

/// `text` with the `[machines.<from>]` entry moved, as it is written, to
/// `to`. Refused when `to` names another entry, a damaged one included.
pub fn rename_machine(text: &str, from: &str, to: &str) -> Result<String, String> {
    check_label(to)?;
    let mut doc = parse(text)?;
    if from == to {
        return Ok(text.to_string());
    }
    let missing = || format!("no saved machine {from:?}");
    let renamed = |old: &toml_edit::Key| {
        let mut key = toml_edit::Key::new(to);
        *key.leaf_decor_mut() = old.leaf_decor().clone();
        *key.dotted_decor_mut() = old.dotted_decor().clone();
        key
    };
    let taken = || format!("machine {to:?} already exists; remove it first");
    match doc.get_mut("machines") {
        Some(toml_edit::Item::Table(machines)) => {
            if machines.contains_key(to) {
                return Err(taken());
            }
            let (key, item) = machines.remove_entry(from).ok_or_else(missing)?;
            machines.insert_formatted(&renamed(&key), item);
        }
        Some(toml_edit::Item::Value(toml_edit::Value::InlineTable(machines))) => {
            if machines.contains_key(to) {
                return Err(taken());
            }
            let (key, value) = machines.remove_entry(from).ok_or_else(missing)?;
            machines.insert_formatted(&renamed(&key), value);
        }
        _ => return Err(missing()),
    }
    Ok(doc.to_string())
}

/// `text` with `[machines.<label>]` removed; unchanged (`Ok(text)`) when
/// the machine never existed. Comments a blank line sets apart from a removed
/// header stay in the file.
pub fn remove_machine(text: &str, label: &str) -> Result<String, String> {
    let mut doc = parse(text)?;
    let mut kept = Vec::new();
    if let Some(machines) = doc.get_mut("machines") {
        let entry = machines
            .as_table()
            .and_then(|table| table.get(label))
            .and_then(toml_edit::Item::as_table)
            .and_then(set_apart_comments);
        // An explicit `[machines]` header goes with its last entry.
        let header = machines
            .as_table()
            .filter(|table| !table.is_implicit())
            .and_then(set_apart_comments);
        if let Some(table) = machines.as_table_like_mut() {
            table.remove(label);
            let empty = table.is_empty();
            kept.extend(entry);
            if empty {
                doc.remove("machines");
                kept.extend(header);
            }
        }
    }
    // Carried as one block, in the order they stood.
    kept.sort_by_key(|(_, position)| *position);
    if let Some(&(_, position)) = kept.last() {
        let block: String = kept.into_iter().map(|(comments, _)| comments).collect();
        carry_comments(&mut doc, &block, position);
    }
    Ok(doc.to_string())
}

fn is_label_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')
}

/// Quote one word for a shell that is not ours to pick: the remote login
/// shell openssh runs a relayed command through, or the shell of a pane.
pub fn shell_quote(word: &str) -> String {
    crate::mux::foreground::quote_for_shell(word)
}

/// Split a documented `host:port` target into the ssh host and an optional
/// explicit port (PM-035): the help text documents `host:port`, but ssh
/// takes the port through `-p` — passed verbatim, `localhost:2222` became
/// a DNS name. The rules apply to the host behind the last `@`, and the
/// user part goes back in front of it. Bracketed IPv6 loses its brackets,
/// with or without a `:port`; otherwise a LAST colon whose suffix is all
/// digits splits only when the host part carries no other colon, so
/// unbracketed IPv6 literals (`::1`) and plain aliases pass through
/// untouched.
fn split_target_port(target: &str) -> (String, Option<&str>) {
    let at = target.rfind('@').map_or(0, |at| at + 1);
    let (user, host) = target.split_at(at);
    let (host, port) = split_host_port(host);
    (format!("{user}{host}"), port)
}

fn split_host_port(target: &str) -> (&str, Option<&str>) {
    let is_port = |s: &str| !s.is_empty() && s.len() <= 5 && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = target.strip_prefix('[') {
        if let Some(close) = rest.find(']') {
            // ssh's command line takes a bare address: unbracket the host.
            let host = &target[1..close + 1];
            let after = &target[close + 2..];
            if after.is_empty() {
                return (host, None);
            }
            if let Some(port) = after.strip_prefix(':') {
                if is_port(port) {
                    return (host, Some(port));
                }
            }
        }
        return (target, None);
    }
    if let Some(colon) = target.rfind(':') {
        let (host, port) = (&target[..colon], &target[colon + 1..]);
        if is_port(port) && !host.contains(':') {
            return (host, Some(port));
        }
    }
    (target, None)
}

/// Refuse a target ssh would read as an option: one starting with `-`, as
/// written or as the word [`ssh_relay_command`] passes once the brackets are
/// gone. Whitespace and control characters are refused too, since they would
/// break `machine list`'s one-line-per-machine contract (PM-036): a target
/// is a single argv word (user@host, an alias, or the documented host:port
/// shapes).
pub fn refuse_option_target(target: &str) -> Result<(), String> {
    if target.starts_with('-') || split_target_port(target).0.starts_with('-') {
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

/// The ssh invocation a `--machine <label>` relay runs: `ssh` with
/// non-interactive auth for one-shot commands, a forced pty for attach
/// (the remote passthrough client needs a terminal to raw; ssh then owns
/// the local terminal's raw mode), the profile's target — with the
/// documented `host:port` shape split into `-p` (PM-035) — and the par-mux
/// command line rebuilt from the relayed arguments.
pub fn ssh_relay_command(target: &str, relayed_args: &[String], interactive: bool) -> Vec<String> {
    let mut command = vec!["ssh".to_string()];
    if interactive {
        command.push("-tt".to_string());
    } else {
        // A scripted relay must fail fast rather than hang on a prompt:
        // credentials live with the user's ssh agent/config, and a
        // missing key is an error, not a password question. PM-011: a
        // host that accepts TCP but never speaks would otherwise hang the
        // one-shot relay forever — bound the connect and the liveness
        // probes (attach keeps ssh's own defaults: an interactive session
        // may legitimately wait).
        command.extend(["-o".to_string(), "BatchMode=yes".to_string()]);
        command.extend(["-o".to_string(), "ConnectTimeout=10".to_string()]);
        command.extend(["-o".to_string(), "ServerAliveInterval=5".to_string()]);
        command.extend(["-o".to_string(), "ServerAliveCountMax=2".to_string()]);
    }
    // PM-035: the documented host:port shape rides ssh's -p flag.
    let (host, port) = split_target_port(target);
    if let Some(port) = port {
        command.extend(["-p".to_string(), port.to_string()]);
    }
    command.push(host);
    let mut remote = String::from("par-mux");
    for arg in relayed_args {
        remote.push(' ');
        remote.push_str(&shell_quote(arg));
    }
    command.push(remote);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_round_trip_preserves_comments_and_neighbors() {
        let original = "# paul's config\n[client]\nprefix = \"C-a\"\n\n# the lab box\n[machines]\n[machines.lab]\ntarget = \"paul@10.0.0.4\"\n";
        let updated = set_machine(
            original,
            "lab",
            &MachineProfile {
                target: "paul@10.0.0.5".into(),
                session: Some("main".into()),
                enabled: true,
            },
        )
        .unwrap();
        assert!(updated.contains("# paul's config"));
        assert!(updated.contains("# the lab box"));
        assert!(updated.contains("prefix = \"C-a\""));
        assert!(updated.contains("target = \"paul@10.0.0.5\""));
        assert!(updated.contains("session = \"main\""));
        assert!(!updated.contains("enabled"));

        let machines = machines_from(&updated).unwrap().good;
        assert_eq!(
            machines.get("lab"),
            Some(&MachineProfile {
                target: "paul@10.0.0.5".into(),
                session: Some("main".into()),
                enabled: true,
            })
        );
    }

    #[test]
    fn a_disabled_machine_round_trips_and_lists() {
        let text = set_machine(
            "",
            "off",
            &MachineProfile {
                target: "host".into(),
                session: None,
                enabled: false,
            },
        )
        .unwrap();
        let machines = machines_from(&text).unwrap().good;
        assert_eq!(machines.get("off").map(|m| m.enabled), Some(false));
    }

    #[test]
    fn remove_prunes_the_machine_and_the_empty_table() {
        let text = set_machine(
            "",
            "gone",
            &MachineProfile {
                target: "h".into(),
                session: None,
                enabled: true,
            },
        )
        .unwrap();
        let removed = remove_machine(&text, "gone").unwrap();
        assert!(!removed.contains("machines"));
        assert!(machines_from(&removed).unwrap().good.is_empty());
        // Removing an absent machine is a no-op, not an error.
        assert_eq!(remove_machine(&removed, "gone").unwrap(), removed);
    }

    /// r5-daemon-05: comments a blank line sets apart from a header are about
    /// the file and outlive the profile; a comment on the header goes with it.
    #[test]
    fn remove_keeps_the_comments_a_blank_line_sets_apart() {
        const FILE: &str = "# file header\n\n";
        const LAB: &str = "# about lab\n[machines.lab]\ntarget = \"h1\"\n";
        const BOX: &str = "[machines.box]\ntarget = \"h2\"\n";
        const CLIENT: &str = "# client note\n[client]\nmode = \"render\"\n";
        for text in [
            format!("{FILE}{LAB}\n{BOX}\n{CLIENT}"),
            format!("{BOX}\n{FILE}{LAB}\n{CLIENT}"),
            format!("{BOX}\n{CLIENT}\n{FILE}{LAB}"),
            format!("{FILE}{LAB}\n{CLIENT}"),
            format!("{FILE}{LAB}"),
            format!("{FILE}# about machines\n[machines]\n{LAB}\n{CLIENT}"),
        ] {
            let out = remove_machine(&text, "lab").unwrap();
            assert_eq!(
                out.matches("# file header").count(),
                1,
                "{text:?} -> {out:?}"
            );
            assert!(!out.contains("# about"), "{text:?} -> {out:?}");
            assert!(!out.contains("lab"), "{text:?} -> {out:?}");
            assert_eq!(
                out.contains("# client note"),
                text.contains("# client note"),
                "{out:?}"
            );
            out.parse::<toml_edit::DocumentMut>().unwrap();
        }
        // The header of an emptied [machines] table has comments of its own.
        let text = format!("# file header\n\n[machines]\n\n# set apart\n\n{LAB}\n{CLIENT}");
        let out = remove_machine(&text, "lab").unwrap();
        let at = |needle: &str| {
            out.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {out:?}"))
        };
        assert!(at("# file header") < at("# set apart"), "{out:?}");
        assert!(at("# set apart") < at("[client]"), "{out:?}");
    }

    #[test]
    fn odd_labels_are_refused() {
        assert!(set_machine(
            "",
            "bad label",
            &MachineProfile {
                target: "h".into(),
                session: None,
                enabled: true
            }
        )
        .is_err());
    }

    /// PM-011: a one-shot relay bounds the connect (ConnectTimeout) and
    /// the host's liveness (ServerAlive*), so a TCP-accepting but silent
    /// host fails the relay inside ~15 s instead of hanging forever;
    /// attach stays on ssh's own defaults.
    #[test]
    fn one_shot_relays_carry_connect_and_liveness_timeouts() {
        let argv = ssh_relay_command("paul@host", &["--cmd".into(), "version".into()], false);
        for flag in [
            "BatchMode=yes",
            "ConnectTimeout=10",
            "ServerAliveInterval=5",
            "ServerAliveCountMax=2",
        ] {
            assert!(
                argv.windows(2).any(|w| w[0] == "-o" && w[1] == flag),
                "missing -o {flag} in {argv:?}"
            );
        }
        let attach_argv = ssh_relay_command("lab", &["attach".into()], true);
        assert!(
            !attach_argv.contains(&"ConnectTimeout=10".to_string()),
            "attach keeps ssh's own connect defaults"
        );
    }

    /// PM-035: the documented `host:port` shape rides ssh's `-p` flag —
    /// passed verbatim, `localhost:2222` became a DNS name.
    #[test]
    fn a_documented_host_port_target_splits_into_dash_p() {
        let cmd = ssh_relay_command("localhost:2222", &[], false);
        let pos = cmd.iter().position(|arg| arg == "-p").expect("port flag");
        assert_eq!(cmd[pos + 1], "2222");
        assert_eq!(cmd[pos + 2], "localhost");
        // user@host:port splits the same way.
        let cmd = ssh_relay_command("paul@lab:2200", &[], false);
        let pos = cmd.iter().position(|arg| arg == "-p").expect("port flag");
        assert_eq!(cmd[pos + 1], "2200");
        assert_eq!(cmd[pos + 2], "paul@lab");
    }

    /// PM-035: bracketed IPv6 with a port splits and unbrackets; an
    /// unbracketed IPv6 literal, an alias, and a non-numeric suffix pass
    /// through verbatim.
    #[test]
    fn ipv6_and_alias_targets_keep_their_verbatim_shapes() {
        let cmd = ssh_relay_command("[::1]:2200", &[], false);
        let pos = cmd.iter().position(|arg| arg == "-p").expect("port flag");
        assert_eq!(cmd[pos + 1], "2200");
        assert_eq!(cmd[pos + 2], "::1");
        for target in ["::1", "myalias", "host:abc"] {
            let cmd = ssh_relay_command(target, &[], false);
            assert!(!cmd.contains(&"-p".to_string()), "{target} must not split");
            assert_eq!(cmd.iter().position(|arg| arg == target), Some(9));
        }
    }

    /// r3-daemon-06: the bracket and port rules apply to the host behind
    /// `user@`, and ssh never sees the brackets.
    #[test]
    fn bracketed_addresses_split_behind_a_user() {
        for (target, host, port) in [
            ("user@[::1]:2222", "user@::1", Some("2222")),
            ("user@[::1]", "user@::1", None),
            ("[::1]", "::1", None),
            ("a@b@[::1]:22", "a@b@::1", Some("22")),
        ] {
            let cmd = ssh_relay_command(target, &[], false);
            let mut tail = Vec::new();
            if let Some(port) = port {
                tail.extend(["-p", port]);
            }
            tail.extend([host, "par-mux"]);
            assert_eq!(cmd[9..], tail, "{target}");
        }
    }

    #[test]
    fn add_refuses_a_target_ssh_would_read_as_an_option() {
        let err = refuse_option_target("-oFoo=bar").unwrap_err();
        assert!(err.contains("-oFoo=bar"), "{err}");
        assert!(refuse_option_target("[-oFoo=bar]:22").is_err());
        assert!(refuse_option_target("[-x]").is_err());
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
    fn relay_commands_quote_for_the_remote_shell() {
        assert_eq!(
            ssh_relay_command(
                "paul@host",
                &["--cmd".into(), "send-keys -t %0 hi there".into()],
                false
            ),
            vec![
                "ssh".to_string(),
                "-o".to_string(),
                "BatchMode=yes".to_string(),
                "-o".to_string(),
                "ConnectTimeout=10".to_string(),
                "-o".to_string(),
                "ServerAliveInterval=5".to_string(),
                "-o".to_string(),
                "ServerAliveCountMax=2".to_string(),
                "paul@host".to_string(),
                "par-mux --cmd 'send-keys -t %0 hi there'".to_string(),
            ]
        );
        let interactive =
            ssh_relay_command("lab", &["attach".into(), "-t".into(), "a b".into()], true);
        assert_eq!(interactive[1], "-tt");
        assert_eq!(interactive[3], "par-mux attach -t 'a b'");
        assert_eq!(shell_quote("plain-arg.txt"), "plain-arg.txt");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    /// fish reads `\\` and `\'` as escapes inside single quotes, so no
    /// backslash may stay inside them.
    #[test]
    fn shell_quote_keeps_backslashes_out_of_the_quotes() {
        assert_eq!(shell_quote(r#"a\b"#), r#"'a'\\'b'"#);
        assert_eq!(shell_quote(r#"\'"#), r#"''\\''\'''"#);
        assert_eq!(shell_quote("=ls"), "'=ls'");
        assert_eq!(shell_quote("%self"), "'%self'");
        assert_eq!(shell_quote("a=%b"), "a=%b");
    }

    /// Every word arrives unchanged in sh, and in fish where installed.
    #[cfg(unix)]
    #[test]
    fn shell_quote_round_trips_through_real_shells() {
        let words = [
            r#"a\b"#,
            r#"\"#,
            r#"\\"#,
            "'",
            r#"\'"#,
            r#"don\'t; echo INJECTED; echo \'x"#,
            "=ls",
            "%self",
            "$HOME a",
            "",
        ];
        for shell in ["sh", "fish"] {
            for word in words {
                let script = format!("printf %s {}", shell_quote(word));
                let output = match std::process::Command::new(shell)
                    .args(["-c", &script])
                    .output()
                {
                    Ok(output) => output,
                    Err(_) if shell == "fish" => return,
                    Err(err) => panic!("{shell}: {err}"),
                };
                assert_eq!(
                    String::from_utf8_lossy(&output.stdout),
                    word,
                    "{shell}: {script}"
                );
            }
        }
    }
}
