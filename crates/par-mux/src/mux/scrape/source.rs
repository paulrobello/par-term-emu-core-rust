//! Bundled and local pattern sources, indexed by agent id and alias.

use super::matcher::CompiledSet;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// The bundled pattern sets, one per scrape-supported agent. pi and omp
/// need none (they report state through hooks); muse joins with herdr's
/// proven captures — its hooks run with a cleared environment, so identity
/// arrives by hook and state by scrape, the claude shape. droid, copilot,
/// and cursor follow the same split: a session hook for identity, these
/// sets for state. Each key must equal its file's TOML `id`.
const BUNDLED_PATTERNS: &[(&str, &str)] = &[
    ("claude", include_str!("../patterns/claude.toml")),
    ("codex", include_str!("../patterns/codex.toml")),
    ("grok", include_str!("../patterns/grok.toml")),
    ("muse", include_str!("../patterns/muse.toml")),
    ("droid", include_str!("../patterns/droid.toml")),
    ("copilot", include_str!("../patterns/copilot.toml")),
    ("cursor", include_str!("../patterns/cursor.toml")),
    ("kimi", include_str!("../patterns/kimi.toml")),
    ("qwen", include_str!("../patterns/qwen.toml")),
    ("qodercli", include_str!("../patterns/qodercli.toml")),
    ("devin", include_str!("../patterns/devin.toml")),
    ("gemini", include_str!("../patterns/gemini.toml")),
    ("amp", include_str!("../patterns/amp.toml")),
    ("agy", include_str!("../patterns/agy.toml")),
];

/// The loaded pattern sets, keyed by agent id and alias.
pub struct ScrapeEngine {
    sets: HashMap<String, CompiledSet>,
}

impl ScrapeEngine {
    /// Load the bundled sets, shadowed per agent by `<override_dir>/<agent>.toml`.
    ///
    /// An override that fails to parse or validate falls back to the
    /// bundled set with a warning on stderr (the daemon's status channel);
    /// a file for an agent with no bundled set adds that agent. `None`
    /// loads bundled only — the in-process shape tests use.
    pub fn load(override_dir: Option<&Path>) -> ScrapeEngine {
        let mut engine = ScrapeEngine {
            sets: HashMap::new(),
        };
        for (agent, text) in BUNDLED_PATTERNS {
            let Ok((mut set, mut id, mut aliases)) = CompiledSet::compile(text) else {
                // A bundled set that fails to compile is a build bug; say
                // so loudly and keep serving the other agents.
                log::warn!("par-mux: bundled `{agent}` patterns failed to compile");
                continue;
            };
            if let Some(dir) = override_dir {
                let path = dir.join(format!("{agent}.toml"));
                if path.exists() {
                    match crate::mux::config::read_config_text(&path) {
                        Ok(text) => match CompiledSet::compile(&text) {
                            Ok((mut shadow, shadow_id, shadow_aliases)) => {
                                shadow.origin = path.display().to_string();
                                log::warn!(
                                    "par-mux: agent patterns for `{agent}` overridden by {} (v{} shadows bundled v{})",
                                    path.display(),
                                    shadow.version,
                                    set.version
                                );
                                set = shadow;
                                id = shadow_id;
                                aliases = shadow_aliases;
                            }
                            Err(err) => {
                                log::warn!(
                                    "par-mux: override {} failed ({err}); using bundled v{}",
                                    path.display(),
                                    set.version
                                );
                            }
                        },
                        Err(err) => {
                            log::warn!(
                                "par-mux: override {} unreadable ({err}); using bundled",
                                path.display()
                            );
                        }
                    }
                }
            }
            engine.index(set, &id, &aliases);
        }
        // Overrides for agents with no bundled set add them — the same-day
        // escape hatch the T3 tier exists for, not limited to the bundled
        // three.
        if let Some(dir) = override_dir {
            let entries = match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(_) => return engine,
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(agent) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(agent) = agent.strip_suffix(".toml") else {
                    continue;
                };
                if engine.sets.contains_key(agent) {
                    continue;
                }
                if let Ok(text) = crate::mux::config::read_config_text(&path) {
                    if let Ok((mut set, id, aliases)) = CompiledSet::compile(&text) {
                        set.origin = path.display().to_string();
                        log::warn!(
                            "par-mux: agent patterns for `{agent}` loaded from {} (no bundled set)",
                            path.display()
                        );
                        engine.index(set, &id, &aliases);
                    } else {
                        log::warn!(
                            "par-mux: pattern file {} failed to compile; ignored",
                            path.display()
                        );
                    }
                }
            }
        }
        engine
    }

    /// The bundled-only engine, compiled once per process — what
    /// `agent-explain` reads when the tree carries no daemon engine.
    pub fn bundled() -> Arc<ScrapeEngine> {
        static BUNDLED: std::sync::OnceLock<Arc<ScrapeEngine>> = std::sync::OnceLock::new();
        Arc::clone(BUNDLED.get_or_init(|| Arc::new(ScrapeEngine::load(None))))
    }

    /// The compiled set for an agent label (id or alias), if any.
    pub fn set_for(&self, agent: &str) -> Option<&CompiledSet> {
        self.sets.get(agent)
    }

    /// The bundled set kinds, in table order — the fresh-pane detection
    /// walk's probe labels ([`super::tick::scrape_tick_with`]).
    pub(crate) fn agent_kinds(&self) -> impl Iterator<Item = &'static str> {
        BUNDLED_PATTERNS.iter().map(|(kind, _)| *kind)
    }

    /// Key one compiled set under its id and every alias.
    fn index(&mut self, set: CompiledSet, id: &str, aliases: &[String]) {
        for alias in aliases {
            self.sets.insert(alias.clone(), set.clone());
        }
        self.sets.insert(id.to_string(), set);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::scrape::PaneSnapshot;

    /// A minimal pattern set with one title rule, the shape override
    /// tests need.
    const OVERRIDE_SET: &str = r#"
id = "claude"
version = "test"
updated_at = "2026-09-22T00:00:00Z"

[[rules]]
id = "override_idle"
state = "idle"
priority = 100
region = "osc_title"
contains = ["Override Idle"]
"#;

    /// r2-daemon-09: a FIFO as a pattern file neither blocks the load nor
    /// costs the bundled set.
    #[cfg(unix)]
    #[test]
    fn a_fifo_pattern_file_does_not_block_the_load() {
        let dir = tempfile::tempdir().expect("temp dir");
        for name in ["claude.toml", "unbundled.toml"] {
            assert!(std::process::Command::new("mkfifo")
                .arg(dir.path().join(name))
                .status()
                .expect("mkfifo")
                .success());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let path = dir.path().to_path_buf();
        std::thread::spawn(move || tx.send(ScrapeEngine::load(Some(&path))));
        let engine = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the load blocked");
        assert!(engine.set_for("claude").is_some());
        assert!(engine.set_for("unbundled").is_none());
    }

    #[test]
    fn bundled_sets_compile_with_aliases() {
        let engine = ScrapeEngine::load(None);
        for agent in [
            "claude", "codex", "grok", "muse", "droid", "copilot", "cursor",
        ] {
            assert!(engine.set_for(agent).is_some(), "{agent} bundled");
        }
        assert!(engine.set_for("claude-code").is_some(), "claude alias");
        assert!(engine.set_for("grok-build").is_some(), "grok alias");
        assert!(engine.set_for("muse-code").is_some(), "muse alias");
        assert!(engine.set_for("github-copilot").is_some(), "copilot alias");
        assert!(engine.set_for("cursor-agent").is_some(), "cursor alias");
        // A bundled set that fails to compile is only logged and dropped,
        // so each file is compiled directly here; its id must also equal
        // the BUNDLED_PATTERNS key or the override lookup misses it.
        for (agent, text) in BUNDLED_PATTERNS {
            let (_, id, _) = CompiledSet::compile(text)
                .unwrap_or_else(|err| panic!("bundled {agent} fails to compile: {err}"));
            assert_eq!(&id, agent, "the TOML id is the bundled key");
        }
        assert!(engine.set_for("pi").is_none(), "pi reports by hook");
        assert!(engine.set_for("omp").is_none(), "omp reports by hook");
    }

    /// A fresh override directory per test: its name carries OS-provided
    /// randomness, so no other test run can collide with it (a
    /// `process::id()`-derived name repeats once the OS recycles the pid and
    /// would load a stale override left by an earlier run), and its `Drop`
    /// removes it even when an assertion fails.
    fn override_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("par-mux-scrape-")
            .tempdir()
            .expect("create override temp dir")
    }

    #[test]
    fn override_shadows_bundled_for_its_agent_only() {
        let tmp = override_dir();
        let dir = tmp.path();
        std::fs::write(dir.join("claude.toml"), OVERRIDE_SET).expect("write override");
        let engine = ScrapeEngine::load(Some(dir));

        let set = engine.set_for("claude").expect("claude present");
        let snapshot = PaneSnapshot {
            title: "Override Idle".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&snapshot)
                .map(|(s, r)| (s.to_string(), r.to_string())),
            Some(("idle".to_string(), "override_idle".to_string())),
            "the override's rule fired, not the bundled set"
        );
        // The bundled working rule is gone under the shadow.
        let working = PaneSnapshot {
            title: "⠋ Thinking hard".to_string(),
            screen: String::new(),
        };
        assert_eq!(set.evaluate(&working), None, "bundled rules are shadowed");

        // Other agents keep their bundled sets. Codex's title rule
        // (1100) outranks the flipped trust dialog (950), so the title
        // still reads blocked.
        let codex = engine.set_for("codex").expect("codex untouched");
        let snapshot = PaneSnapshot {
            title: "Action Required: trust".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            codex.evaluate(&snapshot).map(|(s, _)| s.to_string()),
            Some("blocked".to_string())
        );
    }

    #[test]
    fn a_broken_override_falls_back_to_bundled() {
        let tmp = override_dir();
        let dir = tmp.path();
        std::fs::write(dir.join("grok.toml"), "this is not toml [[[").expect("write junk");
        let engine = ScrapeEngine::load(Some(dir));

        let set = engine.set_for("grok").expect("grok still served");
        let idle = PaneSnapshot {
            title: "grok".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&idle).map(|(s, _)| s.to_string()),
            Some("idle".to_string()),
            "bundled rules survived the broken override"
        );
    }

    #[test]
    fn an_override_can_add_an_agent_with_no_bundled_set() {
        let tmp = override_dir();
        let dir = tmp.path();
        std::fs::write(
            dir.join("kimi.toml"),
            OVERRIDE_SET.replace("claude", "kimi"),
        )
        .expect("write");
        let engine = ScrapeEngine::load(Some(dir));
        let set = engine.set_for("kimi").expect("override-only agent loads");
        let snapshot = PaneSnapshot {
            title: "Override Idle".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&snapshot).map(|(s, _)| s.to_string()),
            Some("idle".to_string())
        );
    }

    /// A rule may assert `done` directly (herdr's derived state, as a
    /// pattern target).
    #[test]
    fn an_override_rule_can_match_done() {
        let tmp = override_dir();
        let dir = tmp.path();
        std::fs::write(
            dir.join("kimi.toml"),
            OVERRIDE_SET
                .replace("claude", "kimi")
                .replace("state = \"idle\"", "state = \"done\""),
        )
        .expect("write");
        let engine = ScrapeEngine::load(Some(dir));
        let set = engine.set_for("kimi").expect("a done rule validates");
        let snapshot = PaneSnapshot {
            title: "Override Idle".to_string(),
            screen: String::new(),
        };
        assert_eq!(
            set.evaluate(&snapshot).map(|(s, _)| s.to_string()),
            Some("done".to_string())
        );
    }
}
