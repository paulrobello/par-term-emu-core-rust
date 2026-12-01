//! Pattern grammar, validation, and rule matching against a pane snapshot.

use crate::mux::foreground::{Liveness, ProcessTable};
use regex::Regex;
use serde::Deserialize;

/// The states a rule may assert. `unknown` is not among them: it is the
/// absence of a match, produced by no rule at all.
/// The states a rule may store; `question` marks a dialog asking the
/// user to choose (permission prompts, pickers), blocked-class for
/// notifications and the prompt verbs.
const VALID_STATES: &[&str] = &["working", "blocked", "question", "done", "idle"];

/// The rule id the scrape tier stores for a fallback `idle`: a set with
/// `idle_fallback = true`, no rule matching, the agent's process alive.
pub const IDLE_FALLBACK_RULE: &str = "idle_fallback";

/// One agent's pattern file, exactly as written. `updated_at` stays in the
/// TOML as human-readable audit data; only `version` is surfaced (in
/// shadow logs), so only that is deserialized.
#[derive(Debug, Deserialize)]
struct PatternSet {
    id: String,
    version: String,
    #[serde(default)]
    aliases: Vec<String>,
    /// herdr's engine default for a known agent
    /// (`DEFAULT_KNOWN_AGENT_IDLE_FALLBACK`): no matching rule reads as
    /// `idle` — here only while the process table proves the agent runs in
    /// the pane. Opt-in per set, for agents whose CLIs draw no idle marker
    /// a rule could match.
    #[serde(default)]
    idle_fallback: bool,
    #[serde(default)]
    rules: Vec<Rule>,
}

/// One rule: a state, a priority, a region, and a condition tree.
#[derive(Debug, Deserialize)]
struct Rule {
    id: String,
    state: String,
    priority: i64,
    region: String,
    #[serde(flatten)]
    cond: Cond,
}

/// A condition tree — herdr's matcher vocabulary with the AND/OR structure
/// made explicit: present clauses AND together, every list is ALL
/// (`contains`, `regex`, `line_regex`), and the group clauses compose.
#[derive(Debug, Default, Deserialize)]
struct Cond {
    /// ALL of these substrings must appear in the region text.
    #[serde(default)]
    contains: Vec<String>,
    /// ALL of these regexes must match the region text (multiline allowed).
    #[serde(default)]
    regex: Vec<String>,
    /// ALL of these regexes must match, each at least one line of the region.
    #[serde(default)]
    line_regex: Vec<String>,
    /// ANY sub-condition matches.
    #[serde(default)]
    any: Vec<Cond>,
    /// ALL sub-conditions match.
    #[serde(default)]
    all: Vec<Cond>,
    /// NO sub-condition matches.
    #[serde(default)]
    not: Vec<Cond>,
}

/// A compiled condition tree.
#[derive(Clone)]
struct CompiledCond {
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
    any: Vec<CompiledCond>,
    all: Vec<CompiledCond>,
    not: Vec<CompiledCond>,
}

/// A compiled rule, its region parsed and regexes built.
#[derive(Clone)]
struct CompiledRule {
    id: String,
    state: String,
    priority: i64,
    region: Region,
    /// The region as written, for `agent-explain`.
    region_text: String,
    cond: CompiledCond,
}

/// One agent's compiled rules, ordered highest priority first (file order
/// breaks ties, matching herdr). Cloned per alias key so lookups stay
/// borrows. `version` rides along so shadow logging can name what was
/// shadowed — a stale bundled set is auditable from the daemon log.
#[derive(Clone)]
pub struct CompiledSet {
    rules: Vec<CompiledRule>,
    pub(super) version: String,
    /// The set's `id`, which the fallback's liveness probe also accepts,
    /// so an alias label (`github-copilot`) finds a `copilot` process.
    id: String,
    /// See [`PatternSet::idle_fallback`].
    idle_fallback: bool,
    /// Where the set came from: `bundled:patterns/<id>.toml`, or the
    /// override file's path. `agent-explain` names it.
    pub(super) origin: String,
}

/// The regions a v1 rule can look at. herdr's engine-v3 regions (prompt
/// markers, horizontal rules, the prompt box) are deliberately absent —
/// rules needing them were not ported.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Region {
    /// The pane terminal's OSC 0/2 title.
    OscTitle,
    /// The whole visible screen.
    Whole,
    /// The last N non-empty screen lines.
    BottomNonEmptyLines(usize),
    /// The first N non-empty screen lines.
    TopNonEmptyLines(usize),
}

/// Parse a region as written in a pattern file.
fn parse_region(raw: &str) -> Result<Region, String> {
    if raw == "osc_title" {
        return Ok(Region::OscTitle);
    }
    if raw == "whole" {
        return Ok(Region::Whole);
    }
    for (prefix, bottom) in [
        ("bottom_non_empty_lines(", true),
        ("top_non_empty_lines(", false),
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let count = rest
                .strip_suffix(')')
                .ok_or_else(|| format!("unterminated region `{raw}`"))?;
            let count: usize = count
                .parse()
                .map_err(|_| format!("bad region count in `{raw}`"))?;
            return Ok(if bottom {
                Region::BottomNonEmptyLines(count)
            } else {
                Region::TopNonEmptyLines(count)
            });
        }
    }
    Err(format!("unknown region `{raw}`"))
}

impl CompiledCond {
    /// Compile one condition tree, building every regex up front so a
    /// malformed pattern fails at load, never mid-scrape.
    fn compile(cond: &Cond) -> Result<CompiledCond, String> {
        let build = |patterns: &[String]| -> Result<Vec<Regex>, String> {
            patterns
                .iter()
                .map(|pattern| {
                    Regex::new(pattern).map_err(|err| format!("bad regex `{pattern}`: {err}"))
                })
                .collect()
        };
        let compiled = CompiledCond {
            // herdr parity: contains needles lowercase at compile and the
            // region text lowercases at match (herdr detect/manifest.rs
            // compile_gate/compiled_rule_matches), so a real-cased agent
            // screen ("Do you want to proceed?") hits rules authored in
            // lowercase. regex/line_regex stay case-sensitive as written.
            contains: cond
                .contains
                .iter()
                .map(|needle| needle.to_lowercase())
                .collect(),
            regex: build(&cond.regex)?,
            line_regex: build(&cond.line_regex)?,
            any: cond
                .any
                .iter()
                .map(CompiledCond::compile)
                .collect::<Result<Vec<_>, String>>()?,
            all: cond
                .all
                .iter()
                .map(CompiledCond::compile)
                .collect::<Result<Vec<_>, String>>()?,
            not: cond
                .not
                .iter()
                .map(CompiledCond::compile)
                .collect::<Result<Vec<_>, String>>()?,
        };
        if compiled.is_vacuous() {
            return Err("condition matches everything (no clause present)".to_string());
        }
        Ok(compiled)
    }

    /// A condition with every clause empty would match anything; load
    /// rejects it rather than shipping an always-true rule.
    fn is_vacuous(&self) -> bool {
        self.contains.is_empty()
            && self.regex.is_empty()
            && self.line_regex.is_empty()
            && self.any.is_empty()
            && self.all.is_empty()
            && self.not.is_empty()
    }

    /// Whether this condition holds for a region. Absent clauses do not
    /// constrain: an empty `regex` list is not "nothing matched", it is
    /// "no regex clause" — the difference between AND-of-present-clauses
    /// and a chain of vacuous-any failures.
    fn matches(&self, text: &str, lines: &[&str]) -> bool {
        if !self.contains.is_empty() {
            let lower_text = text.to_lowercase();
            if !self.contains.iter().all(|n| lower_text.contains(n)) {
                return false;
            }
        }
        if !self.regex.is_empty() && !self.regex.iter().all(|re| re.is_match(text)) {
            return false;
        }
        if !self.line_regex.is_empty()
            && !self
                .line_regex
                .iter()
                .all(|re| lines.iter().any(|line| re.is_match(line)))
        {
            return false;
        }
        if !self.any.is_empty() && !self.any.iter().any(|cond| cond.matches(text, lines)) {
            return false;
        }
        if !self.all.is_empty() && !self.all.iter().all(|cond| cond.matches(text, lines)) {
            return false;
        }
        if !self.not.is_empty() && self.not.iter().any(|cond| cond.matches(text, lines)) {
            return false;
        }
        true
    }
}

/// What one pane looks like to the pattern engine — the only inputs v1
/// regions need, gathered under one read of the pane's terminal.
pub struct PaneSnapshot {
    /// The pane terminal's current OSC 0/2 title.
    pub title: String,
    /// The pane terminal's visible screen, one rtrimmed line per row.
    pub screen: String,
}

/// The region text a rule runs against.
fn region_text<'a>(region: &Region, snapshot: &'a PaneSnapshot) -> std::borrow::Cow<'a, str> {
    match region {
        Region::OscTitle => std::borrow::Cow::Borrowed(&snapshot.title),
        Region::Whole => std::borrow::Cow::Borrowed(&snapshot.screen),
        Region::BottomNonEmptyLines(count) => {
            let non_empty: Vec<&str> = snapshot
                .screen
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            let start = non_empty.len().saturating_sub(*count);
            std::borrow::Cow::Owned(non_empty[start..].join("\n"))
        }
        Region::TopNonEmptyLines(count) => {
            let non_empty: Vec<&str> = snapshot
                .screen
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            std::borrow::Cow::Owned(
                non_empty
                    .iter()
                    .take(*count)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
    }
}

impl CompiledSet {
    /// Compile one pattern file: parse, validate states/regions/regexes,
    /// and order highest priority first with file order breaking ties.
    /// Returns the compiled set plus the id and aliases to key it under.
    pub(super) fn compile(text: &str) -> Result<(CompiledSet, String, Vec<String>), String> {
        let set: PatternSet =
            toml::from_str(text).map_err(|err| format!("TOML parse failed: {err}"))?;
        let mut rules = Vec::with_capacity(set.rules.len());
        for rule in &set.rules {
            if !VALID_STATES.contains(&rule.state.as_str()) {
                return Err(format!(
                    "rule `{}` has state `{}` (want one of {VALID_STATES:?})",
                    rule.id, rule.state
                ));
            }
            rules.push(CompiledRule {
                id: rule.id.clone(),
                state: rule.state.clone(),
                priority: rule.priority,
                region: parse_region(&rule.region)?,
                region_text: rule.region.clone(),
                cond: CompiledCond::compile(&rule.cond)
                    .map_err(|err| format!("rule `{}`: {err}", rule.id))?,
            });
        }
        // Stable sort: equal priorities keep file order, herdr's tie-break.
        rules.sort_by_key(|rule| std::cmp::Reverse(rule.priority));
        let id = set.id;
        let aliases = set.aliases;
        Ok((
            CompiledSet {
                rules,
                version: set.version,
                id: id.clone(),
                idle_fallback: set.idle_fallback,
                origin: format!("bundled:patterns/{id}.toml"),
            },
            id,
            aliases,
        ))
    }

    /// Where this set was loaded from: `bundled:patterns/<id>.toml` or an
    /// override file's path.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The set's `version` field.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Whether the set opts into the idle fallback ([`IDLE_FALLBACK_RULE`]).
    pub fn idle_fallback(&self) -> bool {
        self.idle_fallback
    }

    /// The fallback verdict for a pane no rule matched: `idle` when the set
    /// opts in and the process table proves the agent (under its label or
    /// the set's id) runs in the pane's process tree. No table (Windows)
    /// proves nothing, so the pane stays unknown.
    pub(super) fn fallback(
        &self,
        label: &str,
        child_pid: Option<u32>,
        table: Option<&ProcessTable>,
    ) -> Option<(&'static str, &'static str)> {
        if !self.idle_fallback {
            return None;
        }
        let (table, pid) = (table?, child_pid?);
        [label, self.id.as_str()]
            .iter()
            .any(|name| table.agent_alive(pid, name) == Liveness::Matches)
            .then_some(("idle", IDLE_FALLBACK_RULE))
    }

    /// The rule the scrape tick would pick, with what `agent-explain`
    /// reports about it, plus how many rules the set holds.
    pub fn explain(&self, snapshot: &PaneSnapshot) -> (Option<RuleMatch<'_>>, usize) {
        let matched = self.rules.iter().find_map(|rule| {
            let text = region_text(&rule.region, snapshot);
            let lines: Vec<&str> = text.lines().collect();
            rule.cond.matches(&text, &lines).then_some(RuleMatch {
                id: &rule.id,
                state: &rule.state,
                priority: rule.priority,
                region: &rule.region_text,
            })
        });
        (matched, self.rules.len())
    }

    /// The highest-priority matching rule's state and id, or None when no
    /// rule matches — which IS the `unknown` the honesty rule requires.
    pub(super) fn evaluate(&self, snapshot: &PaneSnapshot) -> Option<(&str, &str)> {
        for rule in &self.rules {
            let text = region_text(&rule.region, snapshot);
            let lines: Vec<&str> = text.lines().collect();
            if rule.cond.matches(&text, &lines) {
                return Some((rule.state.as_str(), rule.id.as_str()));
            }
        }
        None
    }

    /// Whether any rule asserting `want` matches, with the rule's id —
    /// the screen-is-truth probe the hook-authority overrides use: a
    /// question rule that loses the priority race to a working title
    /// still names a question on screen.
    pub(super) fn matches_state(
        &self,
        snapshot: &PaneSnapshot,
        want: &str,
    ) -> Option<(&str, &str)> {
        for rule in &self.rules {
            if rule.state.as_str() != want {
                continue;
            }
            let text = region_text(&rule.region, snapshot);
            let lines: Vec<&str> = text.lines().collect();
            if rule.cond.matches(&text, &lines) {
                return Some((rule.state.as_str(), rule.id.as_str()));
            }
        }
        None
    }
}

/// The rule a scrape picks for a snapshot, as `agent-explain` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleMatch<'a> {
    /// The rule's `id`.
    pub id: &'a str,
    /// The state it asserts.
    pub state: &'a str,
    /// Its priority.
    pub priority: i64,
    /// Its region, as written in the pattern file.
    pub region: &'a str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::scrape::ScrapeEngine;

    #[test]
    fn claude_title_rules_read_working_idle_and_unknown() {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("claude").expect("claude bundled");

        // The braille spinner prefix is claude's working title.
        let working = PaneSnapshot {
            title: "⠋ Thinking hard".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&working)
                .map(|(state, rule)| (state.to_string(), rule.to_string())),
            Some(("working".to_string(), "osc_title_working".to_string()))
        );

        // "✳ " is claude's idle title.
        let idle = PaneSnapshot {
            title: "✳ ready".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&idle).map(|(s, _)| s.to_string()),
            Some("idle".to_string())
        );

        // A plain title matches nothing: unknown, by absence.
        let unknown = PaneSnapshot {
            title: "zsh".to_string(),
            screen: String::new(),
        };
        assert_eq!(set.evaluate(&unknown), None, "no match is no state");
    }

    #[test]
    fn claude_question_rules_match_mixed_case_prompts() {
        // herdr parity: the ported needles are authored lowercase, but real
        // claude chrome renders mixed case ("Bash command", "Do you want to
        // proceed?"), so contains matching must fold case on both sides or
        // the question rules never fire on a real screen (card
        // 01a0d9b38b0c7780a67f3a14e73e4bcd).
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("claude").expect("claude bundled");
        let snapshot = PaneSnapshot {
            title: "✳ ready".to_string(),
            screen: concat!(
                "╭─ Bash command ──────────────────────────────╮\n",
                "│ cat /etc/hosts                              │\n",
                "╰─────────────────────────────────────────────╯\n",
                "  Do you want to proceed?\n",
                "  ❯ 1. Yes\n",
                "    2. Yes, and don't ask again this session\n",
                "    3. No, and tell Claude what to do differently\n",
                "  Esc to cancel\n",
            )
            .to_string(),
        };
        assert_eq!(
            set.evaluate(&snapshot)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("question".to_string(), "bash_permission_prompt".to_string()))
        );
    }

    #[test]
    fn claude_question_rules_match_a_captured_real_prompt() {
        // Captured 2026-09-25 from a live Claude Code v2.1.282 session
        // (PTY 100x30, /tmp/claude-capture, bash permission prompt for
        // `cat /etc/hosts`) via this crate's own PtyTerminal — original
        // casing preserved. Against the pre-fix case-sensitive contains,
        // this screen matched no question rule and the pane read idle.
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("claude").expect("claude bundled");
        let snapshot = PaneSnapshot {
            title: "✳ ready".to_string(),
            screen: concat!(
                "\n",
                " ▐▛███▛█   Claude Code v2.1.282\n",
                "▝▜██████▀  GLM-5.3-flash with high effort · API Usage Billing\n",
                " ▝▝   ▝▝   /private/tmp/claude-capture\n",
                "\n",
                "\n",
                "❯ Run this exact bash command: cat /etc/hosts\n",
                "\n",
                "  Displaying contents of /etc/hosts\n",
                "  ⎿  $ cat /etc/hosts\n",
                "\n",
                "────────────────────────────────────────────────────────────────────────────────────────────────────\n",
                " Bash command\n",
                " Tip: auto mode handles these prompts for you — choose \"switch to auto mode\" below\n",
                "\n",
                "   cat /etc/hosts\n",
                "   Display contents of /etc/hosts\n",
                "\n",
                " Do you want to proceed?\n",
                " ❯ 1. Yes\n",
                "   2. Yes, allow reading from /private/etc from this project\n",
                "   3. Yes, and switch to auto mode · auto mode handles these prompts for you\n",
                "   4. No\n",
                "\n",
                " Esc to cancel · Tab to amend\n",
            )
            .to_string(),
        };
        assert_eq!(
            set.evaluate(&snapshot)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("question".to_string(), "bash_permission_prompt".to_string()))
        );
    }

    #[test]
    fn btw_overlay_needs_every_pattern_not_any() {
        // herdr parity (card 01a0da96d5c57ac08001102bf9234145): herdr's
        // compiled_gate_matches requires EVERY regex/line_regex pattern to
        // match; the port fired on ANY, so a bare "/btw" line without the
        // esc-to-close footer read "working" where herdr reads nothing.
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("claude").expect("claude bundled");

        let one_of_two = PaneSnapshot {
            title: "zsh".to_string(),
            screen: "  /btw what does this do\n".to_string(),
        };
        assert_eq!(
            set.evaluate(&one_of_two),
            None,
            "one line_regex pattern of two is not a match"
        );

        let both = PaneSnapshot {
            title: "zsh".to_string(),
            screen: "  /btw what does this do\nhere is the answer\n  esc to close".to_string(),
        };
        assert_eq!(
            set.evaluate(&both)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("working".to_string(), "btw_overlay_working".to_string()))
        );
    }

    #[test]
    fn codex_startup_update_needs_every_regex() {
        // Same all-of contract on the top-level regex list: startup_update
        // carries two patterns and must need both. With one present the
        // pane's honest reading is the idle title rule, not blocked.
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("codex").expect("codex bundled");

        let one_of_two = PaneSnapshot {
            title: "codex".to_string(),
            screen: concat!(
                "Update available!\n",
                "Update now\n",
                "Skip until next version\n",
            )
            .to_string(),
        };
        assert_eq!(
            set.evaluate(&one_of_two)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("idle".to_string(), "osc_title_idle".to_string())),
            "one regex pattern of two must not fire startup_update"
        );

        let both = PaneSnapshot {
            title: "codex".to_string(),
            screen: concat!(
                "Update available!\n",
                "Update now\n",
                "Skip until next version\n",
                "Press enter to continue\n",
            )
            .to_string(),
        };
        assert_eq!(
            set.evaluate(&both)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("blocked".to_string(), "startup_update".to_string()))
        );
    }

    #[test]
    fn claude_content_rule_beats_a_stale_title() {
        // Question permission chrome outranks an idle title (priority 980
        // over 250), exercised through the bottom-lines region.
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("claude").expect("claude bundled");
        let snapshot = PaneSnapshot {
            title: "✳ ready".to_string(),
            screen: "❯ ls\n  do you want to proceed?\n  ❯ 1. Yes\n  2. No\nesc to cancel\n"
                .to_string(),
        };
        assert_eq!(
            set.evaluate(&snapshot).map(|(s, _)| s.to_string()),
            Some("question".to_string())
        );
    }

    #[test]
    fn codex_weak_blocker_ignores_text_typed_at_the_prompt() {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("codex").expect("codex bundled");
        // "[y/n]" sitting on the trailing prompt line is the user typing,
        // not a dialog — the port's added `not` guard. The pane may read
        // idle (the user IS at an idle prompt, the title rule's honest
        // reading); it must not read blocked.
        let typed = PaneSnapshot {
            title: "codex".to_string(),
            screen: "› should I run [y/n]\n".to_string(),
        };
        if let Some((state, _)) = set.evaluate(&typed) {
            assert_ne!(state, "blocked", "prompt typing is not a dialog");
        }
        // The same text above a live (sparkled) prompt marker is stale
        // prompt residue in herdr's reading — also never blocked.
        let stale = PaneSnapshot {
            title: "codex".to_string(),
            screen: "[y/n]\n›⠐\n".to_string(),
        };
        if let Some((state, _)) = set.evaluate(&stale) {
            assert_ne!(state, "blocked", "stale prompt is not a dialog");
        }
    }

    #[test]
    fn grok_footer_and_title_rules_rank() {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("grok").expect("grok bundled");

        // Permission footer hints read as question at priority 1190 even
        // against a busy-looking title (spinner rule is 1000).
        let dialog = PaneSnapshot {
            title: "⠧ building".to_string(),
            screen: "┃  1 (●) Yes, proceed\n1/3:select │ Ctrl+o:yolo │ Ctrl+c:cancel\n".to_string(),
        };
        assert_eq!(
            set.evaluate(&dialog).map(|(s, _)| s.to_string()),
            Some("question".to_string())
        );

        // The [stop] chip marks a live turn.
        let working = PaneSnapshot {
            title: "my session - grok".to_string(),
            screen: "⠴ Explore /tmp + 1 more… 5.6s   19s ⇣29.7k [stop]\n".to_string(),
        };
        assert_eq!(
            set.evaluate(&working).map(|(s, _)| s.to_string()),
            Some("working".to_string())
        );

        // The resting title reads idle.
        let idle = PaneSnapshot {
            title: "grok".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&idle).map(|(s, _)| s.to_string()),
            Some("idle".to_string())
        );
    }

    #[test]
    fn muse_rules_read_trust_approval_working_and_idle() {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("muse").expect("muse bundled");

        // The trust screen is a real blocker (herdr's capture shape).
        let trust = PaneSnapshot {
            title: String::new(),
            screen: concat!(
                "Do you trust this workspace?\n",
                "Workspace: /tmp/proj\n",
                "⟩ 1  Trust and continue\n",
                "  2  Quit\n",
            )
            .to_string(),
        };
        assert_eq!(
            set.evaluate(&trust)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some((
                "question".to_string(),
                "workspace_trust_blocked".to_string()
            ))
        );

        // The paired picker controls distinguish a real question from
        // transcript text that happens to mention the phrases.
        let picker = PaneSnapshot {
            title: String::new(),
            screen: "Which tool?\nEnter to select · ↑/↓ to move · Tab for an optional note\n"
                .to_string(),
        };
        assert_eq!(
            set.evaluate(&picker).map(|(s, _)| s.to_string()),
            Some("question".to_string())
        );

        // A working turn names its interrupt hint.
        let working = PaneSnapshot {
            title: String::new(),
            screen: "◆ Working (designing · esc to interrupt)\n".to_string(),
        };
        assert_eq!(
            set.evaluate(&working).map(|(s, _)| s.to_string()),
            Some("working".to_string())
        );

        // The idle prompt is the `⟩` line; a bare shell prompt behind an
        // exited agent must NOT read idle for muse.
        let idle = PaneSnapshot {
            title: String::new(),
            screen: "probello@MacDaddy:~\n❯ \n⟩ \n".to_string(),
        };
        assert_eq!(
            set.evaluate(&idle).map(|(s, _)| s.to_string()),
            Some("idle".to_string())
        );
        let not_muse = PaneSnapshot {
            title: String::new(),
            screen: "probello@MacDaddy:~\n❯ \n".to_string(),
        };
        assert_eq!(set.evaluate(&not_muse), None, "no muse signal, no state");

        // The model · effort · cwd footer is the idle fallback.
        let footer = PaneSnapshot {
            title: String::new(),
            screen: "muse-spark-1.2 · medium · ~/proj\n".to_string(),
        };
        assert_eq!(
            set.evaluate(&footer).map(|(s, _)| s.to_string()),
            Some("idle".to_string())
        );
    }

    /// agy (Antigravity CLI) draws a braille-spinner status line above its
    /// boxed prompt while a turn runs (captured live, agy 1.5.15), and no
    /// marker at all while idle: the spinner is the only rule, and the
    /// idle verdict is the process-gated fallback.
    #[test]
    fn agy_rules_read_the_spinner_line_as_working() {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for("agy").expect("agy bundled");
        assert!(set.idle_fallback(), "idle is the process-gated fallback");
        for alias in ["antigravity", "antigravity-cli"] {
            assert!(engine.set_for(alias).is_some(), "{alias} alias");
        }

        let rule = |screen: &str| {
            set.evaluate(&PaneSnapshot {
                title: String::new(),
                screen: screen.to_string(),
            })
            .map(|(s, r)| (s.to_string(), r.to_string()))
        };
        let frame = |status: &str| {
            format!(
                "> write a story\n{status}\n{bar}\n>\n{bar}\nGemini 4 Neon (High) | ctx 0% | $0 | /w\n",
                bar = "─".repeat(60)
            )
        };
        for status in [
            "⢿  Generating...",
            "⣾  Working...",
            "⡿  Running command...",
            "⣽  The third paragraph currently contains 87 words...",
        ] {
            assert_eq!(
                rule(&frame(status)),
                Some(("working".to_string(), "spinner_working".to_string())),
                "{status}"
            );
        }

        // The idle and interrupted screens carry no spinner line, so no rule
        // matches and the fallback owns the idle verdict.
        assert_eq!(rule(&frame("")), None, "idle screen");
        assert_eq!(
            rule(&frame(
                "  ⎿  Interrupted · What should Antigravity CLI do instead?"
            )),
            None,
            "interrupted screen"
        );
    }

    /// Evaluate `screen` against `agent`'s bundled set: (state, rule id).
    fn scrape_screen(agent: &str, screen: &str) -> Option<(String, String)> {
        let engine = ScrapeEngine::load(None);
        let set = engine.set_for(agent).expect("bundled");
        set.evaluate(&PaneSnapshot {
            title: String::new(),
            screen: screen.to_string(),
        })
        .map(|(state, rule)| (state.to_string(), rule.to_string()))
    }

    fn rule_of(agent: &str, screen: &str) -> Option<String> {
        scrape_screen(agent, screen).map(|(_, rule)| rule)
    }

    #[test]
    fn droid_rules_read_approval_menu_and_working() {
        let approval = concat!(
            "Execute command: rm -rf build\n",
            "> Yes, allow\n",
            "  No, cancel\n",
            "Use ↑↓ to navigate, Enter to select, Esc to cancel\n",
        );
        assert_eq!(
            scrape_screen("droid", approval),
            Some((
                "question".to_string(),
                "execute_selection_blocker".to_string()
            ))
        );
        assert_eq!(
            rule_of(
                "droid",
                "Pick a model\n↑↓ navigate · enter select · esc cancel\n"
            )
            .as_deref(),
            Some("selection_menu_blocker")
        );
        // The braille spinner outranks the bare stop hint.
        assert_eq!(
            rule_of("droid", "⠋ Thinking… (esc to stop)\n").as_deref(),
            Some("spinner_stop_working")
        );
        assert_eq!(
            rule_of("droid", "Running tool (esc to stop)\n").as_deref(),
            Some("stop_hint_working")
        );
        assert_eq!(scrape_screen("droid", "> \n"), None, "no signal, no state");
    }

    #[test]
    fn copilot_rules_read_selection_and_working() {
        let selection = concat!(
            "Allow this command?\n",
            "❯ 1. Yes\n",
            "  2. No\n",
            "↑↓ to navigate · Enter to select · Esc to cancel\n",
        );
        assert_eq!(
            scrape_screen("copilot", selection),
            Some(("question".to_string(), "selection_blocker".to_string()))
        );
        assert_eq!(
            rule_of("copilot", "◎ Waiting for background agents · 12s\n").as_deref(),
            Some("background_agents_working")
        );
        // The cancel hint without a select/confirm control is a turn.
        assert_eq!(
            scrape_screen("copilot", "∙ Thinking (Esc to cancel)\n"),
            Some(("working".to_string(), "working_cancel_hint".to_string()))
        );
        assert_eq!(scrape_screen("copilot", "> \n"), None);
        assert!(ScrapeEngine::load(None).set_for("ghcs").is_some());
    }

    #[test]
    fn cursor_rules_read_approvals_and_working() {
        let write = concat!(
            "src/main.rs\n",
            "Write to this file?\n",
            "→ Proceed (y)\n",
            "  Reject & propose changes (esc or n or p)\n",
        );
        assert_eq!(
            scrape_screen("cursor", write),
            Some(("question".to_string(), "write_file_approval".to_string()))
        );
        let run = concat!(
            "Waiting for approval...\n",
            "Run this command?\n",
            "→ Run (once) (y)\n",
            "  Skip (esc or n)\n",
        );
        assert_eq!(rule_of("cursor", run).as_deref(), Some("approval_prompt"));
        assert_eq!(
            rule_of("cursor", "⬢ Generating\n  ctrl+c to stop\n").as_deref(),
            Some("stop_hint_working")
        );
        assert_eq!(
            rule_of("cursor", "2 background tasks\n").as_deref(),
            Some("background_task_status_working")
        );
        assert_eq!(
            scrape_screen("cursor", "⠋ Reading files\n"),
            Some(("working".to_string(), "spinner_working".to_string()))
        );
        assert_eq!(scrape_screen("cursor", "→ Add a follow-up\n"), None);
    }
}
