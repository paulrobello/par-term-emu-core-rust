//! The `plugin` subcommand: install (with the trust preview), list,
//! update, remove. Without an explicit `--state-dir` it asks a running
//! daemon for its own state dir through `show-options` (PT-047), so an
//! install lands where the daemon actually loads plugins; with no daemon
//! answering it falls back to the platform default. It never spawns a
//! daemon — the daemon loads the plugins directory at startup and
//! `reload-config` re-reads it.

use std::process::ExitCode;

use par_mux::mux::plugins::{
    parse_manifest, read_installations, write_installations, InstallationRecord, MANIFEST_NAME,
};

use super::{PluginArgs, PluginCommand};

pub(super) fn run_plugin_command(
    args: PluginArgs,
    socket: &std::path::Path,
    socket_named: bool,
) -> ExitCode {
    match run_plugin(args.command, socket, socket_named) {
        Ok(output) => super::runners::emit_stdout(&terminal_safe(&output)),
        Err(err) => {
            eprintln!("par-mux: {}", terminal_safe(&err));
            ExitCode::from(2)
        }
    }
}

/// Plugin output carries third-party text (the manifest, git's stderr, file
/// names), so nothing that drives a terminal leaves this command.
fn terminal_safe(text: &str) -> String {
    par_mux::mux::strip_controls_keeping_lines(text)
}

/// The plugins directory this CLI's `--state-dir` (else the running
/// daemon's own, else the platform default) resolves — the same base the
/// daemon reads.
fn plugins_dir(socket: &std::path::Path, socket_named: bool) -> Result<std::path::PathBuf, String> {
    // PM-020: argv is bytes; a non-UTF-8 argument elsewhere on the line
    // must not panic this scan (main already made UTF-8 a usage error).
    let mut args = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .peekable();
    let base = loop {
        match args.next() {
            Some(arg) if arg == "--state-dir" => match args.next() {
                Some(dir) => break std::path::PathBuf::from(dir),
                None => return Err("--state-dir needs its value: --state-dir <DIR>".into()),
            },
            Some(arg) => {
                if let Some(dir) = arg.strip_prefix("--state-dir=") {
                    break std::path::PathBuf::from(dir);
                }
            }
            None => {
                // PT-047: without an explicit --state-dir, a running
                // daemon's own state dir is the base whose plugins it
                // actually loads. A socket the operator named must answer:
                // guessing would act on a directory that daemon never reads.
                let answer = match super::runners::daemon_state_dir(socket) {
                    Ok(answer) => answer,
                    Err(err) if socket_named => {
                        return Err(format!(
                            "cannot ask the daemon on {}: {err}",
                            socket.display()
                        ))
                    }
                    Err(_) => None,
                };
                break match answer {
                    Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
                    None if socket_named => {
                        return Err(format!(
                            "no daemon answers on {}; start it, or name its directory \
                             with --state-dir <DIR>",
                            socket.display()
                        ))
                    }
                    _ => par_mux::mux::persist::platform_state_dir(),
                };
            }
        }
    };
    Ok(par_mux::mux::plugins::plugins_dir(&base.join("par-mux")))
}

fn run_plugin(
    command: PluginCommand,
    socket: &std::path::Path,
    socket_named: bool,
) -> Result<String, String> {
    let dir = plugins_dir(socket, socket_named)?;
    match command {
        PluginCommand::Install { source, trust } => install(&dir, &source, trust),
        PluginCommand::List => list(&dir),
        PluginCommand::Remove { name } => remove(&dir, &name),
        PluginCommand::Update { name, trust } => update(&dir, &name, trust),
    }
}

/// A source that names a local path, as that path's absolute form, so the
/// record means the same place from any directory. Symlinks stay as the user
/// chose them. A URL or other remote source stays as typed.
fn resolve_source(source: &str) -> Result<String, String> {
    if source.starts_with("http://")
        || source.starts_with("https://")
        || !std::path::Path::new(source).exists()
    {
        return Ok(source.to_string());
    }
    std::path::absolute(source)
        .map_err(|err| format!("{source}: {err}"))?
        .into_os_string()
        .into_string()
        .map_err(|path| format!("{}: not a UTF-8 path", path.to_string_lossy()))
}

/// Resolve a source to a plugin directory with a manifest: a local
/// directory as-is, a git URL through a depth-1 clone into a temp dir.
fn fetch_source(source: &str) -> Result<(tempfile::TempDir, std::path::PathBuf), String> {
    if source.starts_with("http://") || source.starts_with("https://") || source.ends_with(".git") {
        let temp = tempfile::tempdir().map_err(|err| format!("temp dir: {err}"))?;
        let status = std::process::Command::new("git")
            .arg("clone")
            .arg("--depth")
            .arg("1")
            .arg("--quiet")
            .arg(source)
            .arg(temp.path())
            .status()
            .map_err(|err| format!("git clone {source}: {err}"))?;
        if !status.success() {
            return Err(format!("git clone {source} failed: {status}"));
        }
        // The manifest sits at the clone root or one level down (a repo
        // named for its plugin directory).
        let root = temp.path().to_path_buf();
        if root.join(MANIFEST_NAME).is_file() {
            return Ok((temp, root));
        }
        let mut found = None;
        for entry in std::fs::read_dir(&root)
            .map_err(|err| err.to_string())?
            .flatten()
        {
            if entry.path().join(MANIFEST_NAME).is_file() {
                found = Some(entry.path());
                break;
            }
        }
        found
            .map(|path| (temp, path))
            .ok_or_else(|| format!("{source} carries no {MANIFEST_NAME}"))
    } else {
        let path = std::path::PathBuf::from(source);
        if !path.join(MANIFEST_NAME).is_file() {
            return Err(format!("{} carries no {MANIFEST_NAME}", path.display()));
        }
        Ok((tempfile::tempdir().map_err(|err| err.to_string())?, path))
    }
}

/// The trust preview: source, identity, and every command an event runs —
/// everything the user is about to trust, nothing else.
fn preview(source: &str, manifest: &par_mux::mux::plugins::PluginManifest) -> String {
    // PT-006: manifest free text reaches the operator's terminal here —
    // render it inert (a manifest parsed by the current gate already
    // refuses control characters, but an installed.json record or a
    // manifest written before the gate may not).
    let version = par_mux::mux::strip_controls(&manifest.version);
    let description = par_mux::mux::strip_controls(&manifest.description);
    let mut out = format!(
        "plugin {} v{}\n  source: {}\n",
        manifest.name,
        version,
        // An absolute source carries directory names the user did not type.
        par_mux::mux::strip_controls(source)
    );
    if !manifest.description.is_empty() {
        out.push_str(&format!("  {description}\n"));
    }
    if !manifest.env.is_empty() {
        out.push_str(&format!("  env request: {}\n", manifest.env.join(", ")));
    }
    for hook in &manifest.hooks {
        out.push_str(&format!(
            "  on {} ({} ms): {}\n",
            hook.event,
            hook.effective_timeout_ms(),
            par_mux::mux::strip_controls(&hook.command)
        ));
    }
    out
}

/// A fetched source that passed the manifest gate, not yet trusted.
struct Fetched {
    _keep: tempfile::TempDir,
    dir: std::path::PathBuf,
    /// The manifest text: what the preview shows and the pin covers.
    text: String,
    manifest: par_mux::mux::plugins::PluginManifest,
}

fn fetch(source: &str) -> Result<Fetched, String> {
    let (keep, dir) = fetch_source(source)?;
    let text = std::fs::read_to_string(dir.join(MANIFEST_NAME))
        .map_err(|err| format!("{}: {err}", dir.join(MANIFEST_NAME).display()))?;
    let manifest = parse_manifest(&text)?;
    Ok(Fetched {
        _keep: keep,
        dir,
        text,
        manifest,
    })
}

/// Held while a plugin's directory and `installed.json` change, so that
/// overlapping commands do not lose each other's records. Read the records
/// only after taking it. Released on drop.
fn lock(dir: &std::path::Path) -> Result<std::fs::File, String> {
    par_mux::mux::persist::create_private_dir_all(dir)
        .map_err(|err| format!("{}: {err}", dir.display()))?;
    let path = dir.join(".lock");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&path)
        .and_then(|file| {
            file.lock()?;
            Ok(file)
        })
        .map_err(|err| format!("{}: {err}", path.display()))
}

/// A scratch directory beside the installed plugins. No plugin name starts
/// with a dot, so it never stands for one.
fn scratch(dir: &std::path::Path, what: &str, name: &str) -> Result<std::path::PathBuf, String> {
    let path = dir.join(format!(".{what}-{}-{name}", std::process::id()));
    match std::fs::remove_dir_all(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {err}", path.display()))
        }
        _ => Ok(path),
    }
}

fn rename(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    std::fs::rename(from, to)
        .map_err(|err| format!("{} -> {}: {err}", from.display(), to.display()))
}

/// Record `fetched` as trusted from `source`, replacing any record of its name.
fn record(
    dir: &std::path::Path,
    mut records: Vec<InstallationRecord>,
    fetched: &Fetched,
    source: &str,
) -> Result<(), String> {
    records.retain(|record| record.name != fetched.manifest.name);
    records.push(InstallationRecord {
        name: fetched.manifest.name.clone(),
        version: fetched.manifest.version.clone(),
        source: source.to_string(),
        installed_unix_ms: now_unix_ms(),
        manifest_sha256: Some(par_mux::mux::plugins::manifest_digest(&fetched.text)),
    });
    write_installations(dir, &records)
}

/// Put the copy at `staged` in place as `plugins/<name>` and record it. Any
/// failure leaves the directory and the record as they were.
fn swap_in(
    dir: &std::path::Path,
    staged: &std::path::Path,
    fetched: &Fetched,
    source: &str,
) -> Result<(), String> {
    let name = &fetched.manifest.name;
    let records = read_installations(dir)?;
    let target = dir.join(name);
    let old = scratch(dir, "old", name)?;
    let replaced = target.symlink_metadata().is_ok();
    if replaced {
        rename(&target, &old)?;
    }
    let done = rename(staged, &target).and_then(|()| {
        record(dir, records, fetched, source).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&target);
        })
    });
    if replaced {
        match &done {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&old);
            }
            Err(err) => {
                rename(&old, &target).map_err(|back| {
                    format!("{err}; the old plugin is left in {}: {back}", old.display())
                })?;
            }
        }
    }
    done
}

/// Copy a trusted source into place. `replace` is the update; an install
/// never overwrites a directory.
fn place(
    dir: &std::path::Path,
    fetched: &Fetched,
    source: &str,
    replace: bool,
) -> Result<std::path::PathBuf, String> {
    let name = &fetched.manifest.name;
    let target = dir.join(name);
    let staged = scratch(dir, "staging", name)?;
    copy_tree(&fetched.dir, &staged)?;
    let done = lock(dir).and_then(|_lock| {
        let recorded = read_installations(dir)?
            .iter()
            .any(|record| record.name == *name);
        match (replace, recorded, target.symlink_metadata().is_ok()) {
            (false, true, true) => Err(format!(
                "plugin {name} is already installed (update or remove it first)"
            )),
            (false, false, true) => Err(format!(
                "{} exists but is no installed plugin; `par-mux plugin remove {name}` \
                 deletes it",
                target.display()
            )),
            (true, false, _) => Err(format!("plugin {name} was removed during the update")),
            _ => swap_in(dir, &staged, fetched, source),
        }
    });
    if done.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    done.map(|()| target)
}

fn placed(mut out: String, verb: &str, target: &std::path::Path) -> String {
    out.push_str(&format!(
        "{verb} {} (send reload-config to a running daemon, or restart it)\n",
        target.display()
    ));
    out
}

fn install(dir: &std::path::Path, source: &str, trust: bool) -> Result<String, String> {
    let source = &resolve_source(source)?;
    let fetched = fetch(source)?;
    let mut out = preview(source, &fetched.manifest);
    if !trust {
        out.push_str(&format!(
            "preview only — re-run with --trust to install into {}\n",
            dir.display()
        ));
        return Ok(out);
    }
    let target = place(dir, &fetched, source, false)?;
    Ok(placed(out, "installed into", &target))
}

fn list(dir: &std::path::Path) -> Result<String, String> {
    let records = read_installations(dir)?;
    if records.is_empty() {
        return Ok(format!("no plugins installed under {}\n", dir.display()));
    }
    let mut out = String::new();
    for record in records {
        // PT-006: a hand-edited installed.json carries whatever its
        // author wrote — render every free-text field inert.
        let version = par_mux::mux::strip_controls(&record.version);
        let source = par_mux::mux::strip_controls(&record.source);
        let path = dir.join(&record.name).join(MANIFEST_NAME);
        let manifest = par_mux::mux::config::read_config_text(&path)
            .ok()
            .and_then(|text| parse_manifest(&text).ok());
        match manifest {
            Some(manifest) => out.push_str(&format!(
                "{}  v{}  {} hooks  from {}\n",
                record.name,
                version,
                manifest.hooks.len(),
                source
            )),
            None => out.push_str(&format!(
                "{}  v{}  (manifest unreadable)  from {}\n",
                record.name, version, source
            )),
        }
    }
    Ok(out)
}

fn remove(dir: &std::path::Path, name: &str) -> Result<String, String> {
    // The name comes off the command line and names a directory to delete.
    par_mux::mux::plugins::validate_plugin_name(name)?;
    let missing = || format!("no installed plugin {name:?}");
    // Nothing to remove is not worth creating the directory for.
    if !dir.is_dir() {
        return Err(missing());
    }
    let _lock = lock(dir)?;
    let mut records = read_installations(dir)?;
    let before = records.len();
    records.retain(|record| record.name != name);
    let target = dir.join(name);
    // A directory with no record goes too: nothing else can clear it.
    let present = target
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() || meta.is_symlink());
    if records.len() == before {
        if !present {
            return Err(missing());
        }
    } else {
        write_installations(dir, &records)?;
    }
    if present {
        std::fs::remove_dir_all(&target).map_err(|err| format!("{}: {err}", target.display()))?;
    }
    Ok(format!(
        "plugin {name} removed (send reload-config to a running daemon, or restart it)\n"
    ))
}

fn update(dir: &std::path::Path, name: &str, trust: bool) -> Result<String, String> {
    par_mux::mux::plugins::validate_plugin_name(name)?;
    let source = read_installations(dir)?
        .into_iter()
        .find(|record| record.name == name)
        .ok_or_else(|| format!("no installed plugin {name:?}"))?
        .source;
    let source = resolve_source(&source)?;
    let fetched = fetch(&source)?;
    if fetched.manifest.name != name {
        return Err(format!(
            "{source} now holds the plugin {:?}, not {name:?}; {name} is left as it was",
            fetched.manifest.name
        ));
    }
    let mut out = preview(&source, &fetched.manifest);
    if !trust {
        out.push_str(&format!(
            "preview only — re-run with --trust to update {name}\n"
        ));
        return Ok(out);
    }
    let target = place(dir, &fetched, &source, true)?;
    Ok(placed(out, "updated", &target))
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) -> Result<(), String> {
    // PM-028: the state tree's owner-only posture applies to plugin
    // installs too — the shared helper makes directories 0700 and files
    // 0600 whatever the umask.
    par_mux::mux::plugins::copy_tree_private(from, to)
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IMP-001: the trust preview shows a manifest's environment request —
    /// the variables the user is about to let the plugin read, names only.
    #[test]
    fn the_trust_preview_shows_the_env_request() {
        let manifest = par_mux::mux::plugins::parse_manifest(
            "name = \"p\"\nversion = \"1\"\ndescription = \"d\"\nenv = [\"MY_TOOL_TOKEN\", \"CI\"]\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
        )
        .expect("valid manifest");
        let text = preview("src", &manifest);
        assert!(
            text.contains("env request: MY_TOOL_TOKEN, CI"),
            "preview shows the request: {text}"
        );
        let silent = par_mux::mux::plugins::parse_manifest(
            "name = \"p\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
        )
        .expect("valid manifest");
        assert!(
            !preview("src", &silent).contains("env request"),
            "no request, no preview line"
        );
    }

    /// A TOML error quotes the source line, so raw bytes in a value, a
    /// comment or a mistyped value must not survive into the message.
    #[test]
    fn manifest_parse_errors_carry_no_terminal_controls() {
        for text in [
            "name = \"bell\"\nversion = \"1 \u{1b}]52;c;ZXZpbA==\u{7}\u{1b}[2J\"\n",
            "name = \"bell\" # \u{1b}[2J\nversion = \"1\"\n",
            "name = \"bell\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\n\
             command = \"true\"\ntimeout-ms = \"\u{9b}2J\u{202e}\"\n",
        ] {
            let err = par_mux::mux::plugins::parse_manifest(text).expect_err("refused");
            // Judged without `strip_controls`, which is what is under test.
            assert!(
                !err.chars()
                    .any(|c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{202e}'),
                "{err:?}"
            );
            assert!(err.starts_with("manifest: "), "{err:?}");
        }
    }

    /// PT-006: free-text manifest fields cannot carry live escape
    /// sequences into the terminal. Parse-side the manifest is refused;
    /// display-side (installed.json records written before the gate)
    /// preview and list render the text inert.
    #[test]
    fn hostile_manifest_text_never_reaches_the_terminal() {
        use par_mux::mux::strip_controls;
        // Parse-side: OSC 52 in a version, a newline in a description, a
        // screen clear in a hook command, and a bidi override are each a
        // refusal (the TOML \\uXXXX escapes render the real characters).
        let hostile = |text: &str| par_mux::mux::plugins::parse_manifest(text).is_err();
        assert!(hostile(
            "name = \"p\"\nversion = \"1\\u001B]52;c;x\\u0007\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
        ));
        assert!(hostile(
            "name = \"p\"\nversion = \"1\"\ndescription = \"a\\nb\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
        ));
        assert!(hostile(
            "name = \"p\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\ncommand = \"x\\u001B[2Jy\"\n",
        ));
        assert!(hostile(
            "name = \"p\"\nversion = \"1\"\ndescription = \"safe\\u202Eexe\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
        ));
        // A clean manifest still parses, and display-side the strip keeps
        // already-recorded garbage inert.
        assert_eq!(strip_controls("safe\u{202E}exe"), "safeexe");
        assert_eq!(strip_controls("plain"), "plain");
    }
}
