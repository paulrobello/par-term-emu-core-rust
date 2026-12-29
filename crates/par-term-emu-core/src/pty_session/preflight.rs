//! An `exec` that is certain to fail, found before the fork. portable-pty
//! closes the pipe std reports it through, so the child would abort on the
//! terminal and `spawn()` would report success.
//!
//! When in doubt the spawn goes ahead. Left open: a failure inside the
//! ELF loader, a binary for another machine, limits the kernel applies
//! beyond the ones below, and a relative `#!` interpreter where the child's
//! start directory is not known here (no cwd and no `HOME`).

use portable_pty::CommandBuilder;
use std::ffi::CString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Bytes of a script the kernel reads for its `#!` line on Linux.
const SCRIPT_HEAD: usize = 256;

/// Interpreters of interpreters followed: Linux gives `ELOOP` a little further
/// on. XNU does not follow a chain at all: it answers `ENOEXEC`, on which
/// `execvp` runs `/bin/sh`.
const INTERPRETER_DEPTH: usize = if cfg!(target_os = "linux") { 4 } else { 1 };

/// The error `exec` of `cmd` is certain to give.
pub(super) fn exec_error(cmd: &CommandBuilder) -> Option<String> {
    if let Some(err) = too_long(cmd) {
        return Some(err);
    }
    // portable-pty reports a program that cannot be executed at all.
    let program = resolve(cmd).filter(|program| executable(program))?;
    if special_file(&program) {
        return Some(format!(
            "{}: {}",
            program.display(),
            std::io::Error::from_raw_os_error(libc::EACCES)
        ));
    }
    let mut script = program.clone();
    for _ in 0..INTERPRETER_DEPTH {
        let mut interpreter = interpreter_of(&script)?;
        // The kernel resolves a relative one against the child's directory.
        if interpreter.is_relative() {
            interpreter = start_dir(cmd)?.join(interpreter);
        }
        let code = match std::fs::metadata(&interpreter) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => libc::ENOENT,
            Err(_) => return None,
            Ok(found) if !found.is_file() || found.permissions().mode() & 0o111 == 0 => {
                libc::EACCES
            }
            Ok(_) => {
                script = interpreter;
                continue;
            }
        };
        return Some(format!(
            "{}: interpreter {interpreter:?}: {}",
            program.display(),
            std::io::Error::from_raw_os_error(code)
        ));
    }
    None
}

/// A FIFO, device or socket: `access` allows it and `exec` does not.
/// Never opened, which could block.
fn special_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|found| !found.is_file() && !found.is_dir())
}

/// The directory the child starts in, where it is certain: the cwd, or else
/// `HOME`. Without either, portable-pty asks the password database.
fn start_dir(cmd: &CommandBuilder) -> Option<PathBuf> {
    match cmd.get_cwd() {
        Some(dir) => Some(PathBuf::from(dir)),
        None => cmd.get_env("HOME")?.to_str().map(PathBuf::from),
    }
}

/// Arguments and environment over the kernel's limit. The total takes a
/// pointer for each entry, as the kernel does (Linux and XNU). The program
/// path and the `NULL` ends are left out, so never more than it counts.
fn too_long(cmd: &CommandBuilder) -> Option<String> {
    let args = cmd.get_argv().iter().map(|arg| arg.len() + 1);
    let env = cmd
        .iter_full_env_as_str()
        .map(|(key, value)| key.len() + value.len() + 2);
    let sizes: Vec<usize> = args.chain(env).collect();
    let (total, one) = limits()?;
    let pointers = sizes.len() * std::mem::size_of::<usize>();
    let over =
        sizes.iter().any(|&size| size > one) || sizes.iter().sum::<usize>() + pointers > total;
    over.then(|| std::io::Error::from_raw_os_error(libc::E2BIG).to_string())
}

/// The limit on all of the arguments and environment, and on one of them.
#[cfg(target_os = "linux")]
fn limits() -> Option<(usize, usize)> {
    // Not `sysconf(_SC_ARG_MAX)`: musl reports a constant below what the
    // kernel takes, which is a quarter of the stack limit up to 6 MiB.
    let mut stack = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `stack` is a valid `rlimit` to write to.
    if unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut stack) } != 0 {
        return None;
    }
    // SAFETY: `sysconf` has no memory-safety preconditions.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    let one = 32 * page;
    let quarter = usize::try_from(stack.rlim_cur / 4).unwrap_or(usize::MAX);
    Some((quarter.min(6 << 20).max(one), one))
}

#[cfg(not(target_os = "linux"))]
fn limits() -> Option<(usize, usize)> {
    // SAFETY: `sysconf` has no memory-safety preconditions.
    let total = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).ok()?;
    Some((total, total))
}

fn executable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string.
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

/// The file portable-pty runs, or `None` where it is not clear: then its own
/// lookup reports what is missing.
fn resolve(cmd: &CommandBuilder) -> Option<PathBuf> {
    let program = Path::new(cmd.get_argv().first()?);
    if program.is_absolute() {
        return Some(program.to_path_buf());
    }
    let dir = start_dir(cmd)?;
    let text = program.as_os_str().as_bytes();
    if text.starts_with(b"./") || text.starts_with(b"../") {
        return Some(dir.join(program));
    }
    std::env::split_paths(cmd.get_env("PATH")?)
        .map(|entry| dir.join(entry).join(program))
        .find(|path| !path.is_dir() && executable(path))
}

/// The interpreter a `#!` script names, as written.
fn interpreter_of(program: &Path) -> Option<PathBuf> {
    // Opening a FIFO would block.
    if !std::fs::metadata(program).ok()?.is_file() {
        return None;
    }
    let mut head = Vec::with_capacity(SCRIPT_HEAD);
    let file = std::fs::File::open(program).ok()?;
    file.take(SCRIPT_HEAD as u64).read_to_end(&mut head).ok()?;
    let line = head.strip_prefix(b"#!")?;
    let line = match line.iter().position(|&b| b == b'\n') {
        Some(end) => &line[..end],
        // Cut off: macOS reads further than this did.
        None if head.len() == SCRIPT_HEAD => return None,
        None => line,
    };
    let name = line
        .split(|&b| matches!(b, b' ' | b'\t' | 0))
        .find(|word| !word.is_empty())?;
    // XNU also ends the line at `#`; Linux does not.
    if !cfg!(target_os = "linux") && name.contains(&b'#') {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty_session::PtySession;

    const TRUE: &str = if cfg!(target_os = "macos") {
        "/usr/bin/true"
    } else {
        "/bin/true"
    };
    /// What the kernel counts for a one-byte argument: the string, its NUL
    /// and its pointer.
    const SHORT: usize = 2 + std::mem::size_of::<usize>();

    fn command(args: &[&str]) -> CommandBuilder {
        let mut cmd = CommandBuilder::new(TRUE);
        cmd.args(args);
        cmd
    }

    #[test]
    fn many_short_arguments_over_the_limit_are_refused() {
        let (total, _) = limits().unwrap();
        // The strings alone are a fifth of the limit.
        let args = vec!["x"; total / SHORT + 1];
        assert!(too_long(&command(&args)).is_some());
    }

    #[test]
    fn a_list_just_under_the_limit_still_runs() {
        let (total, _) = limits().unwrap();
        let env: usize = command(&[])
            .iter_full_env_as_str()
            .map(|(k, v)| k.len() + v.len() + 2 + std::mem::size_of::<usize>())
            .sum();
        // Room for what the session adds to the environment.
        let args = vec!["x"; (total - env - 4096) / SHORT];
        assert_eq!(too_long(&command(&args)), None);
        let mut session = PtySession::new(80, 24, 0);
        session.spawn(TRUE, &args).unwrap();
        assert_eq!(session.wait().unwrap(), 0);
    }
}
