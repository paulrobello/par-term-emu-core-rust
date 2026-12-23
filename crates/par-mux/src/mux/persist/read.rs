//! The one reader every state-file consumer goes through: regular files only,
//! and a nesting bound of its own instead of `serde_json`'s default, which
//! is below what earlier releases could write (a 61-split window).

use serde::de::DeserializeOwned;
use std::fs;
use std::io;
use std::path::Path;

/// cap: JSON nesting a saved state may reach, about a thousand nested splits.
const MAX_STATE_NESTING: usize = 2048;

/// Stack for parsing a state nested to [`MAX_STATE_NESTING`].
const PARSE_STACK: usize = 32 * 1024 * 1024;

/// The bytes of the regular file at `path`. A FIFO would block the open and a
/// device never ends, so anything else is refused without being opened.
pub(super) fn read_state_bytes(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    fs::read(path)
}

/// Remove whatever is not a regular file at a temp name this daemon is about
/// to write: opening a FIFO for writing blocks until a reader arrives.
pub(super) fn clear_non_regular(tmp: &Path) {
    if fs::symlink_metadata(tmp).is_ok_and(|meta| !meta.is_file()) {
        let _ = fs::remove_file(tmp);
    }
}

/// The deepest array/object nesting in `bytes`, ignoring string contents.
fn nesting(bytes: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    let (mut in_string, mut escaped) = (false, false);
    for &byte in bytes {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

fn parse_unbounded<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    deserializer.disable_recursion_limit();
    let value = T::deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

/// Deserialize saved-state JSON nested up to [`MAX_STATE_NESTING`].
pub(super) fn parse_state_json<T: DeserializeOwned + Send>(bytes: &[u8]) -> serde_json::Result<T> {
    let custom = <serde_json::Error as serde::de::Error>::custom::<String>;
    let depth = nesting(bytes);
    // Within the default limit the caller's own stack is enough.
    if depth < 128 {
        return serde_json::from_slice(bytes);
    }
    if depth > MAX_STATE_NESTING {
        return Err(custom(format!(
            "nested {depth} levels deep (limit {MAX_STATE_NESTING})"
        )));
    }
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("par-mux-state-parse".into())
            .stack_size(PARSE_STACK)
            .spawn_scoped(scope, || parse_unbounded(bytes))
            .map_err(|err| custom(format!("cannot start the state parser: {err}")))?
            .join()
            .unwrap_or_else(|_| Err(custom("the state parser panicked".to_string())))
    })
}
