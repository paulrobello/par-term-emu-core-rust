//! Bounded staging for client file uploads — the materialize half of the
//! documented input semantic (STREAMING.md "Inline images"): a client
//! (the phone, over the mux-control channel) begins an upload, streams
//! chunks, and commits; the daemon materializes the assembled bytes as a
//! file under one staging directory and `upload-commit` bracket-pastes
//! that file's PATH into the target pane. The bytes themselves never ride
//! into pane input: the daemon never injects an escape sequence carrying
//! them (the pane app reads the file it is pointed at).
//!
//! Staging is bounded four ways — per-chunk bytes, total bytes per
//! upload, chunk count per upload, and concurrent uploads — and two
//! timeouts (idle and total) abandon an upload that stops moving. The
//! sweep runs inside every upload verb and on the server's reap tick, so
//! an abandoned upload's spool file is deleted without waiting for the
//! client to clean up. Committed files deliberately outlive the upload:
//! the pane app owns the file once the path is pasted (lifetime and
//! directory documented in MUX.md's Uploads section and SECURITY.md's
//! caps table). In-flight uploads die with their daemon, so a committed
//! file older than [`UPLOAD_STALE_MAX_AGE`] belongs to a daemon that is
//! gone — the daemon-startup sweep deletes such orphans.
//!
//! One upload at a time per client is the streaming shape (one active
//! upload per pane session); the daemon-side registry still keys by id so
//! several clients can upload to several panes concurrently.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// cap: Base64-decoded bytes accepted for one `upload-chunk`.
pub const MAX_UPLOAD_CHUNK_BYTES: usize = 64 * 1024;

/// cap: Total bytes one upload may stage.
pub const MAX_UPLOAD_TOTAL_BYTES: u64 = 100 * 1024 * 1024;

/// cap: Chunks one upload may accept (bounds a tiny-chunk flood below the
/// byte cap).
pub const MAX_UPLOAD_CHUNKS: usize = 4 * 1024;

/// cap: Uploads staged concurrently daemon-wide.
pub const MAX_CONCURRENT_UPLOADS: usize = 8;

/// cap: Bytes of one `upload-begin` filename (a bare file name, never a
/// path); longer is refused.
pub const MAX_UPLOAD_NAME_BYTES: usize = 200;

/// Idle time before an upload is abandoned and its spool file deleted.
pub const UPLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Time from `upload-begin` before an upload is abandoned regardless of
/// progress, so a slow-drip upload cannot stage forever.
pub const UPLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(600);

/// Age past which a committed spool file in the staging directory is
/// considered orphaned: in-flight uploads die with their daemon (the
/// staging state is never persisted), so a file this old was left by a
/// daemon that is gone — and no concurrently running daemon's upload can
/// be this old, which is what keeps the startup sweep off live uploads.
pub const UPLOAD_STALE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The directory committed and in-flight upload files live under. On Unix
/// it sits inside the per-UID directory the control socket uses
/// (`<tmp>/par-mux-<uid>/`), so the world-writable temp dir is never
/// traversed by unprivileged users; files are 0600 in a 0700 directory
/// (same-uid only, like the control socket). Windows resolves
/// `temp_dir()` per user already.
pub fn staging_dir() -> PathBuf {
    #[cfg(unix)]
    {
        crate::mux::ipc::uid_socket_dir().join(STAGING_DIR_NAME)
    }

    #[cfg(windows)]
    {
        std::env::temp_dir().join(STAGING_DIR_NAME)
    }
}

/// The staging directory's name under its parent.
const STAGING_DIR_NAME: &str = "par-mux-uploads";

/// Make `socket_dir` (the per-UID directory the control socket lives in)
/// and the staging directory under it exist, each private to this user.
/// Either can be missing: a daemon started with an explicit `--socket`
/// never creates the per-UID directory otherwise, and every upload verb
/// failed on it.
#[cfg(unix)]
fn ensure_staging_dirs(socket_dir: &Path) -> std::io::Result<()> {
    for dir in [socket_dir.to_path_buf(), socket_dir.join(STAGING_DIR_NAME)] {
        crate::mux::ipc::ensure_owned_socket_dir(&dir)?;
    }
    Ok(())
}

/// One in-flight upload: a spool file chunks append to, the declared
/// total, and the two deadlines.
struct StagedUpload {
    file: std::fs::File,
    path: PathBuf,
    declared_total: u64,
    written: u64,
    chunks: usize,
    last_activity: Instant,
    began: Instant,
}

/// The daemon-wide upload table. A global like the git badge cache: the
/// control verbs are the only writers, ids are unique daemon-wide, and
/// `reset_for_tests` isolates the test binaries that share the process.
#[derive(Default)]
struct UploadRegistry {
    next_id: u64,
    uploads: HashMap<u64, StagedUpload>,
}

static REGISTRY: OnceLock<Mutex<UploadRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<UploadRegistry> {
    REGISTRY.get_or_init(|| Mutex::new(UploadRegistry::default()))
}

/// `upload-begin <filename> <total-bytes>`: open a spool file for the
/// sanitized bare name and reply with the upload id. `total` pre-checks
/// the size cap; the per-chunk and total caps enforce it for real as
/// chunks land.
pub fn begin(filename: &str, total_bytes: u64) -> Result<u64, String> {
    let name = sanitize_name(filename)?;
    if total_bytes > MAX_UPLOAD_TOTAL_BYTES {
        return Err(format!(
            "upload total {total_bytes} exceeds the {}-byte cap",
            MAX_UPLOAD_TOTAL_BYTES
        ));
    }
    let mut registry = registry().lock();
    sweep(&mut registry, Instant::now());
    if registry.uploads.len() >= MAX_CONCURRENT_UPLOADS {
        return Err(format!(
            "too many uploads in progress (cap {})",
            MAX_CONCURRENT_UPLOADS
        ));
    }
    #[cfg(unix)]
    {
        // Fail closed BEFORE any upload file is created: refuse a symlink
        // or non-directory, a foreign owner, or any group/other access —
        // the same contract the control socket's per-UID directory
        // enforces. The chmod error propagates; it is never discarded.
        ensure_staging_dirs(&crate::mux::ipc::uid_socket_dir())
            .map_err(|err| format!("the upload staging directory is not safe to use: {err}"))?;
    }
    #[cfg(windows)]
    {
        std::fs::create_dir_all(staging_dir())
            .map_err(|err| format!("cannot create the upload staging directory: {err}"))?;
    }
    registry.next_id += 1;
    let id = registry.next_id;
    // A name collision is possible across daemon restarts (ids restart,
    // committed files persist), so an `-N` behind the id disambiguates
    // instead of failing the begin, and the name keeps its extension.
    let mut path = staging_dir().join(format!("upload-{id:06}-{name}"));
    let mut suffix = 0u32;
    let file = loop {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => break file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && suffix < 1000 => {
                suffix += 1;
                path = staging_dir().join(format!("upload-{id:06}-{suffix}-{name}"));
            }
            Err(err) => return Err(format!("cannot open the upload spool file: {err}")),
        }
    };
    registry.uploads.insert(
        id,
        StagedUpload {
            file,
            path,
            declared_total: total_bytes,
            written: 0,
            chunks: 0,
            last_activity: Instant::now(),
            began: Instant::now(),
        },
    );
    Ok(id)
}

/// `upload-chunk <id> <base64>`: append one chunk. Any rejection aborts
/// the upload (the id becomes invalid and the spool file is deleted), so
/// a client cannot hold a half-broken staging slot or keep pushing past a
/// cap.
pub fn chunk(id: u64, data: &[u8]) -> Result<(), String> {
    let mut registry = registry().lock();
    sweep(&mut registry, Instant::now());
    // The cap checks run in one scope that ends before any abort, so the
    // slot's borrow is never held across the delete.
    let rejection = {
        let Some(upload) = registry.uploads.get(&id) else {
            return Err(format!("no such upload: {id}"));
        };
        if data.is_empty() {
            Some(format!("chunk is empty (upload {id} aborted)"))
        } else if data.len() > MAX_UPLOAD_CHUNK_BYTES {
            Some(format!(
                "chunk of {} bytes exceeds the {}-byte per-chunk cap (upload {id} aborted)",
                data.len(),
                MAX_UPLOAD_CHUNK_BYTES
            ))
        } else if upload.chunks >= MAX_UPLOAD_CHUNKS {
            Some(format!(
                "upload {id} exceeded the {}-chunk cap (aborted)",
                MAX_UPLOAD_CHUNKS
            ))
        } else {
            let new_total = upload.written + data.len() as u64;
            if new_total > upload.declared_total {
                Some(format!(
                    "chunk pushes upload {id} past its declared {}-byte total (aborted)",
                    upload.declared_total
                ))
            } else if new_total > MAX_UPLOAD_TOTAL_BYTES {
                Some(format!(
                    "upload {id} exceeded the {}-byte total cap (aborted)",
                    MAX_UPLOAD_TOTAL_BYTES
                ))
            } else {
                None
            }
        }
    };
    if let Some(message) = rejection {
        drop_abort(&mut registry.uploads, id);
        return Err(message);
    }
    let upload = registry.uploads.get_mut(&id).expect("just checked");
    if upload.file.write_all(data).is_err() {
        drop_abort(&mut registry.uploads, id);
        return Err(format!("upload {id} spool write failed (aborted)"));
    }
    upload.written += data.len() as u64;
    upload.chunks += 1;
    upload.last_activity = Instant::now();
    Ok(())
}

/// `upload-commit <id>`: flush and seal the spool file, consume the
/// staging slot, and return the materialized path for the caller to paste.
/// The file is left in place — the pane app owns it once it has the path.
/// A commit whose bytes never reached the declared total is refused and
/// the upload stays open, so the staged bytes are not lost and the rest
/// can follow.
pub fn commit(id: u64) -> Result<PathBuf, String> {
    let mut registry = registry().lock();
    sweep(&mut registry, Instant::now());
    if let Some(upload) = registry.uploads.get(&id) {
        if upload.written != upload.declared_total {
            return Err(format!(
                "upload {id} is incomplete: {} of {} bytes; it stays open for the remaining \
                 chunks",
                upload.written, upload.declared_total
            ));
        }
    }
    let Some(mut upload) = registry.uploads.remove(&id) else {
        return Err(format!("no such upload: {id}"));
    };
    if upload.file.flush().is_err() || upload.file.sync_all().is_err() {
        let _ = std::fs::remove_file(&upload.path);
        return Err(format!("upload {id} could not be flushed to disk"));
    }
    drop(upload.file);
    Ok(upload.path)
}

/// `upload-abort <id>`: drop the staging slot and delete the spool file.
pub fn abort(id: u64) -> Result<(), String> {
    let mut registry = registry().lock();
    sweep(&mut registry, Instant::now());
    let Some(upload) = registry.uploads.remove(&id) else {
        return Err(format!("no such upload: {id}"));
    };
    drop(upload.file);
    if let Err(err) = std::fs::remove_file(&upload.path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("upload {id} could not be cleaned up: {err}"));
        }
    }
    Ok(())
}

/// Delete the spool file of `id` and remove its slot.
fn drop_abort(uploads: &mut HashMap<u64, StagedUpload>, id: u64) {
    if let Some(upload) = uploads.remove(&id) {
        drop(upload.file);
        let _ = std::fs::remove_file(&upload.path);
    }
}

/// Delete every upload past its idle or total deadline. Runs inside every
/// verb and on the server's reap tick, so an abandoned upload's spool file
/// is deleted even when its client never returns.
fn sweep(registry: &mut UploadRegistry, now: Instant) {
    let expired: Vec<u64> = registry
        .uploads
        .iter()
        .filter(|(_, upload)| {
            now.duration_since(upload.last_activity) > UPLOAD_IDLE_TIMEOUT
                || now.duration_since(upload.began) > UPLOAD_TOTAL_TIMEOUT
        })
        .map(|(id, _)| *id)
        .collect();
    for id in expired {
        drop_abort(&mut registry.uploads, id);
    }
}

/// The reap tick's sweep entry point.
pub(crate) fn sweep_expired() {
    let mut registry = registry().lock();
    sweep(&mut registry, Instant::now());
}

/// The daemon-startup sweep entry point: delete `upload-*` files in the
/// staging directory older than [`UPLOAD_STALE_MAX_AGE`] — committed
/// files every pane app outlived, or spool files a dead daemon never
/// cleaned up. Returns the number of files deleted, for the caller's
/// startup log line. Fail-open by construction: an absent or unreadable
/// staging directory deletes nothing, per-file errors are logged and
/// skipped, and nothing propagates — a sweep problem must never block
/// daemon start.
///
/// Called once before this daemon serves; no uploads are in flight in
/// this process yet, and the age guard is what makes it safe beside a
/// concurrently running daemon's in-flight uploads.
pub fn sweep_stale_at_startup() -> usize {
    sweep_stale_files(&staging_dir(), UPLOAD_STALE_MAX_AGE)
}

/// The startup sweep's testable core: delete regular files named
/// `upload-*` in `dir` whose mtime is more than `max_age` ago. A future
/// mtime (clock skew) counts as not stale.
fn sweep_stale_files(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !name.starts_with("upload-") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let stale = std::fs::metadata(entry.path())
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > max_age);
        if !stale {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => removed += 1,
            Err(err) => log::warn!(
                "par-mux: startup sweep could not delete {}: {err}",
                entry.path().display()
            ),
        }
    }
    removed
}

/// An `upload-begin` filename is kept as a bare file name and made
/// inert: path components are stripped (a client cannot point the paste
/// outside the staging directory), and every character that is not a
/// letter, a digit, a dot, a dash, or an underscore becomes `_`. The name
/// is part of a path pasted into a pane, so nothing in it may read as
/// shell syntax: `$(id).png` once ran its command when Enter followed.
fn sanitize_name(raw: &str) -> Result<String, String> {
    let name = Path::new(raw)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "upload filename must be a UTF-8 bare file name".to_string())?;
    if name.is_empty() {
        return Err("upload filename must not be empty".to_string());
    }
    if name.len() > MAX_UPLOAD_NAME_BYTES {
        return Err(format!(
            "upload filename exceeds the {}-byte cap",
            MAX_UPLOAD_NAME_BYTES
        ));
    }
    Ok(name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect())
}

#[cfg(test)]
pub(crate) fn reset_for_tests() {
    let mut registry = registry().lock();
    let ids: Vec<u64> = registry.uploads.keys().copied().collect();
    for id in ids {
        drop_abort(&mut registry.uploads, id);
    }
    registry.next_id = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn init() {
        reset_for_tests();
        // Committed files persist by design, so reruns (and earlier failed
        // runs) can hold the exact names this test claims; free them so
        // the primary (unsuffixed) paths are deterministic.
        for stale in [
            "upload-000001-photo.png",
            "upload-000002-photo.png",
            "upload-000001-passwd",
            "upload-000001-again.png",
            "upload-000001-1-again.png",
        ] {
            let _ = std::fs::remove_file(staging_dir().join(stale));
        }
    }

    fn read_path(path: &Path) -> Vec<u8> {
        let mut buf = Vec::new();
        std::fs::File::open(path)
            .expect("open")
            .read_to_end(&mut buf)
            .expect("read");
        buf
    }

    #[cfg(unix)]
    #[test]
    fn staging_creates_the_missing_parent_and_leaf_with_private_modes() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().expect("scratch temp directory");
        let parent = root.path().join("par-mux-test");
        ensure_staging_dirs(&parent).expect("create both staging directories");
        for dir in [&parent, &parent.join(STAGING_DIR_NAME)] {
            let metadata = std::fs::metadata(dir).expect("created directory");
            assert!(metadata.is_dir());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        }
    }

    // One test fn on purpose: the registry is a process-global, so
    // scenarios sharing it must run sequentially (parallel test fns would
    // reset each other's slots mid-scenario).
    #[test]
    fn the_upload_staging_lifecycle_and_bounds_hold() {
        // Round trip: begin -> chunk -> commit materializes the bytes and
        // leaves the file; the id is consumed; a repeated name gets a
        // fresh id.
        init();
        let id = begin("photo.png", 5).expect("begin");
        chunk(id, b"hello").expect("chunk");
        let path = commit(id).expect("commit");
        assert!(
            path.starts_with(staging_dir()),
            "the materialized path lives in the staging directory: {path:?}"
        );
        assert!(path.to_string_lossy().ends_with("upload-000001-photo.png"));
        assert_eq!(read_path(&path), b"hello", "the bytes landed verbatim");
        assert!(chunk(id, b"more").is_err(), "commit consumes the id");
        assert!(std::fs::read(&path).is_ok(), "the committed file persists");
        let second = begin("photo.png", 0).expect("second begin");
        assert_ne!(id, second);
        let second_path = commit(second).expect("second commit");
        assert!(second_path
            .to_string_lossy()
            .ends_with("upload-000002-photo.png"));
        // This test's own committed files are removed, so a rerun (and a
        // parallel suite sharing the staging directory) starts clean.
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&second_path);

        // A committed file from an earlier daemon holds the first path
        // (ids restart at 1): the retry keeps the name, extension included.
        init();
        let id = begin("again.png", 0).expect("begin");
        let first = commit(id).expect("commit");
        reset_for_tests();
        let id = begin("again.png", 0).expect("begin beside the earlier file");
        let retry = commit(id).expect("commit");
        assert_eq!(
            retry.file_name().and_then(|n| n.to_str()),
            Some("upload-000001-1-again.png")
        );
        assert!(first.exists(), "the earlier file is left alone");
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&retry);

        // Per-chunk cap: an oversize chunk aborts the upload.
        init();
        let id = begin("big.bin", MAX_UPLOAD_TOTAL_BYTES).expect("begin");
        let err = chunk(id, &vec![0u8; MAX_UPLOAD_CHUNK_BYTES + 1]).unwrap_err();
        assert!(err.contains("per-chunk cap"), "unexpected: {err}");
        assert!(chunk(id, b"x").is_err(), "the aborted id is dead");
        assert!(commit(id).is_err(), "the aborted id cannot commit");

        // Declared-total cap: a chunk pushing past the total aborts.
        init();
        let id = begin("ten.bin", 10).expect("begin");
        chunk(id, &[0u8; 8]).expect("first chunk");
        let err = chunk(id, &[0u8; 3]).unwrap_err();
        assert!(err.contains("declared"), "unexpected: {err}");
        assert!(commit(id).is_err(), "the aborted id cannot commit");

        // Chunk-count cap: a tiny-chunk flood is bounded.
        init();
        let id = begin("drip.bin", MAX_UPLOAD_CHUNKS as u64).expect("begin");
        for _ in 0..MAX_UPLOAD_CHUNKS {
            chunk(id, b"x").expect("chunk within cap");
        }
        let err = chunk(id, b"x").unwrap_err();
        assert!(err.contains("chunk cap"), "unexpected: {err}");

        // Begin caps: an over-cap total is refused up front; the
        // concurrent-upload cap refuses the ninth.
        init();
        let err = begin("big.bin", MAX_UPLOAD_TOTAL_BYTES + 1).unwrap_err();
        assert!(err.contains("exceeds"), "unexpected: {err}");
        for i in 0..MAX_CONCURRENT_UPLOADS {
            begin(&format!("f{i}.bin"), 1).expect("begin within cap");
        }
        let err = begin("one-too-many.bin", 1).unwrap_err();
        assert!(err.contains("too many uploads"), "unexpected: {err}");

        // An incomplete commit leaves the staged bytes available for a retry.
        init();
        let id = begin("partial.bin", 4).expect("begin");
        chunk(id, b"ab").expect("chunk");
        let err = commit(id).unwrap_err();
        assert!(err.contains("stays open"), "unexpected: {err}");
        chunk(id, b"cd").expect("append the remaining bytes");
        let path = commit(id).expect("commit after the final chunk");
        assert_eq!(read_path(&path), b"abcd");
        std::fs::remove_file(path).expect("remove committed test file");

        // Abort deletes the spool file and invalidates the id.
        init();
        let id = begin("gone.bin", 2).expect("begin");
        chunk(id, b"x").expect("chunk");
        abort(id).expect("abort");
        let path = staging_dir().join(format!("upload-{id:06}-gone.bin"));
        assert!(!path.exists(), "abort deletes the spool file");
        assert!(chunk(id, b"x").is_err(), "abort invalidates the id");
        assert!(abort(id).is_err(), "double abort reports no such upload");

        // The sweep deletes idle and overdue uploads.
        init();
        let id = begin("stale.bin", 1).expect("begin");
        {
            let mut registry = registry().lock();
            let upload = registry.uploads.get_mut(&id).expect("staged");
            upload.last_activity = Instant::now() - UPLOAD_IDLE_TIMEOUT - Duration::from_secs(1);
            upload.began = Instant::now() - UPLOAD_TOTAL_TIMEOUT - Duration::from_secs(1);
        }
        sweep_expired();
        assert!(chunk(id, b"x").is_err(), "the swept upload's id is dead");
        let path = staging_dir().join(format!("upload-{id:06}-stale.bin"));
        assert!(!path.exists(), "the sweep deleted the spool file");

        // Filename sanitization: path components are stripped (never a
        // traversal), and every character that is not a letter, digit,
        // dot, dash, or underscore becomes an underscore, so the pasted
        // path carries no shell syntax.
        init();
        let id = begin("/etc/passwd", 0).expect("begin");
        let path = commit(id).expect("commit");
        assert_eq!(path.parent(), Some(staging_dir().as_path()));
        assert!(path.to_string_lossy().ends_with("upload-000001-passwd"));
        for (raw, inert) in [
            ("photo 1.png", "photo_1.png"),
            ("$(id).png", "__id_.png"),
            ("`id`.txt", "_id_.txt"),
            ("a'b\"c;d&e|f.png", "a_b_c_d_e_f.png"),
            ("a\nb", "a_b"),
            ("caf\u{e9}.pdf", "caf\u{e9}.pdf"),
            ("a\u{200b}b", "a_b"),
        ] {
            assert_eq!(sanitize_name(raw).unwrap(), inert, "{raw:?}");
        }
        init();
        let id = begin("$(id)`x` (1).png", 0).expect("begin");
        let hostile = commit(id).expect("commit");
        let pasted = hostile.to_string_lossy().into_owned();
        for syntax in ['$', '(', ')', '`', ' ', ';', '&', '|', '\'', '"'] {
            assert!(!pasted.contains(syntax), "{pasted:?} carries {syntax:?}");
        }
        let _ = std::fs::remove_file(&hostile);
        for bad in ["..", ".", ""] {
            assert!(sanitize_name(bad).is_err(), "{bad:?} must be refused");
        }
        let long = "x".repeat(MAX_UPLOAD_NAME_BYTES + 1);
        assert!(sanitize_name(&long).is_err(), "over-cap names are refused");
        let _ = std::fs::remove_file(&path);

        // Empty chunks and unknown ids are refused.
        init();
        assert!(begin("", 0).is_err());
        let err = chunk(999, b"x").unwrap_err();
        assert!(err.contains("no such upload"), "unexpected: {err}");
        let id = begin("e.bin", 1).expect("begin");
        let err = chunk(id, b"").unwrap_err();
        assert!(err.contains("empty"), "unexpected: {err}");

        // SEC-001: a pre-existing world-writable staging directory is
        // refused fail-closed BEFORE any spool file is created — a local
        // attacker must not be able to host the spool in a directory they
        // control (or force the daemon's chmod to follow a planted link).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            init();
            let dir = staging_dir();
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("stage the hostile staging dir");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777))
                .expect("open the staging dir to group and other");
            let err = begin("evil.bin", 1).unwrap_err();
            assert!(
                err.contains("group or other"),
                "a 0777 staging directory must be refused: {err}"
            );
            assert!(
                !dir.join("upload-000001-evil.bin").exists(),
                "no spool file exists when the guard refuses"
            );
            // Restore a clean 0700 parent state for reruns.
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    // The startup sweep is registry-free, so it cannot collide with the
    // lifecycle scenarios above; it runs on its own directory anyway, so
    // it shares nothing with them (nor with a live daemon's real staging
    // directory) at all.
    #[test]
    fn startup_sweep_deletes_stale_upload_files_and_keeps_fresh_ones() {
        let dir =
            std::env::temp_dir().join(format!("par-mux-uploads-sweep-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("sweep test dir");
        let old = dir.join("upload-000001-photo.png");
        let fresh = dir.join("upload-000002-photo.png");
        let not_upload = dir.join("keepme.txt");
        std::fs::write(&old, b"stale").expect("write the stale file");
        std::fs::write(&fresh, b"fresh").expect("write the fresh file");
        std::fs::write(&not_upload, b"keep").expect("write the non-upload file");
        backdate(&old, UPLOAD_STALE_MAX_AGE + Duration::from_secs(3_600));
        backdate(
            &not_upload,
            UPLOAD_STALE_MAX_AGE + Duration::from_secs(3_600),
        );

        let removed = sweep_stale_files(&dir, UPLOAD_STALE_MAX_AGE);
        assert_eq!(removed, 1, "exactly the stale upload file is deleted");
        assert!(!old.exists(), "the stale upload file is gone");
        assert!(
            fresh.exists(),
            "a fresh upload file survives the 24 h age guard"
        );
        assert!(
            not_upload.exists(),
            "files outside the upload- prefix are untouched"
        );

        // An absent directory is a no-op sweep, not an error (fail-open).
        assert_eq!(
            sweep_stale_files(&dir.join("absent"), UPLOAD_STALE_MAX_AGE),
            0,
            "an absent staging directory sweeps nothing"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Set a file's mtime `age` into the past — how the test fakes a file
    /// a dead daemon left behind (`FileTimes` is std; no backdating
    /// dependency).
    fn backdate(path: &Path, age: Duration) {
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open for backdating");
        file.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() - age))
            .expect("backdate the mtime");
    }
}
