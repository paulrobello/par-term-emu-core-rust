//! Connect-time daemon version/feature exchange shared by every control
//! client (the attach client and the streamer's `MuxSessionFactory`).
//!
//! The control protocol has no hard version gate: a launchd-managed daemon
//! older than the client is a supported runtime state, so grammar skew is
//! normal and a client must degrade, never refuse. The exchange reuses the
//! existing verbs — `version` (the daemon's [`build_stamp`]) and
//! `list-commands` (capability tokens) — so an old daemon answers with its
//! ordinary unknown-command `%error`, which this module reads as "legacy
//! daemon, version unknown" rather than a failure.

use crate::mux::build_stamp;

/// How a daemon's stamp relates to the linked client's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skew {
    /// The same build — equal stamps, one sha spelled at two lengths, or an
    /// unprovable `+unknown` pair: nothing to report.
    InSync,
    /// The daemon runs a different build than this client.
    Differs {
        /// The daemon's stamp, as served.
        daemon: String,
    },
    /// The daemon refused `version` (or never answered one): legacy,
    /// version unknown. The client continues in compatibility mode.
    Legacy,
}

/// The version-stamp warn/quiet rule (docs/MUX.md `version` bullet): quiet
/// when the stamps are equal; quiet when the version prefixes match and
/// either side is `+unknown` — a same-version mismatch is then unprovable,
/// so clients stay quiet rather than cry wolf; quiet when the versions and
/// dirty state match and one sha is a prefix of the other, one commit's
/// git abbreviation spelled at two lengths. Any other difference warns.
pub fn stamp_mismatch_is_quiet(mine: &str, served: &str) -> bool {
    if mine == served {
        return true;
    }
    let (my_version, my_sha, my_dirty) = stamp_parts(mine);
    let (served_version, served_sha, served_dirty) = stamp_parts(served);
    if my_version != served_version {
        return false;
    }
    if mine.ends_with("+unknown") || served.ends_with("+unknown") {
        return true;
    }
    my_dirty == served_dirty && same_sha_at_two_lengths(my_sha, served_sha)
}

/// Whether two shas are one git abbreviation spelled at two lengths:
/// `git rev-parse --short` sizes the abbreviation per repository, so a
/// daemon and a client built from different checkouts of one commit stamp
/// differently. Only a hex sha abbreviates — a `src-<digest>` stamp
/// matches by itself alone.
fn same_sha_at_two_lengths(a: &str, b: &str) -> bool {
    let hex = |sha: &str| !sha.is_empty() && sha.bytes().all(|byte| byte.is_ascii_hexdigit());
    hex(a) && hex(b) && (a.starts_with(b) || b.starts_with(a))
}

/// `<version>+<sha>[-dirty]` split into its parts. A stamp with no `+` is
/// all version and no sha.
fn stamp_parts(stamp: &str) -> (&str, &str, bool) {
    let (version, rest) = stamp.split_once('+').unwrap_or((stamp, ""));
    match rest.strip_suffix("-dirty") {
        Some(sha) => (version, sha, true),
        None => (version, rest, false),
    }
}

/// Classify the daemon's served stamp (`None` = the `version` verb was
/// refused) against `mine`, this client's own [`build_stamp`].
pub fn assess(mine: &str, served: Option<&str>) -> Skew {
    match served {
        None => Skew::Legacy,
        Some(served) if stamp_mismatch_is_quiet(mine, served) => Skew::InSync,
        Some(served) => Skew::Differs {
            daemon: served.to_owned(),
        },
    }
}

/// [`assess`] against this client's linked [`build_stamp`].
pub fn assess_linked(served: Option<&str>) -> Skew {
    assess(build_stamp(), served)
}

/// The one diagnostic line for a skewed daemon, or `None` when in sync.
/// Both clients print/log exactly this text so the skew reads the same on
/// either side.
pub fn skew_note(mine: &str, skew: &Skew) -> Option<String> {
    match skew {
        Skew::InSync => None,
        Skew::Differs { daemon } => Some(format!(
            "par-mux: daemon stamp {daemon} differs from client {mine}"
        )),
        Skew::Legacy => Some(format!(
            "par-mux: daemon did not answer `version` (legacy daemon, version unknown); \
             continuing in compatibility mode (client {mine})"
        )),
    }
}

/// The daemon stamp as a short log-line field: the stamp, or `unknown`
/// for a legacy daemon that never served one.
pub fn stamp_field(served: Option<&str>) -> &str {
    served.unwrap_or("unknown")
}

/// A `version` reply block -> the served stamp. `None` for an `%error`
/// reply (the legacy-daemon signal). An empty successful body is a daemon
/// that answered but served nothing, kept as an empty stamp: it differs
/// from any real one, which is the honest outcome.
pub fn served_stamp(ok: bool, body: &[String]) -> Option<String> {
    ok.then(|| body.first().cloned().unwrap_or_default())
}

/// `list-commands` reply -> the daemon-level feature tokens: each
/// `features <token> …` line's tokens. Unknown line shapes are ignored per
/// the contract ("a client must ignore unknown tokens and lines"). A
/// pre-feature daemon never reaches this — its reply is an `%error` — and
/// an empty feature list is a legitimate outcome.
pub fn parse_feature_tokens(body: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for line in body {
        if let Some(rest) = line.strip_prefix("features ") {
            out.extend(rest.split_whitespace().map(str::to_owned));
        }
    }
    out
}

/// `list-commands` reply -> the per-command feature tokens: each
/// `name [feature …]` row's `(name, feature)` pairs (the daemon-level
/// `features` line is [`parse_feature_tokens`]'s, not a command row).
pub fn parse_command_features(body: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in body {
        let mut words = line.split_whitespace();
        let Some(name) = words.next() else { continue };
        if name == "features" {
            continue;
        }
        out.extend(words.map(|token| (name.to_owned(), token.to_owned())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matching_daemon_is_in_sync_and_says_nothing() {
        let skew = assess("0.82.0+abc", Some("0.82.0+abc"));
        assert_eq!(skew, Skew::InSync);
        assert_eq!(skew_note("0.82.0+abc", &skew), None);
    }

    #[test]
    fn an_older_daemon_is_a_skew_with_one_note_naming_both_stamps() {
        let skew = assess("0.82.0+abc", Some("0.80.0+def"));
        assert_eq!(
            skew,
            Skew::Differs {
                daemon: "0.80.0+def".to_owned()
            }
        );
        let note = skew_note("0.82.0+abc", &skew).expect("a skew reports");
        assert!(note.contains("0.80.0+def") && note.contains("0.82.0+abc"));
    }

    /// The legacy fallback: a daemon that refuses `version` is reported as
    /// legacy/compatibility mode, never as a connect failure.
    #[test]
    fn a_daemon_that_refuses_version_is_legacy_not_an_error() {
        assert_eq!(
            served_stamp(false, &["unknown command: version".to_owned()]),
            None
        );
        let skew = assess("0.82.0+abc", None);
        assert_eq!(skew, Skew::Legacy);
        let note = skew_note("0.82.0+abc", &skew).expect("legacy reports");
        assert!(note.contains("compatibility mode"), "{note}");
        assert_eq!(stamp_field(None), "unknown");
    }

    #[test]
    fn a_served_version_reply_yields_its_first_line() {
        assert_eq!(
            served_stamp(true, &["0.80.0+abc".to_owned()]).as_deref(),
            Some("0.80.0+abc")
        );
        assert_eq!(stamp_field(Some("0.80.0+abc")), "0.80.0+abc");
    }

    /// `git rev-parse --short` sizes the abbreviation per repository, so one
    /// commit built from two checkouts stamps at two lengths (a daemon at
    /// `b6c5964e`, a streamer at `b6c5964`): that is one build, not a skew,
    /// whichever side spells it shorter.
    #[test]
    fn a_sha_spelled_at_two_lengths_is_one_build_and_says_nothing() {
        for (mine, served) in [
            ("0.96.0+b6c5964", "0.96.0+b6c5964e"),
            ("0.96.0+b6c5964e", "0.96.0+b6c5964"),
        ] {
            let skew = assess(mine, Some(served));
            assert_eq!(skew, Skew::InSync, "client {mine}, daemon {served}");
            assert_eq!(
                skew_note(mine, &skew),
                None,
                "client {mine}, daemon {served}"
            );
        }
    }

    /// The length tolerance hides no real skew: another version, another
    /// commit, or a source digest that merely shares a prefix (a digest
    /// never abbreviates) still reports.
    #[test]
    fn another_version_commit_or_digest_still_reports_at_any_sha_length() {
        for (mine, served) in [
            ("0.96.0+b6c5964e", "0.95.0+eb81856e"),
            ("0.96.0+b6c5964", "0.96.0+b6c5963e"),
            ("0.96.0+src-1234567890abcdef", "0.96.0+src-12345678"),
        ] {
            let note = skew_note(mine, &assess(mine, Some(served))).expect("a real skew reports");
            assert!(note.contains(served) && note.contains(mine), "{note}");
        }
    }

    /// `-dirty` describes the source, not the sha's spelling: a build with
    /// uncommitted changes is never the clean commit's build, and two dirty
    /// builds of one commit are the same build.
    #[test]
    fn a_dirty_build_differs_from_the_clean_commit_at_any_sha_length() {
        assert_eq!(
            assess("0.96.0+b6c5964", Some("0.96.0+b6c5964e-dirty")),
            Skew::Differs {
                daemon: "0.96.0+b6c5964e-dirty".to_owned()
            }
        );
        assert_eq!(
            assess("0.96.0+b6c5964-dirty", Some("0.96.0+b6c5964e-dirty")),
            Skew::InSync
        );
    }

    /// A stamp with no sha (`0.96.0+`) is evidence of no build: it differs
    /// from a real one rather than prefix-matching it.
    #[test]
    fn a_stamp_with_no_sha_differs_from_a_real_one() {
        assert_eq!(
            assess("0.96.0+b6c5964e", Some("0.96.0+")),
            Skew::Differs {
                daemon: "0.96.0+".to_owned()
            }
        );
        assert_eq!(
            assess("0.96.0+", Some("0.96.0+b6c5964e")),
            Skew::Differs {
                daemon: "0.96.0+b6c5964e".to_owned()
            }
        );
    }
}
