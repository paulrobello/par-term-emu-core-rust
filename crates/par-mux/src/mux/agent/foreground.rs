//! Liveness probing for agent claims.
//!
//! `pane.release_agent` clears a claim only when the agent's hook SENDS it,
//! so an agent that crashes or is killed would keep its roster entry and
//! resume identity until a relabel or pane death, and an agent without hooks
//! sends none. The scrape tick closes that gap (card
//! 01a0da3afac47d12afeb521f6878c0ae): a claim is stale when no process
//! descending from the pane's child matches the claimed agent's CLI. It
//! sweeps hook- and self-authoritative claims, and every other label whose
//! agent the process table has matched in that pane before. A label it never
//! matched is left alone.
//!
//! Descendant scan rather than herdr's foreground-process check, because
//! the foreground answer is wrong in both directions for our question: an
//! agent backgrounded with Ctrl+Z or hidden behind an editor the user
//! spawned is still alive, and only absence from the pane's process tree
//! proves death. The verdict is conservative by design —
//! [`Liveness::Unknown`] keeps the claim, and the matcher biases toward
//! matching (a false keep delays the clear by a tick; a false clear drops
//! a live agent's identity and resume chain).
//!
//! Process enumeration uses plain `sysctl`/`/proc`, never libproc:
//! `proc_listallpids`/`proc_pidinfo` are gated on modern macOS to the
//! caller's own ancestry (measured 2026-09-25: EPERM for every pid
//! outside it, collapsing the table to six processes), which would blind
//! the sweep to exactly the panes it exists for.
//!
//! Windows has no portable process-tree/argv access in this crate's deps,
//! so [`ProcessTable::snapshot`] is `None` there and hook release stays the
//! only claim-clearing path.

/// Quote one word for a shell that is not ours to pick: the remote login
/// shell openssh runs a relayed command through, or the shell of a pane.
/// Covers sh, bash, zsh, dash and fish. fish reads `\\` and `\'` as escapes
/// inside single quotes, so backslashes and apostrophes are written outside
/// them. A leading `=` (zsh) or `%` (fish) expands, so such a word is quoted.
pub(crate) fn quote_for_shell(word: &str) -> String {
    if !word.is_empty()
        && !word.starts_with(['=', '%'])
        && word
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./:=,%@+^".contains(ch))
    {
        return word.to_string();
    }
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for ch in word.chars() {
        match ch {
            '\'' => quoted.push_str("'\\''"),
            '\\' => quoted.push_str(r"'\\'"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('\'');
    quoted
}

/// What a liveness probe proved about a pane's claimed agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Liveness {
    /// A descendant of the pane's child matches the claimed agent's CLI.
    Matches,
    /// The pane's whole descendant tree was enumerable, every argv was
    /// readable, and none matched — the agent provably died.
    Mismatch,
    /// The probe could not prove either way (table unavailable, root
    /// missing, or a descendant's argv unreadable). Keeps the claim.
    Unknown,
}

/// cap: Bytes of a pane's foreground command name served by pane-info.
const MAX_FOREGROUND_NAME_LEN: usize = 128;

/// One process in the table: identity always known, argv only when stated.
struct ProcMeta {
    pid: i32,
    ppid: i32,
}

/// A snapshot of the process table, answerable for one pane's liveness.
///
/// Real tables ([`Self::snapshot`]) carry pid/ppid for every process and
/// resolve a candidate's argv from the OS on demand — few pids per pane,
/// and an uncached read is more correct than a cached one (an `exec` keeps
/// the pid but replaces the argv). Test tables ([`Self::with_fixed_argv`])
/// answer argv from a fixed map and never touch the OS.
pub(crate) struct ProcessTable {
    metas: Vec<ProcMeta>,
    /// Test seam: when set, argv lookups consult this map instead of the
    /// OS. A present `None` is an unreadable argv; a missing pid is too.
    fixed_argv: Option<std::collections::HashMap<i32, Option<Vec<String>>>>,
}

impl ProcessTable {
    /// The real process table, or `None` when it cannot be read (Windows:
    /// always — no portable tree/argv access; see the module docs).
    #[cfg(unix)]
    pub(crate) fn snapshot() -> Option<ProcessTable> {
        Some(ProcessTable {
            metas: snapshot_metas()?,
            fixed_argv: None,
        })
    }

    #[cfg(windows)]
    pub(crate) fn snapshot() -> Option<ProcessTable> {
        None
    }

    /// A test table: `(pid, ppid, argv)` triples where `argv = None` means
    /// "present but unreadable" — the probe must report [`Liveness::Unknown`]
    /// rather than guess.
    #[cfg(test)]
    pub(crate) fn with_fixed_argv(entries: &[(i32, i32, Option<Vec<String>>)]) -> ProcessTable {
        ProcessTable {
            metas: entries
                .iter()
                .map(|(pid, ppid, _)| ProcMeta {
                    pid: *pid,
                    ppid: *ppid,
                })
                .collect(),
            fixed_argv: Some(
                entries
                    .iter()
                    .map(|(pid, _, argv)| (*pid, argv.clone()))
                    .collect(),
            ),
        }
    }

    /// Whether any process in `root`'s descendant tree (root included)
    /// matches the claimed agent `label`.
    pub(crate) fn agent_alive(&self, root: u32, label: &str) -> Liveness {
        match self.find_agent(root, label) {
            (Some(_), _) => Liveness::Matches,
            (None, true) => Liveness::Unknown,
            (None, false) => Liveness::Mismatch,
        }
    }

    /// The first label in `labels` (table order) whose agent runs in
    /// `root`'s descendant tree, probing every label in ONE walk: the
    /// child map is built once and each descendant's argv read once,
    /// instead of once per label. It creates a label, so it takes the
    /// strict [`runs_agent`], not the claim-keeping match of
    /// [`Self::agent_alive`].
    pub(crate) fn first_agent_kind<'a>(&self, root: u32, labels: &[&'a str]) -> Option<&'a str> {
        let root = root as i32;
        if labels.is_empty() || !self.metas.iter().any(|meta| meta.pid == root) {
            return None;
        }
        let mut children: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for meta in &self.metas {
            children.entry(meta.ppid).or_default().push(meta.pid);
        }
        let mut best: Option<usize> = None;
        let mut stack = vec![root];
        let mut visited = std::collections::HashSet::new();
        while let Some(pid) = stack.pop() {
            if !visited.insert(pid) {
                continue;
            }
            if let Some(argv) = self.argv_of(pid) {
                let limit = best.unwrap_or(labels.len());
                if let Some(index) = labels[..limit]
                    .iter()
                    .position(|label| runs_agent(&argv, label, self.leads_with_exec_path()))
                {
                    best = Some(index);
                    if index == 0 {
                        break;
                    }
                }
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        best.map(|index| labels[index])
    }

    /// Whether a process in `root`'s descendant tree (root included) runs
    /// the agent `label`, by the strict [`runs_agent`]: the question for
    /// whoever would CREATE a claim or a state from the answer.
    pub(crate) fn agent_runs(&self, root: u32, label: &str) -> bool {
        self.descendants(root)
            .into_iter()
            .flatten()
            .filter_map(|pid| self.argv_of(pid))
            .any(|argv| runs_agent(&argv, label, self.leads_with_exec_path()))
    }

    /// Whether an argv from this table starts with the executable path
    /// ahead of `argv[0]`, as [`read_argv`] serves it on macOS.
    fn leads_with_exec_path(&self) -> bool {
        cfg!(target_os = "macos") && self.fixed_argv.is_none()
    }

    /// Whether `pid` sits in `root`'s descendant tree (root included):
    /// the identity-liveness probe for a pid-stamped claim (hook v5). A
    /// pure presence walk over the child map — no argv is read, so there
    /// is no unreadable-argv middle verdict; the only `None` is a root
    /// absent from the table (a race with process exit), which callers
    /// treat as unknown, never as gone.
    pub(crate) fn pid_in_tree(&self, root: u32, pid: i32) -> Option<bool> {
        let root = root as i32;
        if !self.metas.iter().any(|meta| meta.pid == root) {
            return None;
        }
        let mut children: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for meta in &self.metas {
            children.entry(meta.ppid).or_default().push(meta.pid);
        }
        let mut stack = vec![root];
        let mut visited = std::collections::HashSet::new();
        while let Some(current) = stack.pop() {
            if current == pid {
                return Some(true);
            }
            if !visited.insert(current) {
                continue;
            }
            if let Some(kids) = children.get(&current) {
                stack.extend(kids.iter().copied());
            }
        }
        Some(false)
    }

    /// Every pid in `root`'s descendant tree, root included. `None` when
    /// the root is absent from the table (a race with process exit).
    pub(crate) fn descendants(&self, root: u32) -> Option<Vec<i32>> {
        let root = root as i32;
        if !self.metas.iter().any(|meta| meta.pid == root) {
            return None;
        }
        let mut children: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for meta in &self.metas {
            children.entry(meta.ppid).or_default().push(meta.pid);
        }
        let mut tree = Vec::new();
        let mut stack = vec![root];
        let mut visited = std::collections::HashSet::new();
        while let Some(pid) = stack.pop() {
            if !visited.insert(pid) {
                continue;
            }
            tree.push(pid);
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        Some(tree)
    }

    /// The argv of the claimed agent running in `root`'s tree: `prefer`'s
    /// when the claim stamped a pid that still sits in the tree (a nested
    /// `claude -p` a sub-agent shells out to must not answer for its
    /// interactive parent), else the first process matching `label`. `None`
    /// when the tree holds no readable match.
    pub(crate) fn agent_argv(
        &self,
        root: u32,
        label: &str,
        prefer: Option<i32>,
    ) -> Option<Vec<String>> {
        if let Some(pid) = prefer.filter(|pid| self.pid_in_tree(root, *pid) == Some(true)) {
            return self.argv_of(pid);
        }
        self.find_agent(root, label)
            .0
            .and_then(|pid| self.argv_of(pid))
    }

    /// The pid of the first process in `root`'s descendant tree (root
    /// included) whose argv matches the claimed agent `label`. Per-process
    /// introspection targets THIS process: the pane's direct child is
    /// usually the shell the agent ran under, whose exec env can differ
    /// from the agent's own.
    pub(crate) fn agent_pid(&self, root: u32, label: &str) -> Option<i32> {
        self.find_agent(root, label).0
    }

    /// The process of the agent `claimed` in `root`'s tree: `known` while
    /// it is still in the tree, else the topmost process that runs it.
    pub(crate) fn agent_process(
        &self,
        root: u32,
        claimed: &str,
        known: Option<i32>,
    ) -> Option<i32> {
        if let Some(pid) = known.filter(|pid| self.pid_in_tree(root, *pid) == Some(true)) {
            return Some(pid);
        }
        // `descendants` lists a parent ahead of its children.
        self.descendants(root)?.into_iter().find(|pid| {
            self.argv_of(*pid)
                .is_some_and(|argv| runs_agent(&argv, claimed, self.leads_with_exec_path()))
        })
    }

    /// Whether another run of the agent `label` sits below `parent`. A
    /// launcher's binary and a shell's forked copy of itself repeat their
    /// parent's arguments, and are the same run.
    ///
    /// With `same_kind` (`parent` runs `label` itself) the run must also be
    /// named exactly `label`, or as `parent` is: an agent's own helper
    /// (`codex-code-mode-host`, a server under `claude-mem/`) is no second
    /// agent, and counting it would drop every later conversation change.
    pub(crate) fn runs_nested(&self, parent: i32, label: &str, same_kind: bool) -> bool {
        let exec_path = self.leads_with_exec_path();
        let run_args = |pid: i32| {
            let argv = self.argv_of(pid)?;
            runs_agent(&argv, label, exec_path).then(|| invocation(&argv, exec_path).rest.to_vec())
        };
        let names = |pid: i32| {
            self.argv_of(pid)
                .map(|argv| own_names(&argv, exec_path))
                .unwrap_or_default()
        };
        let parent_names = if same_kind { names(parent) } else { Vec::new() };
        let parents: std::collections::HashMap<i32, i32> =
            self.metas.iter().map(|m| (m.pid, m.ppid)).collect();
        self.descendants(parent as u32)
            .into_iter()
            .flatten()
            .filter(|pid| *pid != parent)
            .filter(|pid| {
                !same_kind
                    || names(*pid)
                        .iter()
                        .any(|name| name == label || parent_names.contains(name))
            })
            .any(|pid| {
                run_args(pid).is_some_and(|args| {
                    parents.get(&pid).and_then(|above| run_args(*above)) != Some(args)
                })
            })
    }

    /// The [`Self::agent_alive`] walk, returning the first matching pid
    /// plus whether the walk hit an unreadable argv (a present-but-
    /// unreadable descendant cannot be proven absent — the `Unknown`
    /// verdict).
    fn find_agent(&self, root: u32, label: &str) -> (Option<i32>, bool) {
        let root = root as i32;
        if !self.metas.iter().any(|meta| meta.pid == root) {
            // The pane's child is not in the table — a race with process
            // exit at worst; the pane's own running flag is the authority
            // for that, so this is Unknown, not a mismatch.
            return (None, true);
        }
        let mut children: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for meta in &self.metas {
            children.entry(meta.ppid).or_default().push(meta.pid);
        }
        let mut stack = vec![root];
        let mut visited = std::collections::HashSet::new();
        let mut unprovable = false;
        while let Some(pid) = stack.pop() {
            if !visited.insert(pid) {
                continue;
            }
            match self.argv_of(pid) {
                Some(argv) if argv_matches_excluding_shell_payloads(&argv, label) => {
                    return (Some(pid), true)
                }
                Some(_) => {}
                None => unprovable = true,
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().copied());
            }
        }
        (None, unprovable)
    }

    /// The pane's foreground command name: the basename of the deepest
    /// known descendant's argv[0] (root included, so an idle shell reports
    /// itself while a shell running a job reports the job). `None` when
    /// the root is absent from the table or the chosen argv is unreadable
    /// — callers treat that as "name unknown", never as "idle".
    ///
    /// argv[0] is set by the program itself (`exec -a`), so the name is a
    /// display hint, never an identity. A name that is empty, longer than
    /// [`MAX_FOREGROUND_NAME_LEN`] bytes, or carries a control character
    /// is served absent (the `git_branch` rule), not truncated or stripped:
    /// a partial name is a different name.
    pub(crate) fn foreground_command(&self, root: u32) -> Option<String> {
        self.foreground_process(root).map(|(_, name)| name)
    }

    /// The same foreground estimate with its PID, so a caller can tell a
    /// shell running a script from the pane's own shell.
    pub(crate) fn foreground_process(&self, root: u32) -> Option<(u32, String)> {
        let root = root as i32;
        if !self.metas.iter().any(|meta| meta.pid == root) {
            return None;
        }
        let mut children: std::collections::HashMap<i32, Vec<i32>> =
            std::collections::HashMap::new();
        for meta in &self.metas {
            children.entry(meta.ppid).or_default().push(meta.pid);
        }
        let mut best: Option<(u32, i32)> = None;
        let mut stack = vec![(root, 0u32)];
        let mut visited = std::collections::HashSet::new();
        while let Some((pid, depth)) = stack.pop() {
            if !visited.insert(pid) {
                continue;
            }
            if best.is_none_or(|(deepest, _)| depth > deepest) {
                best = Some((depth, pid));
            }
            if let Some(kids) = children.get(&pid) {
                stack.extend(kids.iter().map(|&kid| (kid, depth + 1)));
            }
        }
        let pid = best?.1;
        let argv = self.argv_of(pid)?;
        let argv0 = argv.first()?;
        let name = argv0.rsplit('/').next().unwrap_or(argv0.as_str());
        if name.is_empty()
            || name.len() > MAX_FOREGROUND_NAME_LEN
            || name.chars().any(char::is_control)
        {
            return None;
        }
        Some((pid as u32, name.to_string()))
    }

    fn argv_of(&self, pid: i32) -> Option<Vec<String>> {
        match &self.fixed_argv {
            Some(map) => map.get(&pid).cloned().flatten(),
            None => read_argv(pid),
        }
    }
}

/// Whether `name` is the label, or the label followed by `-`, `_` or `.`.
fn name_matches(name: &str, label: &str) -> bool {
    !label.is_empty()
        && name
            .strip_prefix(label)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_', '.']))
}

/// The last path component of a program word, without a login shell's `-`.
fn base_name(word: &str) -> &str {
    let name = word.rsplit('/').next().unwrap_or(word);
    name.trim_start_matches('-')
}

const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ash", "ksh", "mksh", "fish", "csh", "tcsh", "nu",
];

/// What an argv runs: the word naming the program or the script, the words
/// after it, and whether that script's whole path may name the agent (a
/// package directory), not just its base name.
struct Invocation<'a> {
    /// The words that may name the program itself.
    programs: &'a [String],
    script: Option<(&'a str, bool)>,
    rest: &'a [String],
}

fn invocation(argv: &[String], exec_path: bool) -> Invocation<'_> {
    // Behind the executable path, either word may name the program.
    let lead = (1 + usize::from(exec_path)).min(argv.len());
    let (programs, args) = argv.split_at(lead);
    let name = programs.last().map_or("", |word| base_name(word));
    let lower = name.to_ascii_lowercase();
    let python = lower
        .strip_prefix("python")
        .is_some_and(|version| version.chars().all(|ch| ch.is_ascii_digit() || ch == '.'));
    let shell = SHELLS.contains(&name);
    let script_runtime = matches!(name, "node" | "nodejs" | "bun" | "deno");
    let mut invocation = Invocation {
        programs,
        script: None,
        rest: args,
    };
    if !(python || shell || script_runtime) {
        return invocation;
    }
    for (index, arg) in args.iter().enumerate() {
        // Code on the command line: there is no script to name.
        let inline = (shell && is_shell_c_flag(arg))
            || (python && arg == "-c")
            || (script_runtime && matches!(arg.as_str(), "-e" | "-p" | "--eval" | "--print"));
        if inline {
            break;
        }
        if arg.starts_with('-') || (matches!(name, "bun" | "deno") && arg == "run") {
            continue;
        }
        invocation.script = Some((arg, !shell));
        invocation.rest = &args[index + 1..];
        break;
    }
    invocation
}

/// What a process calls itself, extensions off: the script its interpreter
/// runs, else the words naming the program.
fn own_names(argv: &[String], exec_path: bool) -> Vec<String> {
    let invocation = invocation(argv, exec_path);
    let words: Vec<&str> = match invocation.script {
        Some((script, _)) => vec![script],
        None => invocation.programs.iter().map(String::as_str).collect(),
    };
    words
        .into_iter()
        .map(|word| {
            let name = base_name(word);
            name.rsplit_once('.').map_or(name, |(stem, _)| stem).into()
        })
        .collect()
}

/// Whether a process with this argv IS the agent `label`: its program is
/// named after it, or it is an interpreter whose script is. Later arguments
/// never count, so `vim cursor.rs` runs no cursor. Stricter than
/// [`arg_matches`], which only keeps a claim that something else made.
pub(crate) fn runs_agent(argv: &[String], label: &str, exec_path: bool) -> bool {
    let invocation = invocation(argv, exec_path);
    invocation
        .programs
        .iter()
        .any(|word| name_matches(base_name(word), label))
        || invocation.script.is_some_and(|(script, whole_path)| {
            if whole_path {
                script.split('/').any(|part| name_matches(part, label))
            } else {
                name_matches(base_name(script), label)
            }
        })
}

/// Whether an argv element plausibly belongs to the claimed agent's CLI.
///
/// Agents are npm/bun-installed, so the label may appear as the direct
/// binary (`pi`), a path component (`/…/.bun/bin/pi`), or inside a
/// package path the interpreter executes (`node …/claude-cli/cli.js`) —
/// the component-suffix rules cover those shapes. The bias is toward
/// matching: a stray component like `pi-notes.txt` in some other
/// command's argv keeps the claim one more tick, which only delays the
/// clear; failing to match a live agent's CLI would drop its identity.
fn arg_matches(arg: &str, label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    let dash = format!("{label}-");
    let underscore = format!("{label}_");
    let dot = format!("{label}.");
    arg.split('/').any(|component| {
        component == label
            || component.starts_with(&dash)
            || component.starts_with(&underscore)
            || component.starts_with(&dot)
    })
}

/// The walk's match rule: [`arg_matches`] over the argv EXCLUDING a
/// shell's `-c` script payload. A payload that merely MENTIONS the label
/// (`zsh -c "tail -f /logs/claude.log"`, whose `claude.log` hits the
/// `claude.` suffix rule) would pin the claim to the wrapper shell — the
/// liveness sweep could never clear it and an env capture would read the
/// shell's env instead of the agent's. The payload is skipped, never the
/// shell: a real agent behind the wrapper still matches as its own
/// process (or, under `exec`, as the shell's own replaced argv).
pub(crate) fn argv_matches_excluding_shell_payloads(argv: &[String], label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    let mut skip_next = false;
    argv.iter().any(|arg| {
        if skip_next {
            skip_next = false;
            return false;
        }
        if is_shell_c_flag(arg) {
            skip_next = true;
            return false;
        }
        arg_matches(arg, label)
    })
}

/// A POSIX-shell `-c` flag: a short cluster containing `c` (`-c`, `-lc`).
fn is_shell_c_flag(arg: &str) -> bool {
    arg.len() >= 2 && arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c')
}

/// Whether this process was started from a shell that reads commands, below
/// the process `daemon`: something was typed. A broken chain of parents, or
/// one holding only shells that run a command or a script, means not.
pub fn started_at_a_shell(daemon: u32) -> bool {
    ProcessTable::snapshot().is_some_and(|table| {
        // `read_argv` leads with the executable path on macOS.
        table.shell_above(
            std::process::id() as i32,
            daemon as i32,
            usize::from(cfg!(target_os = "macos")),
        )
    })
}

impl ProcessTable {
    fn shell_above(&self, pid: i32, daemon: i32, skip: usize) -> bool {
        let parents: std::collections::HashMap<i32, i32> =
            self.metas.iter().map(|m| (m.pid, m.ppid)).collect();
        let mut visited = std::collections::HashSet::new();
        let mut typed = false;
        let mut current = pid;
        while let Some(&parent) = parents.get(&current) {
            if parent == daemon {
                return typed;
            }
            if parent <= 1 || !visited.insert(parent) {
                break;
            }
            typed |= self
                .argv_of(parent)
                .is_some_and(|argv| reads_commands(argv.get(skip..).unwrap_or_default()));
            current = parent;
        }
        false
    }
}

/// Whether `argv` is a shell reading commands from its terminal or stdin: no
/// `-c` and no script operand.
fn reads_commands(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    // A login shell is spelled `-bash`.
    let name = name.trim_start_matches('-');
    if !SHELLS.contains(&name) {
        return false;
    }
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-" => return true,
            "--" => return args.next().is_none(),
            "--rcfile" | "--init-file" | "-o" | "+o" | "-O" | "+O" => {
                args.next();
            }
            long if long.starts_with("--") => {
                if long.starts_with("--command") {
                    return false;
                }
            }
            flags if flags.starts_with('-') || flags.starts_with('+') => {
                if is_shell_c_flag(flags) {
                    return false;
                }
                if flags.contains('s') {
                    return true;
                }
            }
            _ => return false,
        }
    }
    true
}

// ---- Linux: /proc ----

#[cfg(target_os = "linux")]
fn snapshot_metas() -> Option<Vec<ProcMeta>> {
    let mut metas = Vec::new();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // "pid (comm) state ppid …" — comm may contain spaces and parens,
        // so parse from the LAST ')' rather than splitting the whole line.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let _state = fields.next();
        let Some(ppid) = fields.next().and_then(|f| f.parse::<i32>().ok()) else {
            continue;
        };
        metas.push(ProcMeta { pid, ppid });
    }
    Some(metas)
}

#[cfg(target_os = "linux")]
fn read_argv(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();
    if argv.is_empty() {
        None
    } else {
        Some(argv)
    }
}

// ---- macOS: KERN_PROC_ALL via plain sysctl ----

/// `kinfo_proc`'s fixed byte offsets and entry size. libc does not export
/// the struct (hand-transcribing all of `eprocess`, with its embedded
/// `vmspace`, is stride-fragile), so the offsets are read positionally —
/// `kp_proc.p_pid` at 40 (extern_proc's simple prefix: union + two
/// pointers + int + char + pad) and `kp_eproc.e_ppid` at 560 — and the
/// whole layout assumption is VERIFIED at every process start by
/// [`kinfo_layout`]'s calibration entry: this process's own kinfo_proc
/// must carry its pid and its getppid() at exactly these offsets. A
/// mismatched kernel layout fails calibration and the sweep goes inert
/// rather than guessing.
#[cfg(target_os = "macos")]
const KP_PID_OFFSET: usize = 40;

#[cfg(target_os = "macos")]
const KP_PPID_OFFSET: usize = 560;

#[cfg(target_os = "macos")]
fn kinfo_layout() -> Option<usize> {
    use std::sync::OnceLock;
    static LAYOUT: OnceLock<Option<usize>> = OnceLock::new();
    *LAYOUT.get_or_init(|| {
        let me = std::process::id() as libc::c_int;
        let mut mib: [libc::c_int; 4] = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, me];
        // The size call's length is an upper bound (3888 measured), the
        // fill's is the real one-entry size (648) — allocate the bound,
        // trust the fill.
        let mut len: libc::size_t = 0;
        // SAFETY: `mib` holds the 4 names passed; the sizing call passes a
        // NULL buffer, and the fill passes `buf` with `len` = its length, so
        // the kernel writes at most `buf.len()` bytes. `getppid` has no
        // preconditions.
        let fill_len = unsafe {
            if libc::sysctl(
                mib.as_mut_ptr(),
                4,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || len < KP_PPID_OFFSET + 4
            {
                return None;
            }
            let mut buf = vec![0u8; len];
            if libc::sysctl(
                mib.as_mut_ptr(),
                4,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || len < KP_PPID_OFFSET + 4
            {
                return None;
            }
            let pid = i32::from_ne_bytes(*buf[KP_PID_OFFSET..].first_chunk::<4>()?);
            let ppid = i32::from_ne_bytes(*buf[KP_PPID_OFFSET..].first_chunk::<4>()?);
            (pid == me && ppid == libc::getppid()).then_some(len)?
        };
        Some(fill_len)
    })
}

#[cfg(target_os = "macos")]
fn snapshot_metas() -> Option<Vec<ProcMeta>> {
    let stride = kinfo_layout()?;
    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
    let mut len: libc::size_t = 0;
    // The table can grow between the sizing call and the fill — the fill
    // then fails with ENOMEM after the kernel has written the length it
    // actually needs into `len` (measured under load, where the suite's
    // real-table positive control flaked). Retry with that length.
    for _ in 0..4 {
        // SAFETY: `mib` holds the 3 names passed; the sizing call passes a
        // NULL buffer, and the fill passes `buf` with `len` = its length,
        // so the kernel writes at most `buf.len()` bytes.
        unsafe {
            if libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || len < stride
            {
                return None;
            }
            let mut buf = vec![0u8; len];
            if libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                continue;
            }
            buf.truncate(len);
            let mut metas = Vec::with_capacity(buf.len() / stride);
            let mut offset = 0;
            while offset + stride <= buf.len() {
                let pid = i32::from_ne_bytes(*buf[offset + KP_PID_OFFSET..].first_chunk::<4>()?);
                let ppid = i32::from_ne_bytes(*buf[offset + KP_PPID_OFFSET..].first_chunk::<4>()?);
                // pid 0 is the kernel slot the ALL listing leads with; the
                // calibration entry has already verified the layout, so a
                // non-process entry is skipped, not fatal.
                if pid > 0 {
                    metas.push(ProcMeta { pid, ppid });
                }
                offset += stride;
            }
            return Some(metas);
        }
    }
    None
}

/// A process's argv, or `None` when unreadable (permissions, zombie,
/// mid-`exec` — the fresh-spawn window where the kernel cannot yet serve
/// the args of an exec'ing process).
#[cfg(target_os = "macos")]
fn read_argv(pid: i32) -> Option<Vec<String>> {
    // The exec path rides ahead of the argv strings in the blob and is
    // kept as the first entry (`foreground_command` names it): argc + 1
    // strings, so keeping only argc dropped the last argument — the script
    // path of a `node …/agent` CLI, or `$0` of an `sh -c … <name>`
    // stand-in.
    let (path, argv, _) = parse_procargs(&procargs_blob(pid)?)?;
    if argv.is_empty() {
        return None;
    }
    let mut argv = argv;
    argv.insert(0, path);
    Some(argv)
}

// ---- Other unix / Windows: inert ----

#[cfg(all(not(target_os = "macos"), not(target_os = "linux"), unix))]
fn snapshot_metas() -> Option<Vec<ProcMeta>> {
    None
}

#[cfg(all(not(target_os = "macos"), not(target_os = "linux"), unix))]
fn read_argv(_pid: i32) -> Option<Vec<String>> {
    None
}

// `snapshot()` is `None` on Windows so `argv_of` never runs there, but the
// module must still compile.
#[cfg(windows)]
fn read_argv(_pid: i32) -> Option<Vec<String>> {
    None
}

/// A process's exec-time environment as `NAME=VALUE` pairs, or `None` when
/// unreadable — same availability contract as [`read_argv`].
#[cfg(target_os = "macos")]
pub(crate) fn read_env(pid: i32) -> Option<EnvPairs> {
    Some(parse_procargs(&procargs_blob(pid)?)?.2)
}

/// Linux twin of the macOS [`read_env`]: `/proc/<pid>/environ` holds the
/// same exec-time NUL-separated block.
#[cfg(target_os = "linux")]
pub(crate) fn read_env(pid: i32) -> Option<EnvPairs> {
    let bytes = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    Some(parse_env_pairs(
        &bytes
            .split(|&b| b == 0)
            .filter(|slice| !slice.is_empty())
            .collect::<Vec<_>>(),
    ))
}

// ---- Other unix / Windows: inert ----

#[cfg(all(not(target_os = "macos"), not(target_os = "linux"), unix))]
pub(crate) fn read_env(_pid: i32) -> Option<EnvPairs> {
    None
}

#[cfg(windows)]
pub(crate) fn read_env(_pid: i32) -> Option<EnvPairs> {
    None
}

/// Test-only capability probe: can this kernel still expose another
/// process's exec-time environment to a same-user reader? macOS 27.2
/// silently strips the env section from KERN_PROCARGS2 (rc=0, argv-only
/// blob — measured 2026-11-02 on a minimac gate run), so the real env-read
/// tests can never see their marker there and would burn their deadlines
/// panicking. Spawns a marker child and polls [`read_env`] across a grace
/// window for its key; `false` means the platform reader cannot see child
/// environments and a real env-read test must skip loudly instead.
#[cfg(all(test, unix))]
pub(crate) fn test_kernel_exposes_child_env() -> bool {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 10"])
        .env("PAR_MUX_PROBE_ENV", "1")
        .spawn()
        .expect("probe sh spawns");
    let pid = child.id() as i32;
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let capable = loop {
        if let Some(env) = read_env(pid) {
            if env.iter().any(|(k, _)| k == "PAR_MUX_PROBE_ENV") {
                break true;
            }
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let _ = child.kill();
    let _ = child.wait();
    capable
}

/// `NAME=VALUE` byte slices into pairs. Entries without `=` and entries
/// that are not valid UTF-8 are skipped (the env store downstream is
/// `String`-keyed); an empty VALUE is a real value and is kept. Real
/// callers exist only on the platforms whose `read_env` reads a real
/// process environment — on the inert stubs' targets this compiles for
/// the shared test suite and is otherwise dead.
#[cfg_attr(
    all(not(any(target_os = "macos", target_os = "linux")), not(test)),
    expect(dead_code)
)]
pub(crate) fn parse_env_pairs(parts: &[&[u8]]) -> EnvPairs {
    parts
        .iter()
        .filter_map(|part| {
            let eq = part.iter().position(|&b| b == b'=')?;
            let name = std::str::from_utf8(&part[..eq]).ok()?;
            let value = std::str::from_utf8(&part[eq + 1..]).ok()?;
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

/// The KERN_PROCARGS2 blob for `pid`: native-endian `argc`, then the
/// NUL-separated exec path, argv, and environment. `None` when unreadable
/// (permissions, zombie, mid-`exec` — the fresh-spawn window where the
/// kernel cannot yet serve the args of an exec'ing process).
#[cfg(target_os = "macos")]
fn procargs_blob(pid: i32) -> Option<Vec<u8>> {
    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut len: libc::size_t = 0;
    // SAFETY: sizing call — `mib` holds the 3 names passed and the buffer is
    // NULL, so the kernel only writes `len`.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    let mut buf: Vec<u8> = vec![0; len];
    // SAFETY: `buf` is `len` bytes and `len` is passed as its capacity, so
    // the kernel writes at most `buf.len()` bytes.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    buf.truncate(len);
    Some(buf)
}

/// The KERN_PROCARGS2 blob parsed positionally into
/// `(exec_path, argv, env)`.
///
/// Positional, never empty-filtered: the `argc` count is what separates
/// argv from env, so filtering empties before slicing shifts the boundary
/// whenever an argv element is empty (an empty argument is a real
/// argument) and both reads then misparse — argv picks up an env entry
/// and the env read loses entries, or the whole environment, to the
/// clamped slice.
#[cfg(target_os = "macos")]
fn parse_procargs(buf: &[u8]) -> Option<(String, Vec<String>, EnvPairs)> {
    if buf.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let body = &buf[4..];
    let path_end = body.iter().position(|&b| b == 0)?;
    let path = String::from_utf8_lossy(&body[..path_end]).into_owned();
    let mut pos = path_end + 1;
    // The kernel pads the area after the exec path with NULs.
    while pos < body.len() && body[pos] == 0 {
        pos += 1;
    }
    let mut argv = Vec::with_capacity(argc);
    for _ in 0..argc {
        let end = pos + body[pos..].iter().position(|&b| b == 0)?;
        argv.push(String::from_utf8_lossy(&body[pos..end]).into_owned());
        pos = end + 1;
    }
    let env = parse_env_pairs(
        &body[pos..]
            .split(|&b| b == 0)
            .filter(|slice| !slice.is_empty())
            .collect::<Vec<_>>(),
    );
    Some((path, argv, env))
}

/// A process environment as `NAME=VALUE` string pairs.
pub(crate) type EnvPairs = Vec<(String, String)>;

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|p| p.to_string()).collect())
    }

    #[test]
    fn only_a_shell_with_nothing_to_run_reads_commands() {
        let reads = |words: &[&str]| super::reads_commands(&argv(words).unwrap());
        for typed in [
            &["sh"][..],
            &["/bin/sh", "-i"],
            &["-bash"],
            &["/usr/bin/zsh", "-l", "-i"],
            &["bash", "--rcfile", "/tmp/rc"],
            &["bash", "-o", "vi"],
            &["sh", "-s", "arg"],
        ] {
            assert!(reads(typed), "{typed:?}");
        }
        for run in [
            &["bash", "-ic", "x"][..],
            &["sh", "-c", "x"],
            &["bash", "script.sh"],
            &["sh", "--", "script.sh"],
            &["fish", "--command=x"],
            &["timeout", "60", "sh"],
            &["setsid", "-w", "sh"],
        ] {
            assert!(!reads(run), "{run:?}");
        }
    }

    #[test]
    fn a_shell_above_counts_only_on_an_unbroken_chain() {
        // Both argv shapes: with and without the macOS executable path.
        for (skip, shell) in [(0, &["sh", "-i"][..]), (1, &["/bin/sh", "sh", "-i"])] {
            let table = super::ProcessTable::with_fixed_argv(&[
                (10, 1, argv(&["par-mux"])),
                (20, 10, argv(shell)),
                (30, 20, argv(&["par-mux"])),
                (40, 1, argv(shell)),
                (50, 40, argv(&["par-mux"])),
            ]);
            assert!(table.shell_above(30, 10, skip));
            assert!(!table.shell_above(20, 10, skip), "the pane's own child");
            assert!(!table.shell_above(50, 10, skip), "reparented away");
        }
    }

    #[test]
    fn matcher_accepts_the_direct_cli_shapes() {
        // Direct argv[0], bare and as a resolved path.
        assert!(argv_matches_excluding_shell_payloads(
            &argv(&["pi", "--session", "/tmp/x"]).unwrap(),
            "pi"
        ));
        assert!(argv_matches_excluding_shell_payloads(
            &argv(&["/usr/local/bin/claude", "--resume", "id"]).unwrap(),
            "claude"
        ));
        // Interpreter-executed package: the label rides a path component
        // of a script the interpreter runs (`node …/claude-cli/cli.js`).
        assert!(argv_matches_excluding_shell_payloads(
            &argv(&[
                "/usr/local/bin/node",
                "/usr/local/lib/node_modules/@anthropic-ai/claude-cli/cli.js",
                "--resume",
                "id"
            ])
            .unwrap(),
            "claude"
        ));
        // bun-installed script whose file name is `<label>.js`.
        assert!(argv_matches_excluding_shell_payloads(
            &argv(&[
                "/opt/homebrew/bin/bun",
                "/Users/x/.bun/install/global/node_modules/pi.js"
            ])
            .unwrap(),
            "pi"
        ));
    }

    #[test]
    fn matcher_rejects_partial_names_and_foreign_commands() {
        // `piano` is not `pi`: the suffix rules require a separator.
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["piano", "--play"]).unwrap(),
            "pi"
        ));
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["/bin/bash", "-l"]).unwrap(),
            "pi"
        ));
        // A login shell's argv[0] carries the leading dash — the pane's
        // shell must not satisfy any agent's claim.
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["-bash"]).unwrap(),
            "bash"
        ));
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["vim", "notes"]).unwrap(),
            "pi"
        ));
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["sleep", "300"]).unwrap(),
            "pi"
        ));
        assert!(!argv_matches_excluding_shell_payloads(
            &argv(&["sleep"]).unwrap(),
            ""
        ));
    }

    #[test]
    fn matcher_keeps_the_claim_for_label_suffixed_files() {
        // A `pi-notes.txt` component in some other command's argv keeps the
        // claim — the deliberate toward-matching bias: it only delays the
        // clear, while the opposite error would drop a live claim.
        assert!(argv_matches_excluding_shell_payloads(
            &argv(&["vim", "/tmp/pi-notes.txt"]).unwrap(),
            "pi"
        ));
    }

    #[test]
    fn the_root_process_itself_can_be_the_agent() {
        let table = ProcessTable::with_fixed_argv(&[(4242, 1, argv(&["pi"]))]);
        assert_eq!(table.agent_alive(4242, "pi"), Liveness::Matches);
    }

    #[test]
    fn a_grandchild_agent_keeps_the_claim() {
        // The pane's child is the shell; the agent is its child.
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (2100, 100, argv(&["node", "/x/y/claude-cli/cli.js"])),
        ]);
        assert_eq!(table.agent_alive(100, "claude"), Liveness::Matches);
    }

    #[test]
    fn no_matching_descendant_is_a_provable_mismatch() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (2100, 100, argv(&["vim", "notes.txt"])),
        ]);
        assert_eq!(table.agent_alive(100, "pi"), Liveness::Mismatch);
    }

    #[test]
    fn an_unreadable_descendant_is_unknown_not_mismatch() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (2100, 100, None), // present, argv unreadable
            (2101, 100, argv(&["sleep", "30"])),
        ]);
        assert_eq!(table.agent_alive(100, "pi"), Liveness::Unknown);
    }

    #[test]
    fn a_missing_root_is_unknown() {
        let table = ProcessTable::with_fixed_argv(&[(100, 1, argv(&["-zsh"]))]);
        assert_eq!(table.agent_alive(9999, "pi"), Liveness::Unknown);
        let empty = ProcessTable::with_fixed_argv(&[]);
        assert_eq!(empty.agent_alive(100, "pi"), Liveness::Unknown);
    }

    #[test]
    fn foreground_command_names_the_deepest_descendant() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["/bin/zsh", "-l"])),
            (2100, 100, argv(&["/bin/sleep", "15"])),
        ]);
        assert_eq!(table.foreground_command(100).as_deref(), Some("sleep"));
        // Idle: the shell is its own deepest descendant.
        let idle = ProcessTable::with_fixed_argv(&[(200, 1, argv(&["-zsh"]))]);
        assert_eq!(idle.foreground_command(200).as_deref(), Some("-zsh"));
        // Unreadable argv at the deepest node: name unknown, not a guess.
        let blind = ProcessTable::with_fixed_argv(&[(300, 1, None)]);
        assert_eq!(blind.foreground_command(300), None);
        // A root missing from the table: same unknown.
        let empty = ProcessTable::with_fixed_argv(&[]);
        assert_eq!(empty.foreground_command(100), None);
    }

    #[test]
    fn foreground_command_rejects_control_and_oversize_names() {
        let name_of = |argv0: &str| {
            ProcessTable::with_fixed_argv(&[(100, 1, argv(&[argv0]))]).foreground_command(100)
        };
        // argv[0] is program-set (`exec -a`): an escape sequence or a bell
        // in it is served absent, never truncated or stripped.
        assert_eq!(name_of("\x1b[31mvim"), None);
        assert_eq!(name_of("/usr/bin/a\x07b"), None);
        let over = "a".repeat(MAX_FOREGROUND_NAME_LEN + 1);
        assert_eq!(name_of(&over), None);
        let at_cap = "a".repeat(MAX_FOREGROUND_NAME_LEN);
        assert_eq!(name_of(&at_cap).as_deref(), Some(at_cap.as_str()));
        assert_eq!(name_of("vim").as_deref(), Some("vim"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_layout_calibration_sees_this_process() {
        // Positive control for the positional-offset assumption: the
        // calibration entry exists and the pid offset parses this pid.
        assert!(kinfo_layout().is_some(), "calibration succeeds");
    }

    #[cfg(unix)]
    #[test]
    fn the_real_table_sees_this_process_tree() {
        // Positive control on the real enumeration path: this test's own
        // process must be in the table with a readable argv, matched by its
        // own executable name. (The provable-miss direction is NOT asserted
        // here — under the parallel suite this process parents transient
        // pane children whose argv is unreadable mid-exec, which is exactly
        // the Unknown the design keeps; the scrape real-table test proves
        // the clear on a stable single-shell tree.)
        let table = ProcessTable::snapshot().expect("snapshot works on unix");
        let me = std::process::id();
        let exe = std::env::current_exe()
            .expect("current exe")
            .file_name()
            .and_then(|n| n.to_str())
            .expect("exe name")
            .to_string();
        assert_eq!(
            table.agent_alive(me, &exe),
            Liveness::Matches,
            "the process's own executable name matches its own label"
        );
    }

    /// The last argument survives the argv read: an interpreter-run agent
    /// (`node …/droid`) is named only by its final argv element.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_real_argv_keeps_its_last_argument() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30; :", "last-arg-marker"])
            .spawn()
            .expect("sh spawns");
        let pid = child.id() as i32;
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let argv = loop {
            match read_argv(pid) {
                Some(argv) if argv.iter().any(|a| a.contains("sleep")) => break argv,
                _ if std::time::Instant::now() >= deadline => panic!("argv never readable"),
                _ => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            argv.last().map(String::as_str),
            Some("last-arg-marker"),
            "{argv:?}"
        );
    }

    // ---- KERN_PROCARGS2 blob parsing ----

    /// The blob shape: argc, exec path, NUL padding, argc argv strings,
    /// then the environment — empty argv elements included as empty
    /// strings, which is exactly what an empty-filtering split loses.
    #[cfg(target_os = "macos")]
    fn blob(argc: usize, path: &str, argv: &[&str], env: &[&str]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&(argc as i32).to_ne_bytes());
        buf.extend_from_slice(path.as_bytes());
        buf.push(0);
        buf.resize(buf.len() + 3, 0); // the kernel's post-path padding
        for element in argv {
            buf.extend_from_slice(element.as_bytes());
            buf.push(0);
        }
        for entry in env {
            buf.extend_from_slice(entry.as_bytes());
            buf.push(0);
        }
        buf
    }

    /// An empty argv element must not shift the argv/env boundary: the
    /// environment is complete, and no env entry leaks into argv. (The
    /// empty-filtering parser this replaced returned an EMPTY env here:
    /// with the boundary shifted, `parts.len().min(argc + 1)` clamped the
    /// slice to the filtered list's end.)
    #[cfg(target_os = "macos")]
    #[test]
    fn parse_procargs_keeps_the_env_behind_an_empty_argv_element() {
        let (_, argv, env) = parse_procargs(&blob(
            3,
            "/bin/prog",
            &["prog", "", "-x"],
            &["A=1", "B=two words"],
        ))
        .expect("parses");
        assert_eq!(argv, ["prog", "", "-x"]);
        assert_eq!(
            env,
            [
                ("A".to_string(), "1".to_string()),
                ("B".to_string(), "two words".to_string())
            ]
        );
    }

    /// Values carry spaces, newlines, and `=` characters intact; entries
    /// without `=` and non-UTF-8 entries are skipped; empty values stay.
    #[cfg(target_os = "macos")]
    #[test]
    fn parse_procargs_keeps_hostile_values_and_skips_unnamable_entries() {
        let (_, _, env) = parse_procargs(&blob(
            1,
            "/bin/sh",
            &["sh"],
            &["V=a b\nc=d=e", "NOEQ", "EMPTY=", "UTF8=ok"],
        ))
        .expect("parses");
        assert_eq!(
            env,
            [
                ("V".to_string(), "a b\nc=d=e".to_string()),
                ("EMPTY".to_string(), "".to_string()),
                ("UTF8".to_string(), "ok".to_string()),
            ]
        );
    }

    /// The one-walk probe agrees with the per-label probe: it returns the
    /// first label in table order that `agent_alive` would call a match,
    /// whatever order the process tree is walked in.
    #[test]
    fn first_agent_kind_matches_the_per_label_probe() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (101, 100, argv(&["node", "/x/codex/cli.js"])),
            (102, 101, argv(&["pi"])),
            (103, 100, None),
        ]);
        let labels = ["claude", "pi", "codex", "grok"];
        let expected = labels
            .iter()
            .copied()
            .find(|label| table.agent_alive(100, label) == Liveness::Matches);
        assert_eq!(expected, Some("pi"));
        assert_eq!(table.first_agent_kind(100, &labels), expected);
        assert_eq!(table.first_agent_kind(100, &["claude", "grok"]), None);
        assert_eq!(table.first_agent_kind(999, &labels), None, "absent root");
        assert_eq!(table.first_agent_kind(100, &[]), None);
    }

    /// A file named after an agent, given to another program, is no agent.
    #[test]
    fn a_file_argument_named_after_an_agent_is_not_the_agent() {
        let labels = ["claude", "cursor", "droid"];
        for command in [
            &["vim", "cursor.rs"][..],
            &["tail", "-f", "droid.txt"],
            &["cat", "src/cursor/mod.rs"],
            &["bash", "-c", "cursor"],
            &["python3", "-c", "cursor"],
            &["node", "/x/app.js", "cursor"],
            &["bash", "/x/cursor/build.sh"],
        ] {
            let table = ProcessTable::with_fixed_argv(&[(100, 1, argv(command))]);
            assert_eq!(table.first_agent_kind(100, &labels), None, "{command:?}");
        }
    }

    #[test]
    fn the_program_or_the_interpreted_script_names_the_agent() {
        for (command, label) in [
            (&["cursor-agent"][..], "cursor"),
            (&["/usr/bin/droid", "--x"], "droid"),
            (&["node", "/x/cursor-agent/index.js"], "cursor"),
            (&["node", "--no-warnings", "/x/claude-cli/cli.js"], "claude"),
            (&["bun", "run", "/x/pi/cli.ts"], "pi"),
            (&["python3.12", "-m", "aider"], "aider"),
            (&["bash", "/x/bin/agy"], "agy"),
            (&["/bin/sh", "-e", "/x/bin/agy", "-p"], "agy"),
        ] {
            let table = ProcessTable::with_fixed_argv(&[(100, 1, argv(command))]);
            assert_eq!(
                table.first_agent_kind(100, &[label]),
                Some(label),
                "{command:?}"
            );
        }
    }

    /// macOS serves the executable path ahead of `argv[0]`.
    #[test]
    fn either_word_behind_the_executable_path_names_the_program() {
        let words = |parts: &[&str]| argv(parts).expect("argv");
        let native = words(&["/x/claude/versions/2.1.0", "claude"]);
        assert!(super::runs_agent(&native, "claude", true));
        let script = words(&["/bin/bash", "/bin/bash", "/x/bin/agy"]);
        assert!(super::runs_agent(&script, "agy", true));
        let editor = words(&["/usr/bin/vim", "vim", "cursor.rs"]);
        assert!(!super::runs_agent(&editor, "cursor", true));
    }

    /// `parse_env_pairs` skips what it cannot name or decode: an entry
    /// without `=`, a non-UTF-8 entry; an empty value is a value.
    #[test]
    fn parse_env_pairs_skips_unnamable_and_undecodable_entries() {
        assert_eq!(
            parse_env_pairs(&[
                b"V=x y".as_slice(),
                b"NOEQ",
                &[b'B', b'a', b'd', 0xFF],
                b"E="
            ]),
            [
                ("V".to_string(), "x y".to_string()),
                ("E".to_string(), "".to_string()),
            ]
        );
    }

    /// A blob that ends inside the argv region (corrupt or mid-exec) is
    /// `None`, never a partial guess.
    #[cfg(target_os = "macos")]
    #[test]
    fn parse_procargs_rejects_a_blob_truncated_inside_argv() {
        let mut buf = blob(3, "/bin/prog", &["prog", "only-two"], &[]);
        buf.truncate(buf.len() - 1);
        assert_eq!(parse_procargs(&buf), None);
    }

    /// The walk answers the AGENT's pid, not the pane child's: the shell
    /// (root) is skipped and the grandchild that matches the label wins;
    /// a label matching only the root names the root.
    #[test]
    fn agent_pid_resolves_the_descendant_not_the_pane_child_alone() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (2100, 100, argv(&["node", "/x/y/claude-cli/cli.js"])),
        ]);
        assert_eq!(table.agent_pid(100, "claude"), Some(2100));
        let direct = ProcessTable::with_fixed_argv(&[(100, 1, argv(&["pi"]))]);
        assert_eq!(direct.agent_pid(100, "pi"), Some(100));
        let no_match = ProcessTable::with_fixed_argv(&[(100, 1, argv(&["-zsh"]))]);
        assert_eq!(no_match.agent_pid(100, "pi"), None);
    }

    /// A shell `-c` payload that merely MENTIONS the label does not match:
    /// `claude.log` inside a tail command hits the dot-suffix rule, and
    /// without the payload skip the claim would pin to the wrapper shell
    /// (the sweep could never clear it) and an env capture would read the
    /// shell's env. A real agent behind the wrapper still matches as its
    /// own process.
    #[test]
    fn the_walk_skips_a_shell_payload_that_merely_mentions_the_label() {
        let table = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (200, 100, argv(&["zsh", "-c", "tail -f /logs/claude.log"])),
        ]);
        assert_eq!(table.agent_pid(100, "claude"), None);
        assert_eq!(
            table.agent_alive(100, "claude"),
            Liveness::Mismatch,
            "the mention is provable absence — the sweep may clear the claim"
        );
        let real = ProcessTable::with_fixed_argv(&[
            (100, 1, argv(&["-zsh"])),
            (200, 100, argv(&["sh", "-c", "claude --resume x"])),
            (300, 200, argv(&["claude", "--resume", "x"])),
        ]);
        assert_eq!(real.agent_pid(100, "claude"), Some(300));
    }

    /// The env read runs against a real child process spawned with hostile
    /// values, end to end through the platform reader (macOS
    /// KERN_PROCARGS2, Linux /proc/pid/environ): shell-exported config
    /// that a parent-shell or daemon-env reconstruction would miss.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_real_env_read_sees_a_child_process_env() {
        if !test_kernel_exposes_child_env() {
            eprintln!(
                "skipping: the kernel strips other-process env (capability probe negative — \
                 macOS 27.2+ returns an argv-only KERN_PROCARGS2 blob)"
            );
            return;
        }
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 30"])
            .env("PAR_TEST_ENV", "a b\nc=d=e")
            .spawn()
            .expect("sh spawns");
        let pid = child.id() as i32;
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let env = loop {
            match read_env(pid) {
                Some(env) if env.iter().any(|(k, _)| k == "PAR_TEST_ENV") => break env,
                _ if std::time::Instant::now() >= deadline => panic!("env never readable"),
                _ => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            env.iter().find(|(k, _)| *k == "PAR_TEST_ENV"),
            Some(&("PAR_TEST_ENV".to_string(), "a b\nc=d=e".to_string())),
            "{env:?}"
        );
    }
}
