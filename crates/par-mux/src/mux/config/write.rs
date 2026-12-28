//! Writing the config file: the atomic replace every writer uses.

use std::io;
use std::path::Path;

/// Replace a user's config file atomically: an existing target keeps its mode
/// (group and other write bits are dropped), a new file is 0600, and a
/// symlink is written through.
pub fn save_config_atomic(path: &Path, contents: &str) -> io::Result<()> {
    atomic::save_string_atomic_preserving_mode(path, contents)
}

/// [`save_config_atomic`], except for an existing target that is no regular
/// file (`/dev/null`): a rename would replace it, so it is written through.
pub(super) fn replace(path: &Path, contents: &str) -> io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|meta| !meta.is_file()) {
        std::fs::write(path, contents)
    } else {
        save_config_atomic(path, contents)
    }
}

/// Crash-safe atomic config writes, ported from par-term-config
/// `atomic_save` (the durability and permission contracts live there).
/// Write bytes to a sibling temp
/// file, fsync, then rename over the target, preserving the target mode
/// when it exists (0o600 for a new file) and fsyncing the parent dir
/// best-effort so the rename survives a crash. A config a dotfiles manager
/// symlinks is written through the link: the file it names is replaced and
/// the link stays.
mod atomic {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Atomically replace `path` with `contents`, keeping the target mode.
    pub(super) fn save_string_atomic_preserving_mode(
        path: &Path,
        contents: &str,
    ) -> io::Result<()> {
        let resolved = resolve_symlink_leaf(path)?;
        let path = resolved.as_path();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "par-mux-save".to_string());
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_path =
            path.with_file_name(format!("{file_name}.tmp.{}.{unique}", std::process::id()));
        if let Err(err) = write_staged(&temp_path, path, contents) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&temp_path, path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
        sync_parent_dir(path);
        Ok(())
    }

    /// The file `path` names once its symlink chain is followed.
    #[cfg_attr(not(unix), allow(unused_variables))]
    fn resolve_symlink_leaf(path: &Path) -> io::Result<PathBuf> {
        #[cfg(not(unix))]
        return Ok(path.to_path_buf());
        #[cfg(unix)]
        {
            let mut current = path.to_path_buf();
            for _ in 0..16 {
                match std::fs::read_link(&current) {
                    Ok(destination) => {
                        current = if destination.is_absolute() {
                            destination
                        } else {
                            current.parent().unwrap_or(Path::new("")).join(destination)
                        };
                    }
                    // Not a link, or nothing there yet: the path itself.
                    Err(_) => return Ok(current),
                }
            }
            Err(io::Error::other(format!(
                "{}: too many levels of symbolic links",
                path.display()
            )))
        }
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    fn write_staged(temp_path: &Path, target: &Path, contents: &str) -> io::Result<()> {
        use std::io::Write as _;
        let mut file = create_private(temp_path)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        #[cfg(unix)]
        keep_target_mode(target, &file)?;
        Ok(())
    }

    /// The staged file starts owner-only: a config that holds hook commands
    /// is private until the target it replaces says otherwise.
    #[cfg(unix)]
    fn create_private(path: &Path) -> io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
    }

    #[cfg(not(unix))]
    fn create_private(path: &Path) -> io::Result<std::fs::File> {
        std::fs::File::create(path)
    }

    /// Give the staged file the target's mode before the rename replaces
    /// it, without the group and other write bits. The metadata follows
    /// symlinks and the leaf is already resolved, so a link's own 0o777
    /// mode is never the one copied.
    #[cfg(unix)]
    fn keep_target_mode(target: &Path, staged: &std::fs::File) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        if let Ok(meta) = std::fs::metadata(target) {
            staged.set_permissions(std::fs::Permissions::from_mode(
                meta.permissions().mode() & !0o022,
            ))?;
        }
        Ok(())
    }

    fn sync_parent_dir(path: &Path) {
        if let Some(parent) = path.parent() {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt as _;

        fn mode_of(path: &Path) -> u32 {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        }

        /// A config a dotfiles manager symlinks is written through: the
        /// link stays, its target gains the contents, and the target keeps
        /// its own mode — never the link's 0o777.
        #[test]
        fn a_symlinked_config_is_written_through_the_link() {
            let root = tempfile::tempdir().expect("temp dir");
            let dots = root.path().join("dots");
            let config = root.path().join("config");
            std::fs::create_dir_all(&dots).unwrap();
            std::fs::create_dir_all(&config).unwrap();
            let target = dots.join("settings.json");
            std::fs::write(&target, "{}\n").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
            let link = config.join("settings.json");
            std::os::unix::fs::symlink(&target, &link).unwrap();

            save_string_atomic_preserving_mode(&link, "{\"hooks\":[]}\n").unwrap();

            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "the link stays a link"
            );
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                "{\"hooks\":[]}\n",
                "the target is what changed"
            );
            assert_eq!(mode_of(&target), 0o644, "the target keeps its mode");

            // A relative link resolves against the link's own directory.
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink("../dots/settings.json", &link).unwrap();
            save_string_atomic_preserving_mode(&link, "{}\n").unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}\n");

            // A link whose target does not exist yet creates the target.
            let fresh_link = config.join("fresh.toml");
            std::os::unix::fs::symlink(dots.join("fresh.toml"), &fresh_link).unwrap();
            save_string_atomic_preserving_mode(&fresh_link, "model = \"x\"\n").unwrap();
            assert!(fresh_link
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(mode_of(&dots.join("fresh.toml")), 0o600);
        }

        /// A file that holds hook commands is private: a new file is
        /// 0o600, an existing one keeps its mode, and neither is ever
        /// group- or world-writable afterwards.
        #[test]
        fn a_written_config_is_never_writable_by_others() {
            let root = tempfile::tempdir().expect("temp dir");
            let path = root.path().join("settings.json");
            save_string_atomic_preserving_mode(&path, "{}\n").unwrap();
            assert_eq!(mode_of(&path), 0o600, "a new file is owner-only");

            save_string_atomic_preserving_mode(&path, "{}\n").unwrap();
            assert_eq!(mode_of(&path), 0o600, "0o600 is kept, not widened");

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
            save_string_atomic_preserving_mode(&path, "{}\n").unwrap();
            assert_eq!(
                mode_of(&path),
                0o644,
                "group and other write bits are dropped"
            );

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
            save_string_atomic_preserving_mode(&path, "{}\n").unwrap();
            assert_eq!(mode_of(&path), 0o640, "every other bit is kept");
        }
    }
}
