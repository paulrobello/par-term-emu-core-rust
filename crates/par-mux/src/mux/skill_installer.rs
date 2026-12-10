//! par-mux agent skill installer.
//!
//! The skill that teaches coding agents to drive this CLI ships in the
//! source tree (`skills/par-mux/SKILL.md`) and is embedded in the binary
//! via `include_str!`, so every package — the par-term bundle, a
//! `cargo install`, `cargo run` — carries the copy that matches its own
//! CLI. The binary's `--install-skill` flag writes it into the Claude Code
//! skills directory; par-term's integrations dialog invokes that flag
//! instead of embedding its own copy, so the skill cannot drift from the
//! binary an agent actually drives.

use std::io;
use std::path::{Path, PathBuf};

/// The bundled par-mux agent skill, embedded at compile time.
pub const PAR_MUX_SKILL_MD: &str = include_str!("../../skills/par-mux/SKILL.md");

/// The Claude Code skills directory: `$CLAUDE_CONFIG_DIR/skills` when that
/// variable is set and non-empty (the rule the hook installer's settings
/// path follows), else `~/.claude/skills`.
pub fn claude_skills_dir() -> io::Result<PathBuf> {
    skills_dir_for(
        std::env::var_os("CLAUDE_CONFIG_DIR"),
        dirs::home_dir().as_deref(),
    )
}

/// [`claude_skills_dir`] over explicit inputs (test seam: tests never
/// mutate the process environment).
fn skills_dir_for(
    config_dir: Option<std::ffi::OsString>,
    home: Option<&Path>,
) -> io::Result<PathBuf> {
    if let Some(dir) = config_dir.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir).join("skills"));
    }
    home.map(|home| home.join(".claude").join("skills"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "home directory not found"))
}

/// Install the skill under `skills_dir`, the skills *root*: the file
/// lands at `skills_dir/par-mux/SKILL.md`. The seam shared by
/// [`install_skill`] and the bin `--skills-dir` flag.
pub fn install_skill_into(skills_dir: &Path) -> io::Result<PathBuf> {
    let dir = skills_dir.join("par-mux");
    let path = dir.join("SKILL.md");
    let at = |target: &Path| {
        let target = target.to_path_buf();
        move |err: io::Error| {
            io::Error::new(
                err.kind(),
                format!("cannot install skill into {}: {err}", target.display()),
            )
        }
    };
    std::fs::create_dir_all(&dir).map_err(at(&dir))?;
    std::fs::write(&path, PAR_MUX_SKILL_MD).map_err(at(&path))?;
    Ok(path)
}

/// Install (or refresh) the bundled agent skill into the Claude Code
/// skills directory.
///
/// Always overwrites: the embedded copy is the source of truth, so an
/// install after a par-mux upgrade refreshes the skill to the shipping
/// version.
pub fn install_skill() -> io::Result<PathBuf> {
    install_skill_into(&claude_skills_dir()?)
}

/// Read-only install state of the bundled agent skill. Never writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillStatus {
    /// Whether SKILL.md exists under the skills root.
    pub installed: bool,
    /// The installed file's currency against the bundled skill.
    pub asset: crate::mux::integrations::AssetState,
}

/// The skill's install state under an explicit skills root (test seam).
pub fn skill_status_into(skills_root: &Path) -> SkillStatus {
    let path = skills_root.join("par-mux").join("SKILL.md");
    let asset = crate::mux::integrations::AssetState::at(&path, PAR_MUX_SKILL_MD);
    SkillStatus {
        installed: asset.currency != crate::mux::integrations::AssetCurrency::Absent,
        asset,
    }
}

/// The bundled skill's install state in the Claude Code skills directory,
/// the data behind `--integration-status` and the settings dialog's
/// integrations rows. Never writes anything.
pub fn skill_status() -> io::Result<SkillStatus> {
    Ok(skill_status_into(&claude_skills_dir()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_skills_dir_follows_claude_config_dir_like_the_hook_settings() {
        let home = Path::new("/home/u");
        assert_eq!(
            skills_dir_for(Some("/alt/claude".into()), Some(home)).unwrap(),
            Path::new("/alt/claude/skills")
        );
        for unset in [None, Some(std::ffi::OsString::new())] {
            assert_eq!(
                skills_dir_for(unset, Some(home)).unwrap(),
                Path::new("/home/u/.claude/skills")
            );
        }
        assert!(skills_dir_for(None, None).is_err());
        assert_eq!(
            skills_dir_for(Some("/alt/claude".into()), None).unwrap(),
            Path::new("/alt/claude/skills"),
            "a set config dir needs no home"
        );
    }

    #[test]
    fn install_writes_the_embedded_asset_under_the_skills_root() {
        let root = tempfile::tempdir().expect("temp dir");

        let path = install_skill_into(root.path()).expect("install");

        assert_eq!(path, root.path().join("par-mux").join("SKILL.md"));
        let content = std::fs::read_to_string(&path).expect("read back");
        assert_eq!(content, PAR_MUX_SKILL_MD);
        assert!(content.starts_with("---\nname: par-mux\n"));
    }

    #[test]
    fn reinstall_overwrites_an_older_copy() {
        let root = tempfile::tempdir().expect("temp dir");
        let path = install_skill_into(root.path()).expect("install");
        std::fs::write(&path, "# an older par-term-era copy").expect("age the copy");

        install_skill_into(root.path()).expect("reinstall");

        assert_eq!(
            std::fs::read_to_string(&path).expect("read back"),
            PAR_MUX_SKILL_MD
        );
    }
}
