# Security Considerations for PTY Usage

This document outlines security considerations when using the PTY functionality in par-term-emu-core-rust.

## Table of Contents

- [API Overview](#api-overview)
- [Security Architecture](#security-architecture)
- [Command Injection Prevention](#command-injection-prevention)
  - [DO: Use Command + Args Array Format](#do-use-command--args-array-format)
  - [DON'T: Concatenate User Input into Commands](#dont-concatenate-user-input-into-commands)
  - [Validating User Input](#validating-user-input)
- [Environment Variable Security](#environment-variable-security)
  - [Inherited Environment](#inherited-environment)
  - [Secure Environment Practices](#secure-environment-practices)
  - [Remove Sensitive Variables](#remove-sensitive-variables)
- [Working Directory Security](#working-directory-security)
  - [Prevent Directory Traversal](#prevent-directory-traversal)
- [Shell Selection Security](#shell-selection-security)
  - [Default Shell Risks](#default-shell-risks)
  - [Secure Shell Usage](#secure-shell-usage)
- [Process Management Security](#process-management-security)
  - [Resource Limits](#resource-limits)
  - [Multiple Session Limits](#multiple-session-limits)
- [Terminal Query Response Security](#terminal-query-response-security)
  - [XTWINOPS Query Response Control](#xtwinops-query-response-control)
- [Input Validation](#input-validation)
  - [Keyboard Input Sanitization](#keyboard-input-sanitization)
- [Escape Sequence Output Gating](#escape-sequence-output-gating)
  - [Insecure Sequence Filter](#insecure-sequence-filter)
  - [OSC 7 Directory Reports](#osc-7-directory-reports)
  - [OSC 52 Clipboard Access](#osc-52-clipboard-access)
- [Graphics Protocol File Loading Security](#graphics-protocol-file-loading-security)
  - [Kitty Graphics Protocol File Transmission](#kitty-graphics-protocol-file-transmission)
  - [File Loading Implementation](#file-loading-implementation)
  - [Security Considerations](#security-considerations)
  - [Best Practices for Graphics Protocol](#best-practices-for-graphics-protocol)
  - [Example: Secure Graphics Usage](#example-secure-graphics-usage)
- [Terminal Size Validation](#terminal-size-validation)
- [Privilege Considerations](#privilege-considerations)
  - [Running as Non-Root](#running-as-non-root)
- [Logging and Audit](#logging-and-audit)
  - [Log Security Events](#log-security-events)
- [Summary of Best Practices](#summary-of-best-practices)
  - [Context Manager Pattern](#context-manager-pattern)
- [Security Checklist](#security-checklist)
- [Streaming Server Security (Network Attack Surface)](#streaming-server-security-network-attack-surface)
- [Multiplexer Daemon Security (par-mux, Local Attack Surface)](#multiplexer-daemon-security-par-mux-local-attack-surface)
- [Release Authenticity (Detached Signatures)](#release-authenticity-detached-signatures)
- [Resource Limits Reference](#resource-limits-reference)
- [Reporting Security Issues](#reporting-security-issues)

## API Overview

The `PtyTerminal.spawn()` method signature:

```python
term.spawn(
    command: str,                      # Required: command to execute
    args: list[str] | None = None,     # Optional: list of command arguments
    env: dict[str, str] | None = None, # Optional: environment variables (merges with inherited)
    cwd: str | None = None             # Optional: working directory
)
```

**Key Points:**
- `env` parameter **merges with and overrides specific keys** in the inherited environment (all parent env vars are inherited by default, then overridden by keys in `env`)
- `args` must be a list of strings or None (e.g., `args=["arg1", "arg2"]` or `args=None`)
- All path arguments (`cwd`, values in `args`) should be validated to prevent directory traversal
- Command must be absolute path (e.g., `/bin/bash`) or findable in `PATH`
- The system automatically drops size, multiplexer, par-mux, and agent-session variables from the inherited environment — see [Inherited Environment](#inherited-environment)
- Set `PAR_TERM_REPLY_XTWINOPS=0` **before creating `PtyTerminal`** to suppress XTWINOPS (CSI t) query responses (this setting is cached at terminal creation time)

**Convenience Methods:**
- `term.spawn_shell()` - Auto-detects and spawns default shell (uses `$SHELL` on Unix or `%COMSPEC%` on Windows, with fallback to `/bin/bash` or `cmd.exe` respectively)
- `PtyTerminal.get_default_shell()` - Static method that returns the default shell path for current platform

**Implementation Notes:**
- The Python wrapper passes `env` and `cwd` of `spawn()`/`spawn_shell()` to that one spawn only, so a secret given to one child does not reach the next; only an explicit Rust `set_env()`/`set_cwd()` persists
- Environment variables are stored internally as `Vec<(String, String)>` and applied during process spawn
- Working directory is stored as `Option<String>` and applied via `CommandBuilder::cwd()` if set
- The Python API accepts `dict[str, str]` for environment variables and `str` for working directory, which are converted to Rust types

## Security Architecture

Dependency advisories are gated by `make audit-deps` (cargo deny, `bun audit`, `pip-audit`; weekly in CI). Accepted advisories and the reasons they are tolerated are listed in `deny.toml` (Rust) and beside the `audit-deps` target in the `Makefile` (npm and Python).

The PTY system implements multiple security layers to protect against common attack vectors:

```mermaid
graph TB
    User[User Application]
    PTY[PtyTerminal]
    Validate[Input Validation]
    EnvFilter[Environment Filter]
    PtyPair[PTY Pair Master/Slave]
    ChildProc[Child Process]
    ReaderThread[Reader Thread]
    Terminal[Terminal Emulator]

    User -->|spawn command, args, env, cwd| Validate
    Validate -->|Validated inputs| EnvFilter
    EnvFilter -->|Filtered env: DROP_VARS and PAR_MUX_* removed| PTY
    PTY -->|Creates| PtyPair
    PtyPair -->|Spawns| ChildProc
    PTY -->|Starts| ReaderThread
    ReaderThread -->|Reads output| PtyPair
    ReaderThread -->|Process & filter XTWINOPS| Terminal
    User -->|write input| PTY
    PTY -->|Validated bytes| PtyPair
    PtyPair -->|Input| ChildProc

    class PTY primary
    class Validate,EnvFilter active
    class PtyPair,Terminal info
    class User external
    class ChildProc process
    class ReaderThread neutral

    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef process fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
```

### Security Boundaries

**Input Validation Layer**:
- Command injection prevention via args array
- Path traversal detection for `cwd` and file arguments
- Environment variable filtering and validation
- Terminal size bounds checking

**Environment Isolation**:
- Automatic filtering of inherited size, multiplexer, par-mux, and agent-session variables ([full list](#inherited-environment))
- Selective environment variable inheritance
- Sensitive variable removal (credentials, API keys)

**Process Isolation**:
- PTY provides process isolation from parent
- Resource limits via timeouts and session limits
- Non-root execution recommended
- Automatic cleanup via Drop trait and context managers

**Query Response Filtering**:
- Configurable XTWINOPS response filtering
- Prevention of information leakage via terminal queries
- Support for nested TUI applications

**Output Sequence Gating**:
- Disable flag for insecure sequences (OSC 52/8/9/777/99, color sets/resets, Sixel DCS, OSC 1337 file transfers)
- OSC 7 directory-report acceptance control
- OSC 52 clipboard reads disabled by default

## Command Injection Prevention

### DO: Use Command + Args Array Format

**SECURE** - Always pass commands and arguments separately:

```python
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)

# GOOD: Command and arguments are separate
term.spawn("/bin/ls", args=["-la", user_input_dir])

# GOOD: Shell with specific command
term.spawn("/bin/sh", args=["-c", safe_command])

# GOOD: With environment and working directory
term.spawn(
    command="/bin/ls", args=["-la"], env={"SAFE_VAR": "value"}, cwd="/safe/directory"
)
```

This prevents shell injection because arguments are not interpreted as shell commands.

### DON'T: Concatenate User Input into Commands

**INSECURE** - Don't build command strings with user input:

```python
# BAD: User input concatenated into shell command
user_file = input("Enter filename: ")  # User enters: file.txt; rm -rf /
dangerous_command = f"cat {user_file}"  # Becomes: cat file.txt; rm -rf /
term.spawn("/bin/sh", args=["-c", dangerous_command])  # EXECUTES rm -rf /!
```

### Validating User Input

If you must use user input in commands, validate and sanitize it:

```python
from pathlib import Path
from par_term_emu_core_rust import PtyTerminal


def safe_spawn_with_file(term, filename):
    """Safely spawn a command with user-provided filename"""
    # Validate filename
    if not filename or ".." in filename or filename.startswith("/"):
        raise ValueError("Invalid filename")

    # Use pathlib for safer path operations
    safe_dir = Path("/safe/directory")
    requested_path = (safe_dir / filename).resolve()

    # Verify it's still in the safe directory (prevents .. traversal)
    try:
        requested_path.relative_to(safe_dir)
    except ValueError:
        raise ValueError("Path traversal attempt detected")

    # Verify file exists and is a regular file
    if not requested_path.is_file():
        raise ValueError("Not a valid file")

    # Use args array format - prevents shell injection
    term.spawn(command="/bin/cat", args=[str(requested_path)])


# Example usage
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
safe_spawn_with_file(term, "document.txt")  # OK: /safe/directory/document.txt
# safe_spawn_with_file(term, "../etc/passwd")  # Raises ValueError
```

## Environment Variable Security

### Inherited Environment

**Important**: `PtyTerminal` inherits ALL parent process environment variables by default, including:
- `PATH` - Can be manipulated to execute malicious binaries
- `LD_PRELOAD` / `LD_LIBRARY_PATH` - Can load malicious libraries
- Authentication tokens and API keys
- Database connection strings

**Automatic Environment Filtering**:
- Every spawn drops these inherited variables (`DROP_VARS` in `crates/par-term-emu-core/src/pty_session/lifecycle.rs`, plus a prefix match):
  - **Size hints** — `COLUMNS`, `LINES`. They are static and do not update on resize. Many libraries (Python's `shutil.get_terminal_size()`, some TUIs) prefer them over `ioctl(TIOCGWINSZ)` and would stay stuck at the parent terminal's size.
  - **Parent multiplexer** — `TMUX`, `TMUX_PANE`, `STY`, `WINDOW`. The child runs in a new PTY, not the parent's tmux or screen pane; tools like fzf would otherwise render in the parent pane.
  - **par-mux pane identity** — every `PAR_MUX_*` variable. A PTY spawned inside a mux pane must not report agents to the outer daemon; mux panes re-add their own values.
  - **Outer agent-session identity** — `CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_MESSAGING_TOKEN`, `OMPCODE`, `CODEX_THREAD_ID`. A spawned shell is not a child agent of whatever started this process.
- The `env` argument to `spawn()`/`spawn_shell()` (Python) or `PtySession::set_env()` (Rust) re-adds any of them for an intentional child session.
- Set `PAR_TERM_REPLY_XTWINOPS=0` before creating `PtyTerminal` to suppress XTWINOPS query responses (this setting is cached at terminal creation time; changing it after will have no effect)

### Secure Environment Practices

```python
from par_term_emu_core_rust import PtyTerminal

# GOOD: Explicitly override sensitive environment variables
# Pass env parameter to merge with inherited environment, overriding specific keys
safe_overrides = {
    "PATH": "/usr/local/bin:/usr/bin:/bin",  # Controlled PATH
    "HOME": "/home/user",
    "USER": "safeuser",
    # Note: The following are set automatically by the PTY system:
    #   TERM=xterm-256color
    #   COLORTERM=truecolor
    #   TERM_PROGRAM=kitty
    #   KITTY_WINDOW_ID=1
    #   KITTY_PID=<process_id>
    # These enable Kitty graphics protocol detection and can be overridden if needed
    # Clear sensitive variables by setting to empty string
    "AWS_SECRET_KEY": "",
    "DATABASE_PASSWORD": "",
    "API_TOKEN": "",
}

term = PtyTerminal(80, 24)
term.spawn("/bin/sh", env=safe_overrides)

# Environment merge order (see spawn_internal() in crates/par-term-emu-core/src/pty_session/lifecycle.rs):
# 1. Inherit all parent env vars except the dropped set (see Inherited Environment:
#    COLUMNS/LINES, TMUX/TMUX_PANE/STY/WINDOW, PAR_MUX_*, agent-session vars)
# 2. Set terminal-specific environment variables:
#    - TERM=xterm-256color
#    - COLORTERM=truecolor
#    - TERM_PROGRAM=kitty
#    - KITTY_WINDOW_ID=1
#    - KITTY_PID=<current process ID>
# 3. Override with keys from env parameter (user-specified values)
# To completely isolate the environment, you must override ALL inherited vars
```

```python
# CAUTION: This inherits everything from parent
term.spawn_shell()  # Includes all parent env vars (except the dropped set)!

# BETTER: Explicitly control environment even with spawn_shell
term.spawn(
    PtyTerminal.get_default_shell(),
    args=None,
    env={
        "PATH": "/usr/local/bin:/usr/bin:/bin",  # Override specific vars
        "AWS_SECRET_KEY": "",  # Clear sensitive vars
        "DATABASE_PASSWORD": "",
    },
)
```

### Remove Sensitive Variables

```python
import os

# OPTION 1: Remove from parent process environment before spawning
# This affects all future spawn calls
dangerous_vars = ["AWS_SECRET_KEY", "DATABASE_PASSWORD", "API_TOKEN"]

for var in dangerous_vars:
    if var in os.environ:
        del os.environ[var]

term.spawn_shell()
```

```python
# OPTION 2: Override sensitive variables with empty values
# This only affects this specific spawn call
term = PtyTerminal(80, 24)
term.spawn(
    "/usr/bin/app",
    env={
        "AWS_SECRET_KEY": "",  # Override with empty value
        "DATABASE_PASSWORD": "",
        "API_TOKEN": "",
    },
)
```

**Important**: The `env` parameter in `spawn()` **merges with and overrides specific keys** in the inherited environment. The process is:
1. All parent environment variables are inherited, except the ones listed under [Inherited Environment](#inherited-environment), which are filtered out automatically
2. `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=kitty`, `KITTY_WINDOW_ID=1`, and `KITTY_PID=<process_id>` are set automatically for Kitty graphics protocol support
3. Variables specified in `env` override all previous values (including TERM/COLORTERM/TERM_PROGRAM if specified)
4. The merged environment is passed to the spawned process

The `env` parameter does NOT replace the entire environment. To create a completely isolated environment, you must explicitly override ALL inherited variables with safe values, or clean the parent's `os.environ` first.

**Security Best Practice**: When using `env` parameter, always explicitly set or clear ALL potentially sensitive environment variables to prevent unintended leakage.

## Working Directory Security

### Prevent Directory Traversal

```python
from pathlib import Path
from par_term_emu_core_rust import PtyTerminal


def safe_spawn_with_cwd(term, user_dir, command, args=None):
    """Safely spawn a process with validated working directory"""
    # Validate and resolve path
    safe_root = Path("/home/user/workspaces")
    requested_path = (safe_root / user_dir).resolve()

    # Verify it's within safe_root (prevents .. traversal)
    try:
        requested_path.relative_to(safe_root)
    except ValueError:
        raise ValueError("Directory traversal attempt detected")

    # Verify directory exists and is a directory
    if not requested_path.is_dir():
        raise ValueError("Not a valid directory")

    # Spawn with validated working directory
    term.spawn(command=command, args=args, cwd=str(requested_path))


# Example usage
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
safe_spawn_with_cwd(term, "project1", "/bin/bash")  # OK
# safe_spawn_with_cwd(term, "../etc", "/bin/bash")  # Raises ValueError
```

## Shell Selection Security

### Default Shell Risks

The `spawn_shell()` method uses the `$SHELL` environment variable on Unix (or `%COMSPEC%` on Windows):

```python
# Uses $SHELL from environment on Unix (could be manipulated!)
# Uses %COMSPEC% on Windows (typically cmd.exe)
term.spawn_shell()
```

**Risk**: If an attacker controls `$SHELL` (Unix) or `%COMSPEC%` (Windows), they can execute arbitrary programs.

### Secure Shell Usage

```python
import os
from pathlib import Path
from par_term_emu_core_rust import PtyTerminal

# GOOD: Explicitly validate and specify the shell
ALLOWED_SHELLS = ["/bin/bash", "/bin/sh", "/bin/zsh", "/usr/bin/fish"]


def safe_spawn_shell(term):
    """Spawn a shell with validation"""
    # Get shell from environment (could be user-controlled!)
    shell = os.environ.get("SHELL", "/bin/sh")

    # Validate shell is in allowed list
    if shell not in ALLOWED_SHELLS:
        print(f"Warning: Shell {shell} not allowed, using /bin/sh")
        shell = "/bin/sh"

    # Verify shell exists and is executable
    shell_path = Path(shell)
    if not shell_path.is_file() or not os.access(shell, os.X_OK):
        print(f"Warning: Shell {shell} not found or not executable, using /bin/sh")
        shell = "/bin/sh"

    # Spawn the validated shell
    term.spawn(command=shell)


# Example usage
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
safe_spawn_shell(term)
```

**Alternative**: Use the static method with default shell detection:
```python
from par_term_emu_core_rust import PtyTerminal

# Get default shell using static method
# On Unix: $SHELL or /bin/bash (fallback)
# On Windows: %COMSPEC% or cmd.exe (fallback)
default_shell = PtyTerminal.get_default_shell()
print(f"Using shell: {default_shell}")

term = PtyTerminal(80, 24)
term.spawn_shell()  # Convenience method that uses get_default_shell() internally
```

## Process Management Security

### Resource Limits

Prevent resource exhaustion:

```python
import time
from par_term_emu_core_rust import PtyTerminal


def spawn_with_timeout(term, command, args=None, env=None, cwd=None, timeout=30):
    """Spawn a process with timeout"""
    term.spawn(command=command, args=args, env=env, cwd=cwd)

    start_time = time.time()
    while term.is_running():
        if time.time() - start_time > timeout:
            print(f"Process timeout after {timeout}s")
            term.kill()
            break
        time.sleep(0.1)

    return term.try_wait()


# Example usage
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
exit_code = spawn_with_timeout(term, "/bin/sleep", args=["100"], timeout=5)
print(f"Process exited with code: {exit_code}")  # Will be killed after 5s
```

### Multiple Session Limits

```python
from par_term_emu_core_rust import PtyTerminal

MAX_SESSIONS = 10


class SessionManager:
    def __init__(self):
        self.sessions = []

    def create_session(self, cols, rows):
        # Enforce limit
        if len(self.sessions) >= MAX_SESSIONS:
            raise RuntimeError(f"Maximum {MAX_SESSIONS} sessions allowed")

        term = PtyTerminal(cols, rows)
        self.sessions.append(term)
        return term

    def cleanup(self):
        for term in self.sessions:
            if term.is_running():
                term.kill()
        self.sessions.clear()
```

## Terminal Query Response Security

### XTWINOPS Query Response Control

The terminal emulator automatically responds to certain terminal queries (XTWINOPS CSI t sequences) to support nested TUI applications like vim, tmux, and htop. However, when shells have `ECHOCTL` enabled, these responses can become visible in the terminal output, creating visual noise.

**Security Control**: Set the `PAR_TERM_REPLY_XTWINOPS` environment variable to control this behavior:

```python
import os
from par_term_emu_core_rust import PtyTerminal

# Disable XTWINOPS responses (prevents visible query echoes)
os.environ["PAR_TERM_REPLY_XTWINOPS"] = "0"

# IMPORTANT: Must be set BEFORE creating PtyTerminal
# The setting is read and cached at terminal creation time
term = PtyTerminal(80, 24)
term.spawn_shell()

# Note: Changing os.environ["PAR_TERM_REPLY_XTWINOPS"] after terminal creation has no effect
```

**Default Behavior**: XTWINOPS responses are **enabled by default** (`PAR_TERM_REPLY_XTWINOPS=1` or unset) to ensure nested TUI applications work correctly. Only disable if you experience visual artifacts or want to prevent potential information leakage via terminal queries.

**When to Disable**:
- Shell environment has `ECHOCTL` enabled (common in some configurations)
- Security-sensitive environments where terminal query responses could leak information (e.g., terminal dimensions)
- Testing scenarios where query responses interfere with output validation

**Technical Details**:
- This setting is cached when `PtyTerminal` is created by reading `PAR_TERM_REPLY_XTWINOPS` from the environment (checked once at initialization in `PtySession::new()`, stored in an `Arc<AtomicBool>`)
- Default behavior: enabled (returns true) if env var is unset, not "0", or not "false" (case-insensitive)
- The check is: `std::env::var("PAR_TERM_REPLY_XTWINOPS").ok().map(|v| v != "0" && v.to_lowercase() != "false").unwrap_or(true)`
- Changing the environment variable after terminal creation has no effect on that terminal instance
- The filtering is implemented in the PTY reader thread (`start_reader_thread` in `crates/par-term-emu-core/src/pty_session/reader.rs`)
- When disabled, CSI sequences ending with 't' are filtered from responses before being written back to the PTY master
- Device query responses are processed by scanning for escape sequences (`\x1B[`) and checking the final byte
- Only CSI sequences with alphabetic final byte 't' are dropped when filtering is enabled (other sequences pass through)
- This prevents XTWINOPS responses from being echoed visibly when shells have `ECHOCTL` enabled

## Input Validation

### Keyboard Input Sanitization

```python
from par_term_emu_core_rust import PtyTerminal


def safe_send_input(term, user_input):
    """Safely send user input to terminal"""

    # Limit input length
    if len(user_input) > 4096:
        raise ValueError("Input too long")

    # Check for dangerous control sequences
    dangerous_sequences = [
        b"\x1b[6n",  # Device Status Report (can leak info)
        b"\x1b]",  # OSC sequences (can be misused)
    ]

    input_bytes = user_input.encode("utf-8")
    for seq in dangerous_sequences:
        if seq in input_bytes:
            raise ValueError("Dangerous escape sequence detected")

    term.write(input_bytes)
```

## Escape Sequence Output Gating

Everything a program writes to the terminal is untrusted input. Beyond the
XTWINOPS reply filter above, three embedder-side controls gate what
escape-sequence output can do past changing the screen: an insecure-sequence
filter, OSC 7 acceptance, and clipboard read policy. All are methods on
`Terminal` and `PtyTerminal` (the same names on both classes), and all survive
`reset()` (RIS), so a program running in the session cannot undo the
embedder's policy.

The C API has `ptec_terminal_set_disable_insecure_sequences(term, true)` for
the insecure-sequence filter, `ptec_terminal_set_accept_osc7` for OSC 7, and
`ptec_terminal_set_allow_file_media(term, false)`, which refuses the Kitty
file media described under
[Graphics Protocol File Loading Security](#graphics-protocol-file-loading-security).
Clipboard reads are always off in C. A clipboard write reaches a C host only
as an event, which the host applies under its own policy.

### Insecure Sequence Filter

`Terminal.set_disable_insecure_sequences(True)` drops potentially hostile
sequences before their handlers run. The default is `False` (everything listed
below executes). When enabled, it blocks:

- **OSC 52** (clipboard), **OSC 8** (hyperlinks), **OSC 9**, **OSC 777**, and
  **OSC 99** (notifications) — dropped whole. A hyperlink still open when the
  filter is turned on is closed, and a restored snapshot leaves none open while
  the filter is on. Cells already written keep their link
- **OSC 4** (palette set), **OSC 104** (palette reset), and **OSC 110/111/112**
  (default fg/bg/cursor color resets) — dropped
- **OSC 10/11/12** color *sets* — dropped; a `?` query on those codes is still
  answered
- **Sixel graphics** (DCS … q) — blocked at the DCS hook. Sixel payload limits
  (raster size, repeat count, retained graphics) live in the
  [Resource Limits Reference](#resource-limits-reference)
- **OSC 1337 `File`, `MultipartFile`, `FilePart`, `FileEnd` and
  `RequestUpload`** (inline images, file downloads, upload requests) — dropped
  whole, well formed or not: no image, transfer, event or reply, also for a
  sequence over the OSC length limit. Enabling the flag during a multipart
  transfer ends it as failed (`FileTransferFailed` for a download,
  `InlineImageDropped` for an image). The other OSC 1337 commands still run

Kitty graphics sequences are **not** gated by this flag; their exposure is
bounded by the decode caps in the
[Resource Limits Reference](#resource-limits-reference). Blocked sequences are
logged at Debug level under the `SECURITY` target.

### Cell Border DCS (experimental)

The cell border protocol (`DCS 1 + b cell-border;...  ST`, off by default; see
[VT_TECHNICAL_REFERENCE.md](VT_TECHNICAL_REFERENCE.md#cell-borders-dcs-1--b))
is parsed strictly, as its spec requires. The DCS dispatcher classifies the
sequence by parameter, intermediate and final byte together, so any other `b`
sequence stays an unknown DCS, and it buffers at the protocol's own
`MAX_CELL_BORDER_PAYLOAD_BYTES` cap: a payload over 256 bytes trips the buffer
and the whole sequence is dropped at `ST`, never applied in part. The payload
parser (`crates/par-term-emu-core/src/cell_borders/parse.rs`) rejects a command
whole on any malformed field; the only lenient area is the `key=value`
extension fields, which cannot make the terminal do anything the positional
fields did not already allow. Every distinct border set an application paints
is interned in a per-terminal table capped at `MAX_BORDER_SETS`, so an
application that computes a new color per cell per frame cannot grow memory
without bound: past the cap, dead sets are reclaimed by a sweep whose cost is
bounded by the grid, and that sweep is rate limited to one per parse pass and
one per second, so between allowed sweeps a full table simply refuses new sets.
Borders are a cell attribute like a background color and never affect text
selection or copying: they are never copied as characters and keep their own
color under inverse, faint, conceal, blink and selection highlighting. A table
read back from a snapshot is untrusted input: one that holds the empty set or
more than the cap is rejected whole, and out-of-range ids clamp to no borders.

### OSC 7 Directory Reports

OSC 7 and iTerm2's OSC 1337 `CurrentDir` tell the emulator what the shell
reports as its working directory, feeding the terminal's cwd API (and, in
par-mux, a respawn-pane start-directory candidate). Acceptance is **off by
default** (audit finding SEC-005, defense in depth): the report is
remote-emitted program output, so `Terminal.set_accept_osc7(True)` opts a
host into directory tracking. The par-mux multiplexer opts in at pane
spawn — its consumers gate the report by host (`osc7_host_is_local`),
and the host probe never trusts pane output for the git badge. A payload
whose decoded path contains control characters is rejected regardless of
the flag (SEC-117).

### OSC 52 Clipboard Access

An OSC 52 write stores its payload (bounded by the OSC data cap,
`Terminal.set_max_osc_data_length`, 1 MiB by default) in the terminal's
internal clipboard, where the embedding application can read it. The query
form — `OSC 52 ; c ; ?`, which returns the clipboard content to the program
that asked — receives a reply **only** when
`Terminal.set_allow_clipboard_read(True)` is set; the default is `False`, so
untrusted output cannot read the clipboard back. The write form is gated
separately by `Terminal.set_allow_clipboard_write`: the default `True` keeps
OSC 52 writes working, and `False` makes them a silent no-op, so a host that
mirrors the terminal clipboard to the system clipboard can refuse writes
from untrusted output (SEC-003). The streaming server's `clipboard` set
request honors the same flag and is refused the same way (with a debug log
naming the client), so the flag covers both write paths into the terminal
clipboard. Both flags survive RIS.
`set_disable_insecure_sequences(True)` blocks both directions.

## Graphics Protocol File Loading Security

### Kitty Graphics Protocol File Transmission

The terminal emulator supports the Kitty graphics protocol, which includes file transmission modes (`t=f` and `t=t`). When enabled, applications can send image file paths instead of inline image data. File media are driven by terminal **output** — any program writing to the terminal can name a path — so since 0.52.0 they sit behind a gate (SEC-101/102/103) rather than a set of path checks alone.

**Security Measures Implemented**:

1. **File-Media Mode Gate**: file transmission is opt-in per medium through the terminal's `allow_file_media` setting — `"off"` (no file is ever opened), `"temp_only"` (the default: only the gated `t=t` form), or `"all"` (`t=f` reads any file the process can read; `t=t` still requires the temp-root gate before deleting). The mode is checked before touching the filesystem, so a probe leaks no existence information. Set it with `Terminal.set_allow_file_media(...)` or `PtyTerminal.set_allow_file_media(...)` from Python (both classes expose the gate — a `PtyTerminal` runs untrusted programs, so it can be hardened directly), or the streaming server's `kitty_file_media` config (default `"temp_only"`, applied to the session terminal whether it was factory-created or caller-supplied).
2. **Temp-Root and Name Gate (`t=t`)**: the canonicalized path must sit under an allowed temp root (`$TMPDIR`, `/tmp`, `/dev/shm`) **and** carry the spec's `tty-graphics-protocol` marker in its filename — kitty's own rule for the temp-file medium. Refused without touching the file otherwise.
3. **Directory Traversal Prevention**: paths containing a `..` path *component* are rejected (a literal `..` inside a filename, e.g. `my..notes.png`, is not a component and is allowed)
4. **Handle-Based Validation (no final-component symlinks)**: the file is opened with `O_NOFOLLOW` (no final symlink component), validated through the opened handle (regular file, size), and read from that same handle — closing the check-then-read race where a swapped link redirects the read after validation. On Windows, where std has no `O_NOFOLLOW`, the canonicalize gate has already resolved the path and the check-to-open window is accepted.
5. **File Size Limits**: maximum file size of 100MB to prevent memory exhaustion
6. **Decode Before Delete**: a `t=t` file is deleted only after the payload decodes as an image, and only when temp-file retention is off. In a par-mux pane the daemon's terminal retains `t=t` temp files so client mirrors can read them from the forwarded `%output` bytes; the client that actually renders the graphic deletes it, re-checking the same gate.

**Transmission Modes**:
- `t=d` - Direct base64 image data (no file access, most secure)
- `t=f` - File path (raw UTF-8 string, NOT base64-encoded) - **Requires `allow_file_media="all"`**; reads any file the emulator process can read
- `t=t` - Temporary file path (raw UTF-8 string, auto-deleted after decoding) - gated to spec-named files under an allowed temp root; enabled at the default `allow_file_media="temp_only"`
- `t=s` - Shared memory (not supported)

### File Loading Implementation

The file loading security implementation is located in the `load_file_data()` method in `crates/par-term-emu-core/src/graphics/kitty/`. Validations run in this order, each refusing with a distinct error before the next runs:

1. **UTF-8 Path Validation** — paths are decoded from the raw bytes (not base64-encoded for file transmission) and must be valid UTF-8.
2. **Directory Traversal Prevention** — component-wise, not substring: `my..notes.png` has no `..` component and stays readable, `a/../b` does not. Applied before any filesystem operation.
3. **Mode Gate** — `t=f` requires `allow_file_media="all"`; `t=t` is refused under `"off"`. Checked before touching the filesystem so a probe leaks no existence information.
4. **Temp Gate (`t=t` only)** — the canonicalized path must sit under an allowed temp root and its filename must contain `tty-graphics-protocol`.
5. **Handle-Based Open and Validation** — opened with `O_NOFOLLOW`, `fstat`'d through the handle (regular file, ≤ 100MB), and read from that same handle, so the file read is the file checked.
6. **Deferred Delete** — for a non-retained `t=t` read, the delete is returned to the caller and performed only after the payload decodes as an image.

### Security Considerations

**File System Access Risks**:
- Applications can request loading of **any readable file** on the system (within the user's permissions) — but only under `allow_file_media="all"`; the default `"temp_only"` refuses `t=f` outright and confines `t=t` to spec-named files under temp roots
- Absolute paths are readable **by design** under `"all"`: the requesting application already runs with the emulator user's privileges and could read those files directly, so restricting readable roots would not reduce its access
- No sandboxing or chroot isolation is applied
- Applications could potentially:
  - Probe for file existence by observing error messages
  - Read sensitive files the user has access to (e.g., `~/.ssh/id_rsa`)
  - Cause resource exhaustion by requesting large files repeatedly

**Mitigations**:
1. **User Permission Model**: File loading operates with the same permissions as the terminal emulator process. If running as a non-root user, sensitive system files are inaccessible.
2. **Size Limits**: 100MB maximum file size prevents single-file memory exhaustion
3. **No Execution**: Files are only read and decoded as images, never executed
4. **Path Check Is Not a Sandbox**: The `..` component check blocks explicit parent-directory traversal within a supplied path only. Under `allow_file_media="all"` it is not a sandbox and does not restrict which absolute paths may be read — treat that mode accordingly. The default `"temp_only"` mode is the safe configuration: `t=f` is refused and `t=t` is confined to spec-named files under temp roots.

**Recommendations**:

```python
# GOOD: Run terminal emulator as restricted user
# Limits file access to user's own files
import os
import pwd


def drop_privileges():
    """Run as restricted user"""
    if os.getuid() == 0:
        pwnam = pwd.getpwnam("appuser")
        os.setgid(pwnam.pw_gid)
        os.setuid(pwnam.pw_uid)


drop_privileges()
term = PtyTerminal(80, 24)
```

```python
# GOOD: Monitor for suspicious file access patterns
import logging

logger = logging.getLogger(__name__)

# Log graphics loading errors (may indicate probing)
# Implementation would need to be added to the Rust side
# for full logging of file access attempts
```

**Advanced Security** (Future Enhancements):
- Consider adding a configurable allowlist of directories for file loading
- Implement rate limiting to prevent rapid file access probing
- Add audit logging for all file loading attempts
- Consider sandboxing or chroot for file operations

### Integer Overflow Protection (Kitty Pixel Decoding, 0.43.1)

`decode_pixels()` in `crates/par-term-emu-core/src/graphics/kitty/` decodes the Kitty graphics protocol's raw `Rgba`/`Rgb` pixel formats, where `width`/`height` are attacker-controlled `u32` values taken directly from the escape sequence. Computing the expected buffer size as `width * height * (3 or 4)` can wrap `usize` on overflow, which would bypass the size check that follows it and could yield a `TerminalGraphic` claiming huge dimensions over a tiny backing buffer (out-of-bounds read / panic DoS on later access). The fix uses `checked_mul` for every multiplication in that size calculation and returns a `GraphicsError::KittyError` on overflow instead of silently wrapping. The Kitty PNG decode path is separately guarded by a `MAX_IMAGE_PIXELS` product cap on the decoded width × height.

Encoded images (kitty `f=100` and iTerm2 inline images) are probed for their declared dimensions before decoding and refused when either axis exceeds `MAX_IMAGE_DIMENSION` or the product exceeds `MAX_IMAGE_PIXELS`, so a small decompression-bomb payload never allocates its declared size (SEC-002). The decoder's allocation ceiling is also held to `MAX_IMAGE_PIXELS * 4` bytes instead of the image crate's 512 MiB default.

Those caps bound one image, not a flood of them: a GIF of a few dozen bytes can declare a screen of tens of millions of pixels. Each terminal therefore keeps a decode allowance. It starts at `MAX_IMAGE_PIXELS`, every byte of input (and of a kitty `t=f`/`t=t` file) adds `DECODE_PIXELS_PER_INPUT_BYTE` pixels, what is left over is cut back to `MAX_IMAGE_PIXELS` before the next input is parsed, and a reset (RIS) does not refill it. Every image pays its width times height before it is decoded, raw kitty data and declared sixel rasters included. An encoded JPEG pays that `1 + scans / 32` times, counting its start-of-scan markers (`FF DA`) before the decode, because each scan of a progressive JPEG is another pass over the image: an ordinary one, with about ten scans, pays once. An image the allowance cannot pay for is refused (kitty replies `EINVAL` under the `q=` rules, iTerm2 raises `InlineImageDropped`, both raise `OutputBudgetExceeded`); a sixel raster falls back to the size that was drawn. The decoder's allocation ceiling is further held to 16 bytes per declared pixel plus 1 MiB, because a GIF frame may be larger than its screen.

### Retained Graphics Memory Budget (SEC-001)

Kitty images transmitted with an image ID (`a=t`/`a=T` with `i=`) and animation frames (`a=f`) are retained in the `GraphicsStore` beyond the placement that displays them. Their decoded pixel bytes count against a store-wide budget, `GraphicsLimits::max_total_memory` (default `DEFAULT_MAX_GRAPHICS_MEMORY_BYTES`), and the number of retained image IDs is capped at `MAX_KITTY_IMAGES`. When an insert would exceed either bound, the oldest image ID (its stored image and animation together) is evicted first, the way kitty itself evicts; an image or frame that cannot fit on its own is dropped. Each animation keeps at most `MAX_ANIMATION_FRAMES` frames, and at most `MAX_VIRTUAL_PLACEMENTS` distinct `U=1` virtual placements are kept (existing keys still update). Evictions and drops increment `GraphicsStore::dropped_count()`. Visible placements already hold their own reference to the pixels, so eviction never blanks an image on screen. Placements are bounded separately: by count (`max_graphics_count` visible per screen, primary and alternate each, and `max_scrollback_graphics` scrollback) and by the same `max_total_memory` byte budget over their pixel buffers (a buffer shared by several placements counts once). The byte budget is shared by both screens and evicts the oldest scrollback graphic first, then a visible placement of the screen in use, then one of the hidden screen, never the newest placement. Among the visible placements of a screen, both bounds take the oldest that is nobody's parent, and the oldest only when every one is a parent. The store's worst-case retained pixel memory is therefore twice `max_total_memory`. Numbers: [Resource Limits Reference](#resource-limits-reference).

### Best Practices for Graphics Protocol

1. ✅ **Run as non-root** - Limits file access to user's own files
2. ✅ **Prefer direct transmission (`t=d`)** - No file system access required
3. ✅ **Monitor resource usage** - Watch for memory exhaustion from large images
4. ⚠️ **Be aware of file access** - Applications can read any file the user can read
5. ⚠️ **Consider trusted applications only** - Don't run untrusted applications with graphics support in sensitive environments

### Example: Secure Graphics Usage

```python
from par_term_emu_core_rust import PtyTerminal

# Create terminal with standard user permissions
term = PtyTerminal(80, 24)

# Spawn shell - inherits user permissions
# Any file loading requests will be subject to:
# - User's file permissions (can't read files user can't read)
# - 100MB size limit
# - Directory traversal prevention
# - File type validation
term.spawn_shell()

# Direct transmission is always safer than file transmission
# Encourage applications to use t=d mode when possible
```

## Terminal Size Validation

```python
from par_term_emu_core_rust import PtyTerminal


def safe_resize(term, cols, rows):
    """Safely resize terminal with validation"""

    # Enforce reasonable limits
    MAX_COLS = 500
    MAX_ROWS = 200
    MIN_COLS = 10
    MIN_ROWS = 5

    if not (MIN_COLS <= cols <= MAX_COLS):
        raise ValueError(f"Columns must be between {MIN_COLS} and {MAX_COLS}")

    if not (MIN_ROWS <= rows <= MAX_ROWS):
        raise ValueError(f"Rows must be between {MIN_ROWS} and {MAX_ROWS}")

    term.resize(cols, rows)
```

## Privilege Considerations

### Running as Non-Root

**Always run PTY applications as non-root users** to limit damage from exploits:

```python
import os
import pwd
from par_term_emu_core_rust import PtyTerminal


def drop_privileges(username="nobody"):
    """Drop privileges to specified user"""
    if os.getuid() != 0:
        # Not root, nothing to drop
        return

    # Get user info
    pwnam = pwd.getpwnam(username)

    # Drop privileges
    os.setgid(pwnam.pw_gid)
    os.setuid(pwnam.pw_uid)

    # Verify we dropped privileges
    if os.getuid() == 0 or os.getgid() == 0:
        raise RuntimeError("Failed to drop privileges")


# Drop privileges before creating PTY sessions
drop_privileges("appuser")

# Now safe to create sessions
term = PtyTerminal(80, 24)
```

## Logging and Audit

### Log Security Events

```python
import logging
from par_term_emu_core_rust import PtyTerminal

logging.basicConfig(level=logging.INFO)
logger = logging.getLogger(__name__)


def secure_spawn(term, command, args=None, env=None, cwd=None, user_id=None):
    """Spawn with audit logging"""

    logger.info(
        f"PTY spawn requested: user={user_id}, "
        f"command={command}, args={args}, "
        f"env_keys={list(env.keys()) if env else None}, "
        f"cwd={cwd}"
    )

    try:
        term.spawn(command=command, args=args, env=env, cwd=cwd)
        logger.info(f"PTY spawn successful: user={user_id}, pid={term.is_running()}")
    except Exception as e:
        logger.error(f"PTY spawn failed: user={user_id}, error={e}")
        raise


# Example usage
from par_term_emu_core_rust import PtyTerminal

term = PtyTerminal(80, 24)
secure_spawn(
    term,
    "/bin/bash",
    env={"SAFE_MODE": "true"},
    cwd="/home/user/workspace",
    user_id="alice",
)
```

## Summary of Best Practices

1. ✅ **Always use command + args array format** - Never concatenate user input into shell commands
2. ✅ **Validate and sanitize all user input** - Check paths, filenames, and command arguments
3. ✅ **Control environment variables** - Don't blindly inherit parent environment
4. ✅ **Explicitly specify shells** - Don't trust `$SHELL` environment variable
5. ✅ **Implement timeouts** - Kill runaway processes
6. ✅ **Limit resources** - Constrain terminal size, number of sessions, process runtime
7. ✅ **Run as non-root** - Use least-privilege principle
8. ✅ **Log security events** - Audit all PTY operations
9. ✅ **Handle cleanup properly** - Always kill processes when done (use context managers or explicit kill())
10. ✅ **Validate terminal sizes** - Prevent resource exhaustion via extreme dimensions

### Context Manager Pattern

`PtyTerminal` supports the context manager protocol for automatic cleanup:

```python
from par_term_emu_core_rust import PtyTerminal

# Automatically kills process when exiting the context
with PtyTerminal(80, 24) as term:
    term.spawn_shell()
    term.write_str("echo 'Hello World'\n")
    # Process is automatically killed when exiting the 'with' block
```

**Benefits**:
- Guaranteed process cleanup even if exceptions occur
- No resource leaks from zombie processes
- Cleaner, more Pythonic code

## Security Checklist

Before deploying PTY functionality:

- [ ] Commands use args array format, not string concatenation
- [ ] All user input is validated and sanitized
- [ ] Sensitive environment variables are removed or overridden
- [ ] Shell is explicitly specified and validated
- [ ] Process timeouts are implemented
- [ ] Resource limits are enforced
- [ ] Application runs as non-root user
- [ ] Security events are logged
- [ ] Cleanup (context managers or explicit kill()) is guaranteed
- [ ] Terminal dimensions are validated
- [ ] Code has been reviewed for injection vulnerabilities
- [ ] Input validation includes escape sequence filtering

## Streaming Server Security (Network Attack Surface)

The standalone `par-term-streamer` binary exposes an interactive shell over
WebSocket. This section covers the network security model and mitigations.

### Threat Model

Exposing a PTY (arbitrary shell) over WebSocket is inherently high-risk. A
connected client can execute arbitrary commands as the user running the server.
**Only run the streamer on trusted networks or behind proper authentication.**

### Python Wheel Dependency Surface (ARC-003)

Every Python wheel is built with the `streaming` feature (the `features` list
in `pyproject.toml`'s `[tool.maturin]` section), so the streaming server's
dependency tree (tokio, axum, rustls, bcrypt, and the digest-auth hash crates)
is compiled into every wheel, including installs that never open a socket.
This is the accepted posture, not an oversight:

- One wheel set per platform and Python version serves all consumers.
  Splitting the digest-auth crypto deps behind an `auth` feature was evaluated
  and rejected for now: it would multiply the release wheel matrix (five
  platforms x three Python versions) for a server the Python API never starts
  — the streamer is a separate binary; linking `streaming` into a wheel only
  compiles the code and deps, it does not open sockets.
- The linked surface is reviewed on demand and at cut time: `make audit-deps`
  runs `cargo-deny` (advisories, sources, bans) plus the frontend (`bun
  audit`) and Python (`pip-audit`) audits, and is a prerequisite of `make
  release-check`, so a release cannot be cut with the advisory gate red.
  The weekly `deps-audit.yml` cron has not fired since 2026-11-09 — both
  weekly cron workflows on this repo report `active` with valid cron
  expressions while the daily fuzz schedule kept firing, so the cause sits
  outside this repository (investigated 2026-12-04); until scheduling is
  fixed GitHub-side, the gate runs at every release cut and on demand. A
  CVE in any linked crate surfaces in `make audit-deps` and is remediated
  on the normal dependency-bump train.

### Authentication

- **API Key** (`--api-key` / `PAR_TERM_API_KEY`): WebSocket connections must
  include the key via the `Authorization: Bearer <key>` or `X-API-Key`
  header, or the `?api_key=` URL param (the latter is disabled by default —
  `--allow-api-key-in-query` logs the key in proxy/browser history, and the
  server warns at startup when it is enabled). **Bundled web frontend
  residual (SEC-004):** the browser WebSocket API cannot set request
  headers, so the bundled frontend (`web-terminal-frontend/app/page.tsx`)
  authenticates only by adding `?api_key=` (taken from its page URL, or
  from a URL pasted or typed into its URL box) to the WebSocket URL when it
  dials. The box never holds the key, the page stores and logs it nowhere,
  and a key is sent only to the scheme and host it arrived with. Using it against an `--api-key` server therefore requires
  `--allow-api-key-in-query`, and the key then sits in the browser history
  (page URL) and in any proxy or access log that records request URLs.
  Prefer HTTP Basic Auth (`--http-user`) for browser access (the page login
  also issues a cookie for the WebSocket, because WebKit sends no header
  there), use the API key for programmatic clients that
  can send `Authorization`/`X-API-Key`, keep TLS on, and rotate a key that
  has been used in a URL. The key and password
  arguments declare `hide_env_values`, so values supplied through
  `PAR_TERM_API_KEY`, `PAR_TERM_HTTP_PASSWORD`, and
  `PAR_TERM_HTTP_PASSWORD_HASH` are never echoed by `--help`. Supply the
  key via `--api-key-file <path>` / `PAR_TERM_API_KEY_FILE` (first line,
  trimmed; loose file permissions warn) to keep it out of `ps` output and
  shell history entirely.
- **HTTP Basic Auth** (`--http-user` / `--http-password[-hash|-file]`):
  htpasswd-format hashes verified via maintained RustCrypto crates (bcrypt,
  `$apr1$`, `$1$` MD5-crypt, `{SHA}`). See `src/streaming/auth_hash.rs`.
  With `--enable-http`, a page load that passed Basic Auth also receives a
  session cookie for the `/ws` upgrade, because WebKit sends no
  `Authorization` header on a WebSocket (RC-031). The token is 256 bits from
  the OS generator, held in memory only, and accepted only from the page's
  own origin (`Origin` host and port equal to `Host`; `https` on a TLS
  listener). **Basic Auth has no logout: a cookie stays valid until it
  expires (12 hours) or the server restarts**, or until 256 newer page logins
  evict it. Changing the password takes effect on restart, which also ends
  every cookie. An open WebSocket is not closed by expiry or eviction. Behind
  a TLS-terminating proxy the cookie lacks `Secure`, and a proxy that rewrites
  `Host` cannot use it. See `src/streaming/server/page_session.rs`.
  A legacy `{SHA}` (unsalted SHA-1) or `$1$`/`$apr1$` (MD5-crypt) hash is
  refused at startup by default (SEC-003); `--allow-legacy-hash`
  (`PAR_TERM_ALLOW_LEGACY_HASH`) accepts it with a startup warning for
  deployments that cannot regenerate yet. A cleartext password logs a
  startup warning; prefer a bcrypt hash from `htpasswd -nB <user>`.
  `--require-bcrypt` (`PAR_TERM_REQUIRE_BCRYPT`) refuses to start unless the
  credential is a bcrypt hash, rejecting cleartext too.
- **Library-path legacy-hash gate** (`StreamingConfig.allow_legacy_password_hashes`,
  SEC-002): the streaming server rejects HTTP Basic Auth credentials checked
  against a legacy `{SHA}` / `$1$` / `$apr1$` hash by default, matching the
  standalone streamer's startup refusal — an embedder's server no longer
  accepts weak legacy hashes without an explicit opt-in. bcrypt hashes and
  cleartext passwords are unaffected. With the flag set to `true`, legacy
  hashes verify but the first use logs a loud deprecation warning naming the
  removal plan: support ends two minor releases after the default refusal
  landed (refusal ships in 0.89.0; removal targeted for 0.91.0). The Python
  `StreamingConfig` exposes the same kwarg/property; Rust embedders wanting
  the pre-0.89 behavior call `verify_htpasswd_hash` (or
  `HttpBasicAuthConfig::verify_with_policy(.., true)`) directly.
- **Default**: auth is **disabled**. The binary binds to `127.0.0.1` by
  default; a non-loopback bind with no authentication **refuses to start**
  (SEC-002) unless `--allow-unauthenticated`
  (`PAR_TERM_ALLOW_UNAUTHENTICATED`) acknowledges that anyone who can reach
  the port gets an interactive shell.
- **Input is fail-closed too (audit finding SEC-001, breaking default
  change)**: new clients connect **read-only** by default.
  `StreamingConfig::default().default_read_only` is now `true`, the Python
  `StreamingConfig()` constructor matches, and `par-term-streamer` requires
  the new `--read-write` flag before any client can type. With defaults, a
  no-auth loopback server is watch-only: local users can observe the PTYs
  but cannot inject keystrokes into them. Interactive deployments opt in
  with `--read-write` (binary) or `default_read_only = false` (library /
  Python) — on shared hosts pair `--read-write` with `--api-key` or HTTP
  Basic Auth.

### Transport Security (TLS)

- TLS via `--tls-cert` / `--tls-key` (or `--tls-pem`). Uses `rustls` with
  `rustls-pki-types` for PEM loading (replacing the unmaintained
  `rustls-pemfile` crate, RUSTSEC-2025-0134). Certificate verification is
  never disabled.
- A non-loopback bind with authentication configured but TLS off **refuses
  to start** (SEC-001): the API key / Basic Auth password would cross the
  network in cleartext on every request. `--allow-cleartext-auth`
  (`PAR_TERM_ALLOW_CLEARTEXT_AUTH`) acknowledges the risk. Loopback binds
  are exempt.
- Private key files are rejected on Unix when group or other can read them
  (owner-only `0600`/`0400` required, SEC-006).

### WebSocket Origin Validation (CSRF Defense, SEC-005)

- `--allowed-origins` / `PAR_TERM_ALLOWED_ORIGINS` controls which browser
  origins can connect. By default, non-browser clients and loopback origins
  are allowed; remote browser origins are rejected (HTTP 403).
- Entries are normalised before comparison, and one that is not a
  `scheme://host[:port]` origin is warned about at startup. `*` matches no
  origin: with `--enable-http` it is refused, without it the server warns.
- The loopback `Host` guard (HTTP/1.1 and HTTP/2) also serves static files to
  the hosts of listed origins. Without authentication, `/sessions` still refuses
  them.
- A `tower-http` `CorsLayer` mirrors the policy on HTTP routes (without an
  allowlist, only loopback origins get `Access-Control-Allow-Origin`).
- The `/sessions` HTTP endpoint applies the same origin check and rejects
  disallowed browser origins with HTTP 403.

### Response Headers (SEC-010, ENH-059)

Every HTTP-app response carries `X-Frame-Options: DENY` and a full
`Content-Security-Policy` (`CONTENT_SECURITY_POLICY`,
`src/streaming/server/http.rs`):

```text
default-src 'self';
script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval';
style-src 'self' 'unsafe-inline';
font-src 'self' data:;
img-src 'self' data: blob: https://github.com;
connect-src 'self' ws: wss: blob:;
object-src 'none'; base-uri 'self'; form-action 'self';
frame-ancestors 'none'
```

The sources are exactly what the shipped `web_term/` export loads: the
frontend's self-hosted fonts (`font-src` allows only `'self'` and `data:` —
no third-party font CDN), xterm's runtime `<style>` elements and React's
SSR `style=` attributes (`'unsafe-inline'` styles), the image addon's WASM
decoder (`'wasm-unsafe-eval'`) and blob-URL images, the GLTF loader's
`blob:` texture fetches (`connect-src`), and any `ws:`/`wss:` endpoint
(the UI accepts a user-typed server URL). The `https://github.com`
`img-src` entry records the footer navigation links the export pins:
anchors are navigations CSP does not govern, but the guard requires every
origin the export references to appear in the constant. The constant above
is the baseline served for non-HTML responses. Each complete HTML document
response (SEC-004) instead gets a fresh 256-bit nonce: `script-src` swaps
`'unsafe-inline'` for `'nonce-<value>'` and every `<script>` open tag in the
body is rewritten to carry `nonce="<value>"` at serve time (script bodies are
skipped, `style-src` keeps `'unsafe-inline'`). Such responses are sent
`Cache-Control: no-store` and without validators, since body and policy are
per response. The shipped export has no inline event handlers, so a
nonce-only `script-src` does not break hydration. HTML larger than 8 MiB, or
without a known length, is served unmodified under the baseline. A
frontend change that loads a new external origin must extend
`CONTENT_SECURITY_POLICY` in the same change —
`csp_allows_every_external_origin_the_shipped_frontend_loads` fails
until it does.

**Example:**
```bash
# Only allow a specific remote browser origin to open a WebSocket connection
par-term-streamer --enable-http --allowed-origins https://app.example.com

# Multiple origins: repeat the flag, use a comma-separated value, or set
# PAR_TERM_ALLOWED_ORIGINS (comma-separated)
par-term-streamer --enable-http --allowed-origins https://app.example.com,https://staging.example.com
```

### Input Safety

- Client input is rate-limited per connection (audit finding SEC-003).
  `par-term-streamer --input-rate-limit` and the library
  `StreamingConfig.input_rate_limit_bytes_per_sec` both default to
  1048576 bytes/s (1 MiB/s; `0` = unlimited), well above human typing and
  normal pastes while bounding runaway clients.
- Read-only clients are enforced before PTY writes.
- `PtyTerminal.paste`, the C `ptec_terminal_encode_paste`, `par-mux attach`,
  par-mux `agent-prompt` and par-mux file uploads remove every bracketed paste end marker (`ESC[201~` and its
  U+009B form) from text they frame as a paste.
- The web frontend sends every paste as `PasteInput`, so the server removes
  the characters that could end a bracketed paste early. It never draws typed
  text itself, so a password stays hidden when the tty does not echo, and
  another viewer's selection is not written to your clipboard.
- `par-mux plugin install` copies only regular files that stay inside the
  source directory, at most 10,000 entries and 256 MiB.
- `PTY_SPAWN` log lines redact the whole value of a secret-named assignment,
  including quoted values that contain spaces or substitutions.
- Terminal-size updates are validated server-side.
- File transfers are capped in memory (`DEFAULT_MAX_TRANSFER_SIZE`), and the
  library writes no files. A transfer's `filename` is chosen by program
  output, so a host must not use it as a path. Finished transfers the host has
  not taken are bounded too: the newest 32 are kept, and older ones only while
  there are at most 2048 and they total at most 16 MiB.
- On the WebSocket-only listeners (without `enable_http`), half-open
  connections cannot lock out viewers: at most `max_clients` handshakes may
  be pending, and the oldest is dropped. The `enable_http` server does not
  apply this limit.
- The `par-mux` daemon and `par-term-streamer` log where a panic happened
  and withhold its message, which can carry pane content.
- Terminal state that program output can grow is bounded: 32 combining
  marks per cell, the OSC 8 link table, user variables, pending
  notifications, named progress bars, the event queue (by bytes), an
  unfinished synchronized update (2 MiB or one second), the window title
  stack (10 titles), each screen's Kitty keyboard stack (4096 entries), the
  evaluated badge and the command text of shell integration zones (4096 bytes
  each).
- Cursor movement after a Kitty placement stops after 1024 line feeds, so one
  placement with huge row counts cannot stall the parser.
- OSC data is capped (`DEFAULT_MAX_OSC_DATA_LENGTH`, configurable via
  `Terminal::set_max_osc_data_length` — QA-012).
- zlib decompression is capped on both paths: streaming frames at 9 MiB for a
  client frame (protects the server) and 64 MiB for a server frame a client
  decodes (wire frames only), and the Kitty graphics
  APC path by `MAX_KITTY_PAYLOAD_BYTES` / `MAX_KITTY_DECOMPRESSED_BYTES`
  / `MAX_KITTY_APC_BYTES` (SEC-116) — a small compressed payload that
  inflates past its geometry-derived limit errors during inflation,
  and the APC accumulator itself is bounded.
- The current values of every size cap live in the
  [Resource Limits Reference](#resource-limits-reference) table, generated
  from the code — prose numbers here would drift.
- Inbound WebSocket frames and messages are capped (`WS_MAX_MESSAGE_SIZE` /
  `WS_MAX_FRAME_SIZE` on the `WebSocketConfig`, values in the
  [Resource Limits Reference](#resource-limits-reference)). This bounds
  per-connection memory from one oversized frame independently of the
  protobuf-level caps above.

### Diagnostic Logging

`par-term-streamer` prints core diagnostics to stdout whether or not
`DEBUG_LEVEL` is set: its `tracing` subscriber bridges the core's `log`
records (target `par_term_emu_core_rust`, `crates/par-term-emu-core/src/debug.rs`).

- **Default:** Info and above, including `PTY_SPAWN` command lines and the
  hex of the terminal's replies to device queries.
- **`--verbose`:** every Debug record as well, including per-sequence
  `CSI`/`OSC`/`ESC` dispatch. `OSC` records carry the sequence's full
  parameters, so OSC 52 clipboard payloads and OSC 1337 user variables
  written by programs in the session appear in the output.

Client keystrokes are not logged as `PTY_WRITE`: client input reaches the
PTY through the session's input queue and the raw PTY writer, not
`PtySession::write`. Only `--macro-file` playback writes through it. Treat
captured `--verbose` output as private as the terminal session itself.
The `DEBUG_LEVEL` file sink behaves as described under
[Debug Logging](#debug-logging).

### See Also

- [STREAMING.md](STREAMING.md#security-considerations) — detailed security
  considerations for the streaming protocol.
- Dependency advisories are gated by `make audit-deps` (cargo deny,
  `bun audit`, `pip-audit`); accepted advisories and the reasons they are
  tolerated are listed in `deny.toml`.

## Multiplexer Daemon Security (par-mux, Local Attack Surface)

The `par-mux` daemon owns PTYs running as the invoking user and serves the
tmux control-mode protocol over a local socket. This section describes the
daemon's security posture: socket ownership hardening, a per-line control
budget, per-value hook caps, the host probe, and pane respawn. The
budgets' current values live in the
[Resource Limits Reference](#resource-limits-reference) table. Every
statement is verified against
`crates/par-mux/src/mux/ipc.rs`, `crates/par-mux/src/mux/server/`, `crates/par-mux/src/mux/hooks/`,
`crates/par-mux/src/mux/agent/host_probe.rs`, `crates/par-mux/src/mux/persist.rs`, and `crates/par-mux/src/mux/agent/win_resume.rs`.

### Threat Model

The daemon's power is the same as tmux's: any process that can connect to
the control socket can create and kill panes, send keystrokes to them
(arbitrary command execution as the daemon's user), and read every pane's
full content via `capture-pane`. There is no per-connection authentication
on the control protocol, and none is claimed. This is the same
single-boundary model tmux control mode has: **any connection the socket
accepts is trusted completely.** The boundary itself, however, is layered
rather than a single file mode: the default socket sits in a per-user
directory whose owner and mode are verified before bind and connect, the
socket file is owner-only, and an accepted connection is refused unless
the peer runs as the daemon's user (see [Socket
Permissions](#socket-permissions)).

The optional [pane endpoints](MUX.md#pane-endpoints-opt-in) guard against accidental control through the hook socket. They do not isolate code running as the daemon user.

### Socket Permissions

- **Unix:** the default path lives under `$XDG_RUNTIME_DIR` (per-user by
  definition) or, when unset, in a **per-UID `0700` directory**
  (`<tmp>/par-mux-<uid>/`) — tmux's `/tmp/tmux-<uid>` defense against the
  world-writable temp dir. Before binding *or* connecting, a fallback-path
  directory is verified to be a directory, owned by the current UID, and
  granting nothing to group or other; anything else fails closed with
  `PermissionDenied` rather than use a directory another user controls.
  The socket file itself is created with mode `0600` (owner only). A
  second daemon on a path a live server owns is refused (`AddrInUse`);
  stale remnants are reclaimed. Finally, both directions of the connection
  verify identity: `accept` refuses any connection whose peer does not run
  as the daemon's user, and the client (`connect_local_stream`, every
  connect path) refuses a server whose effective UID differs from its own
  (the socket's credentials carry the peer's effective UID) — fail closed
  with `PermissionDenied` rather than send keystrokes and clipboard to a
  socket another user bound. Explicit `--socket` paths are not
  directory-guarded — whoever named the path chose its location — but the
  client-side peer check still applies to them.
- **Windows:** named pipes are reachable by other users on the machine
  unless restricted, so the pipe is created with an owner-only security
  descriptor (system and creating user only, nothing for anyone else), and
  a marker file is written at the socket path. The DACL governs who may
  connect to a pipe this daemon created — it says nothing about who
  created the pipe a *client* connects to, since pipe names share one
  machine-wide namespace. The client therefore verifies the server too
  (`connect_local_stream`, every connect path): the pipe handle names the
  server process, its token's user SID must equal the client's own, and
  any lookup that fails along the way (server exited, access denied) is
  refused with `PermissionDenied` — fail closed, mirroring the Unix euid
  check, rather than send keystrokes and clipboard to a pipe another
  user's process is serving.

Pre-0.52 daemons serve the old default path (directly under the temp
dir); clients probe it before spawning a replacement so an upgrade never
strands a live daemon behind a parallel one. The probe is gated twice on
Unix: it only runs when `XDG_RUNTIME_DIR` is unset (pre-0.52 clients
preferred that directory when set, so under XDG the legacy name was never
this user's default), and the legacy file must be a socket the current
user owns — `lstat`, no symlink following — before it is connected to.
The connect's euid verification then covers whatever answers.

### Control-Connection Resource Bounds

These bounds apply after the local transport's same-user checks. They
limit resource use, not what an authorized peer can do:

- **Per-line byte budget (`MAX_CONTROL_LINE_BYTES`):** the client
  read loop accumulates a line until its newline; without a budget a
  client streaming an unterminated line grows the daemon's memory until
  the socket closes. The budget is checked on every chunk read, so a line
  — complete or unterminated — exceeding it is answered with one `%error`
  block ("line exceeds 1 MiB budget, closing connection") and the
  connection is closed without waiting for a newline. The 1 MiB limit
  includes the newline when present. Pane endpoints use the same line
  reader but retain their hook-only error response.
- **Opt-in aggregate reader admission:** a positive `[daemon]`
  `max-active-readers` value sets `N` slots shared across full-control and
  pane endpoint readers at startup. At capacity, new
  connections close before a reader starts, without a protocol reply or
  eviction of an existing reader. Idle clients and observers also hold a
  slot. Successful line buffers total at most `N × 1,048,576` bytes of
  input. Line accumulation itself can briefly hold the one additional byte
  used to detect oversize input, so the exact upper bound on the sum of
  line-buffer lengths is `N × 1,048,577` bytes. This does not bound socket or
  buffered-reader read-ahead, parsed data, output queues, allocator
  capacity, thread stacks, or process RSS. The daemon does not enable an
  aggregate reader limit by default.
- **Client-side per-line budget (`MAX_REPLY_LINE_BYTES`, ENH-058):** the
  par-mux client reader (`crates/par-mux/src/mux/client.rs`) reuses the
  daemon's bounded-line helper with its own 4 MiB budget. A healthy
  daemon's longest line is a `show-buffer` body under the daemon's own 1
  MiB input budget (a `%output` line is at most ~64 KiB), so it never
  trips on a healthy daemon; a broken daemon streaming an unterminated
  line gets the connection closed, and a pending command reports
  "server closed the connection" (`ConnectionAborted`) instead of the
  client process growing without bound.
- **Per-client broadcast queue (`CLIENT_QUEUE_BYTES`):** a `%output`
  line carries one PTY read (up to 16 KiB raw, roughly doubled by escape
  encoding), so a client that stops draining pins a known amount — the
  8 MiB byte budget — before it is evicted and disconnected, and the
  disconnect frees the queue. The budget is counted in bytes, not lines:
  a line cap pinned an amount that swung with the line size (~160 KiB
  for short PTY fragments, ~128 MiB for full-size lines, at the same
  4096-line count), and the fragment shape evicted a modestly lagging
  observer mid-flood.
- **Client-side notification queue (`CLIENT_NOTIFICATION_QUEUE_BYTES`,
  SEC-012):** the client library's queue behind
  `MuxClient::notifications` — parsed notifications read off the socket
  but not yet taken by the consumer — is byte-budgeted at the same 8 MiB
  as the daemon's per-client broadcast queue, with an item backstop
  (`CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS`, derived as budget/16 like the
  daemon's own queue, binding only if the byte ledger undercounts). Past either cap the
  reader stops forwarding and closes the connection: the consumer sees
  `Disconnected`/`ConnectionAborted`, rides the documented
  reconnect-and-requery heal, and the queue is freed. A silent drop is
  never the policy — notifications are a pane's byte stream, where a
  dropped `%output` chunk corrupts the pane without any signal. The
  daemon never sees this queue (the client reader drains the socket
  whatever the consumer does), so the daemon-side eviction rule cannot
  bound it; this bound does. The queued bytes are accounted from each
  notification's heap payload capacity plus its fixed size, so the bound
  covers real memory, not a proxy.

### Debug Logging

The daemon logs to two independent sinks (`crates/par-term-emu-core/src/debug.rs`):

- **stderr, always.** `par-mux` installs a stderr logger for the core's
  `log` records at Info and above, whether or not `DEBUG_LEVEL` is set.
  It prints an Error record for every rejected or unparseable control
  line (the summary described below), one for every non-UTF-8 line (its
  length only), and Info records such as `PTY_SPAWN`, which carries a
  pane's full command line (`$SHELL -c <command>`). Debug records,
  including the per-command summary and `PTY_WRITE`, are below its
  threshold. The output goes wherever the daemon's stderr goes: a
  foreground `par-mux` prints it, `par-mux --restart` on Unix detaches
  with stdio on `/dev/null`, and a client that auto-spawns the daemon
  discards its stderr.
- **The debug file, only when `DEBUG_LEVEL` is set.** It records control
  commands at two levels:
  - **`DEBUG_LEVEL>=1`:** a summary of every rejected or unparseable
    control line.
  - **`DEBUG_LEVEL>=3`:** a summary of every control command.

`send-keys` and `set-buffer` carry typed input and clipboard content, so
the control-command summary logs them as the command name, a leading `-t`
target, and the byte count, never their payload. This applies whether or
not the line parses. Every other command is logged as its first 120 bytes
plus its total size, except that `set-environment` and `new-session -e`
lines keep their variable names and replace every value with
`[redacted]` (SEC-006), in the level-3 file and in the stderr rejection
record alike; a malformed `-e` word (no `=`) is reported by length only.
`PTY_SPAWN` records log the command and its arguments, never the pane's
environment values (dropped variables are listed by name only).

The command summary is not the only record of input. **At
`DEBUG_LEVEL>=3`, every byte written to a pane's PTY is logged as hex**
(`PTY_WRITE`, `crates/par-term-emu-core/src/pty_session/io.rs`), so input delivered by `send-keys` or
`paste-buffer` still appears there. Level 1 records neither. Use level 1
or 2 on a daemon that receives passwords or secrets.

The log is `<temp>/par_term_emu_core_rust_debug_rust_<pid>.log`, created
with mode `0600` and `O_NOFOLLOW` (`crates/par-term-emu-core/src/debug.rs`). It still records
command names, targets, environment variable names, and (at level 3)
PTY input bytes, so review it before attaching it to a bug report.

### On-Disk State

The state file (`<state_dir>/par-mux/<socket-stem>.state.json`) contains
everything needed to rebuild the session tree: each pane's screen and full
scrollback content, the paste buffer, agent session identity (agent
label, session id/transcript path, and the hook-reported resume argv),
**and each session's environment** — the variables set through
`set-environment`/`new-session -e`, which the session's panes spawn with
and which can hold secrets (an `SSH_AUTH_SOCK` pointing at a live agent
socket, an API token attached to a session). Treat the file as private
as the terminal sessions it came from:

- Written owner-only **from creation** on Unix (mode `0600` set at open,
  not chmod-after, so no umask-readable window exists), through an atomic
  tmp-file + fsync + rename. On Windows the file inherits the owner-only
  ACL of the user-profile state directory.
- Unix startup removes group and other mode bits from the existing
  daemon-owned `par-mux/` state directory. It does not change the state
  base or recursively change existing descendants.
- A corrupt or unknown-version state file is **quarantined** — renamed
  aside with a timestamp suffix rather than deleted or overwritten — so
  startup never blocks on unreadable state and the evidence survives.
- Scrape-pattern override files (`<state_dir>/par-mux/agent-patterns/*.toml`)
  are read from the same owner-only directory; one that fails to parse or
  validate falls back to the bundled patterns with a warning.

### Hook Reports

A pane's process can report agent state over the socket (one JSON line,
one JSON reply). Validation is bounded and ordered:

- The report must parse as JSON and carry a well-formed `pane_id`, a
  non-empty `agent` label, and an integer `seq`.
- After trimming, the agent label may not contain whitespace, control
  characters, or disallowed invisible characters, or start with an ID
  sigil. The label appears in the `%agent-state-changed` and roster
  lines. The `source` tag may not contain control characters.
- Every free-text value — label, source, session id/path, blocked reason,
  `session_start_source`, and the JSON-encoded `session_resume_argv` — is
  capped at **4 KiB**: these values persist into pane metadata and the
  on-disk state file, and the label also rides broadcast lines, so
  without a cap each field could pin up to the full line budget per pane.
- `state` must be one of the fixed set (`working`, `blocked`, `done`, `idle`);
  `unknown` is the absence of a claim and is never written or broadcast.
- `session_resume_argv` must be an array of non-empty strings (its
  JSON-encoded form is under the same 4 KiB cap).
- Reports at or below the pane's last accepted `seq` from the same source
  are dropped — no write, no broadcast. Freshness is tracked per source
  because the hook families stamp different clocks (`time.time_ns()` vs
  `Date.now()*1000`).
- **All validation happens before the tree lock is taken:** a rejected
  report writes nothing — not even the sequence stamp — so it cannot
  poison the pane's ordering.

A hook can claim **any** pane id, not just its own; that is same-user
trust (the socket accepted the connection and verified the peer's euid),
a recorded design decision, not an oversight.

### Agent Telemetry and Host Probe

`pane.report_agent_telemetry` lets a pane's hook attach display-only
telemetry (model, effort, context and rate-limit percents) to its agent
claim. Validation is bounded like the other hook reports: strings are
length-capped (`model` 128 characters, `effort` 32) and free of control
characters, and percents must be 0-100. A sample dated in the future is
rejected with an error. A sample older than 55 minutes, older than the
stored sample, at or below the last accepted `seq`, or reported for an
agent that is not the pane's current label is dropped silently.
Telemetry is never persisted and clears with the claim.

The host probe is a daemon thread that measures each rostered pane's
working directory every 30 s: disk-free percent and git branch and dirty
state. That directory can be one a cloned repository or pane output
controls, so the probe:

- probes only the pane child's kernel-reported cwd, never an OSC 7 value,
  and skips a pane whose cwd cannot be read
- runs every git command with `core.fsmonitor=false`,
  `core.hooksPath=/dev/null`, `safe.bareRepository=explicit`,
  `protocol.ext.allow=never`, `--no-optional-locks`,
  `GIT_OPTIONAL_LOCKS=0` and `GIT_TERMINAL_PROMPT=0`, with
  `GIT_DIR`/`GIT_WORK_TREE` cleared, so no repo-configured hook, filter or
  transport executes
- checks dirty state with `diff-index --cached` (index against HEAD),
  which runs no clean filter; unstaged-only edits to tracked files
  therefore do not read as dirty
- serves a branch name only when it is at most `MAX_GIT_BRANCH_LEN` (128)
  bytes and free of control characters
- bounds every step, so a wedged filesystem or a hanging repository cannot
  stall the daemon (`crates/par-mux/src/mux/agent/host_probe.rs`):
  - Each pane's probe runs on a detached worker that the sweep waits for
    at most 6 s. Its git runs must finish 500 ms before that wait ends,
    and each git run is also capped at 5 s. A git child still running at
    its deadline is killed and reaped on a detached thread.
  - git stdout is read on its own thread as it arrives and capped per
    command: 0 bytes for `diff-index` (only the exit status matters),
    1 byte for `ls-files` (only emptiness matters), and 130 bytes for
    `symbolic-ref` (just past the branch cap). The read end closes at the
    cap, so a chatty child fails its next write instead of blocking on a
    full pipe.
  - A pane whose probe outruns its budget is skipped until its cwd
    changes. A whole sweep stops after 10 s, and stops starting probes
    while 4 probe threads are still outstanding, so a wedged mount leaks a
    bounded number of threads.
  - The shutdown flag is checked before each pane and during every git
    wait, and daemon shutdown waits at most 1 s for the probe thread
    before detaching it.

### Pane Respawn

`respawn-pane -t %N [-k] [-c dir] [--] [command]` runs a new process in an
existing pane, so any client of the control socket can replace a pane's
program. That is the same same-user power `split-window` and `send-keys`
already grant: the command runs through the default shell like every
other spawn (`$SHELL -c`, or `%COMSPEC% /C` on Windows), behind the
socket's peer-UID check. A running pane refuses to respawn without `-k`.

- Only leading flags are parsed (`-t`, `-c`, `-k`, up to the first
  non-flag token or `--`), and the command is taken verbatim from there,
  so a `-k` or `-c` inside the command (`sh -c '…'`, `sort -k 1`) is never
  read as a flag.
- After a pane's child is reaped, the pane no longer holds its PID
  (`child_pid()` returns `None`), so a later `kill-pane`,
  `respawn-pane -k`, or resize cannot signal a recycled PID.
- The default start directory uses the pane's OSC 7 directory only when
  its host is this machine and it names an existing local directory, then
  the live child's kernel-reported cwd, then the pane factory's default,
  then `$HOME`. A remote host's OSC 7 (an SSH session) never picks the
  directory, and the daemon's own working directory is never used.

### Spawn Quoting on Restore

Restored agent panes respawn the stored/table resume argv, and the
transport is chosen by platform:

- **Unix:** respawn goes through `sh -c`, so the argv crosses from a
  validated structure into a string a shell re-parses. `render_argv`
  single-quotes every argument unconditionally (embedded single quotes
  escaped POSIX-style as `'\''`), so a stored argv element cannot break
  out of its quoting.
- **Windows:** `argv[0]` is resolved against the daemon's `PATH`. A PE
  image (`.exe`/`.com`) is spawned directly — every argument arrives
  verbatim, no shell involved. Anything else (`.cmd`/`.bat` shims — the
  shape npm-distributed agent CLIs take on Windows — and unresolved
  names) is spawned through a self-deleting bridge batch file the daemon
  fully controls, run under `%COMSPEC% /d /c` (`/d` skips AutoRun
  registry hooks) with every argument double-quoted. Residuals, recorded
  rather than hidden: `%VAR%` expansion and embedded double quotes cannot
  be represented on a cmd command line, so the bridge passes them through
  live — bounded by the same-user socket trust, as before.

The argv's provenance is the same-user hook report or the table compiled
into the binary — a hostile value requires already having the user's
privileges.

### Attach Modes

`par-mux attach` has two modes, and they trust pane output differently.

- **Render mode (the default)** feeds pane output into a per-pane core
  emulator inside the client and paints only the resulting cells:
  characters, colors and attributes, the cursor position, and a cursor
  shape mapped from the pane's tracked style. It relays two things from a
  pane: the focused pane's OSC 52 clipboard writes and its OSC 8 links.
  Set `pane-clipboard = false` or `pane-hyperlinks = false` under
  `[client]` to stop either one; neither setting affects passthrough mode.
  No other pane escape sequence reaches the host terminal. The mirror emulator's query replies and bells
  are discarded (SEC-207), because the daemon's PTY session already
  answers the pane.
- **Passthrough mode (`--mode passthrough`)** forwards the pane's bytes
  to the host terminal. The host terminal is the pane's emulator, so
  whatever runs in the pane gets the host's escape-sequence capability:
  OSC 52 clipboard writes, OSC 8 hyperlinks, window-title changes, and
  the queries the daemon does not answer, whose replies the host types
  back into the pane's input. This is by design, matching tmux's attach
  model. Queries the daemon answers never reach the host (see
  [MUX.md](MUX.md#passthrough-output)); this prevents a second reply and
  is not a security filter. Only the client's own status row is sanitized
  (SEC-209). `control-pane` and `observe-pane` streams shown on a terminal
  drop the same queries.

Use render mode when a pane displays untrusted output, such as a remote
host, a downloaded file, or a log you did not write.

### See Also

- [MUX.md](MUX.md) — the daemon's operational reference (paths, protocol,
  persistence); its [Socket and State
  Paths](MUX.md#socket-and-state-paths) section holds the path table
  these guarantees attach to.
- [ARCHITECTURE.md](ARCHITECTURE.md) — the mux subsystem's place in the
  crate.

## Release Authenticity (Detached Signatures)

Every update path (`self_update.rs` for `par-term-streamer` and `par-mux`, the streamer's `--download-frontend`, `install.sh`, `install.ps1`) verifies integrity against a SHA-256 sidecar published in the same release. That sidecar shares the release channel with the artifact, so it cannot vouch against a compromised channel that ships a matching malicious pair. Authenticity therefore rests on a detached [minisign](https://jedisct1.github.io/minisign/) signature (`<asset>.minisig`) made at cut time for every artifact the update paths consume.

- **Pinned key**: minisign key ID `7D5A457F1AB85B55`, embedded in `crates/par-term-emu-core/src/self_update.rs` (`RELEASE_PUBLIC_KEY`), `install.sh`, and `install.ps1`. The signing key material lives as the passwordless `MINISIGN_SECRET_KEY` secret on the approval-gated `release` GitHub environment (required reviewer: the owner; both this repo and par-term share the keypair); the owner's encrypted original stays offline on their machine.
- **Order**: SHA-256 integrity first, then signature authenticity, both before anything is staged, extracted, or installed.
- **Bad signature is a hard failure.** A `.minisig` that is present but does not verify against the pinned key aborts the update and leaves the installed binary unchanged.
- **Missing sidecar is a hard failure everywhere.** `verify_release_signature` (`self_update.rs`, serving `par-term-streamer` and `par-mux` self-updates), the streamer's `--download-frontend`, and the first-run installers (`install.sh` / `install.ps1`) all refuse a release that publishes no `.minisig` at all: releases predating the first signed release are unreachable from those paths by design, and a stripped sidecar is treated as a downgrade attempt. The installers additionally refuse when a sidecar is published but the local `minisign` CLI is missing, since authenticity cannot be proven without it.
- **Signing**: CI signs at the cut (deployment.yml's `Sign release assets with minisign` step and par-term's `release.yml`, both gated on the `release` environment); `scripts/sign-release.sh` remains the manual fallback and `scripts/check-release-signatures.sh` verifies a cut's assets.
- **Signing locally**: `MINISIGN_SECRET_KEY=<keyfile> scripts/sign-release.sh <artifact>...` writes `<artifact>.minisig` and re-verifies each against the pinned key.
- **Not covered**: theft of the offline private key.

## Resource Limits Reference

Every security-relevant size constant in the crate — the bounds this
document reasons about — is generated below directly from the code, so the
table cannot drift from reality unnoticed. Each entry carries a `/// cap:`
doc comment at its declaration (see `scripts/gen_caps_table.py`); regenerate
with `make caps-table` and gate with `make caps-table-check` (part of
`checkall`). Semantics — what happens when a cap is hit — stay in the prose
sections; the numbers live here.

<!-- caps-table:start -->

| Constant | Value | Location | Bounds |
|----------|-------|----------|--------|
| `MAX_FOREGROUND_NAME_LEN` | 128 | `crates/par-mux/src/mux/agent/foreground.rs:72` | Bytes of a pane's foreground command name served by pane-info. |
| `MAX_GIT_BRANCH_LEN` | 128 | `crates/par-mux/src/mux/agent/host_probe.rs:172` | Bytes of git branch name the host probe serves for one pane cwd. |
| `MAX_PROJECT_LEN` | 128 | `crates/par-mux/src/mux/agent/host_probe.rs:287` | Bytes of project name the host probe serves for one pane cwd. |
| `MAX_PLUGIN_BYTES` | 256 MiB | `crates/par-mux/src/mux/agent/plugins.rs:731` | Bytes one plugin install copies into the state dir. |
| `MAX_PLUGIN_ENTRIES` | 10,000 | `crates/par-mux/src/mux/agent/plugins.rs:733` | Files and directories one plugin install copies. |
| `MAX_GRAPHICS_REPLY` | 512 | `crates/par-mux/src/mux/attach/input.rs:2029` | Bytes of an unfinished kitty graphics reply held back from the pane. |
| `MAX_HOST_OSC` | 4,096 | `crates/par-mux/src/mux/attach/reporting.rs:37` | Bytes of one OSC the record reads; a longer one is skipped. |
| `MAX_REPLY_LINE_BYTES` | 4 MiB | `crates/par-mux/src/mux/client.rs:36` | Bytes accumulated from one daemon reply or notification line before the client closes the connection. |
| `CLIENT_NOTIFICATION_QUEUE_BYTES` | 8 MiB | `crates/par-mux/src/mux/client.rs:48` | Bytes of parsed daemon notifications queued for a client's consumer before the reader closes the connection. |
| `MIN_NOTIFICATION_BYTES` | 16 | `crates/par-mux/src/mux/client.rs:56` | Smallest per-item size credited by the client notification queue's byte ledger (daemon `MIN_BROADCAST_LINE_BYTES` parity). |
| `CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS` | `CLIENT_NOTIFICATION_QUEUE_BYTES / MIN_NOTIFICATION_BYTES` | `crates/par-mux/src/mux/client.rs:68` | Parsed notification items queued per client before the reader closes the connection (backstop to the CLIENT_NOTIFICATION_QUEUE_BYTES budget). |
| `NOTIFICATION_TITLE_MAX` | 80 | `crates/par-mux/src/mux/command/buffers.rs:269` | Characters of a `show-notification` title (herdr's 80); longer is truncated. |
| `NOTIFICATION_BODY_MAX` | 240 | `crates/par-mux/src/mux/command/buffers.rs:272` | Characters of a `show-notification` body (herdr's 240); longer is truncated. |
| `MAX_CLIENT_COLS` | 1,000 | `crates/par-mux/src/mux/command/mod.rs:1080` | Columns a par-mux client may report or request for a window grid (`refresh-client -C`, `new-session -x`, `resize-pane -x`). |
| `MAX_CLIENT_ROWS` | 500 | `crates/par-mux/src/mux/command/mod.rs:1082` | Rows a par-mux client may report or request for a window grid (`refresh-client -C`, `new-session -y`, `resize-pane -y`). |
| `MAX_CELL_PIXELS` | 512 | `crates/par-mux/src/mux/command/mod.rs:1084` | Pixels per cell axis a par-mux client may report (`refresh-client -p`). |
| `MAX_SCROLLBACK_LINES` | 1,000,000 | `crates/par-mux/src/mux/config/resolve.rs:111` | Scrollback lines one pane may be configured to keep. |
| `MAX_SEEDED_KEYBOARD_ENTRIES` | 16 | `crates/par-mux/src/mux/dispatch/client.rs:314` | Kitty keyboard stack entries a pane replay names. |
| `SEED_USER_VAR_MAX_BYTES` | 64 KiB | `crates/par-mux/src/mux/dispatch/client.rs:355` | Bytes of user variable names and values a pane replay sends for the badge. |
| `STALLED_AFTER_MS` | 300,000 | `crates/par-mux/src/mux/dispatch/client.rs:663` | Milliseconds of no output, report, or agent progress before a working agent reads stalled. |
| `EVENT_RING_CAPACITY` | 1,024 | `crates/par-mux/src/mux/events.rs:27` | Lifecycle events retained by the daemon's replay ring. |
| `MAX_REPORT_VALUE_LEN` | 4,096 | `crates/par-mux/src/mux/hooks/mod.rs:217` | Bytes accepted for one hook or agent report value sent from a pane. |
| `MAX_REPORT_SOURCES` | 32 | `crates/par-mux/src/mux/hooks/mod.rs:219` | Report `source` tags one pane holds sequence stamps for; a new one past it is refused. |
| `MAX_HELD` | 128 | `crates/par-mux/src/mux/host_stream.rs:21` | Bytes of one undecided sequence the pane output filter holds back. |
| `MAX_LAYOUT_DEPTH` | 60 | `crates/par-mux/src/mux/layout.rs:358` | Nested splits one window layout may hold. |
| `DEFAULT_SCROLLBACK_BUDGET_CELLS` | 0 | `crates/par-mux/src/mux/pane/lifecycle.rs:19` | Scrollback cells the daemon reserves across all live panes before new panes shrink (0 = no budget). |
| `MAX_STREAM_LINE_BYTES` | 64 MiB | `crates/par-mux/src/mux/pane_stream.rs:34` | Bytes accumulated from one daemon line by a pane stream client before it closes the connection. |
| `CONTROL_CHUNK` | 4,096 | `crates/par-mux/src/mux/pane_stream.rs:39` | Stdin bytes a control-pane client forwards per send-keys line. |
| `MAX_PERSISTED_SCROLLBACK_CELLS` | 100,000 | `crates/par-mux/src/mux/persist/format.rs:51` | Scrollback cells restored per pane from an untrusted on-disk state file. |
| `MAX_RESTORED_COLS` | 1,000 | `crates/par-mux/src/mux/persist/format.rs:61` | Columns one restored window may claim from an untrusted state file. |
| `MAX_RESTORED_ROWS` | 500 | `crates/par-mux/src/mux/persist/format.rs:63` | Rows one restored window may claim from an untrusted state file. |
| `MAX_STATE_NESTING` | 2,048 | `crates/par-mux/src/mux/persist/read.rs:10` | JSON nesting a saved state may reach, about a thousand nested splits. |
| `MAX_SEED_TAIL_UPDATE_BYTES` | 1 MiB | `crates/par-mux/src/mux/server/broadcast.rs:377` | Bytes of an open synchronized update that a seed tail carries. |
| `MAX_OUTPUT_LINE_DATA_BYTES` | 16 KiB | `crates/par-mux/src/mux/server/broadcast.rs:381` | Raw bytes in one `%output` line that carries a seed tail. |
| `CLIENT_QUEUE_BYTES` | 8 MiB | `crates/par-mux/src/mux/server/mod.rs:108` | Bytes of broadcast lines queued per control-socket client before the daemon evicts it. |
| `CLIENT_QUEUE_AGGREGATE_BYTES` | `CLIENT_QUEUE_BYTES * 2` | `crates/par-mux/src/mux/server/mod.rs:120` | Bytes of broadcast lines queued across all control-socket clients before the daemon evicts the deepest queue. |
| `CLIENT_QUEUE_MAX_ITEMS` | `CLIENT_QUEUE_BYTES / MIN_BROADCAST_LINE_BYTES` | `crates/par-mux/src/mux/server/mod.rs:137` | Broadcast queue items per control-socket client before the daemon evicts it (backstop to the CLIENT_QUEUE_BYTES budget). |
| `HOOK_QUEUE_BYTES` | 64 KiB | `crates/par-mux/src/mux/server/mod.rs:145` | Bytes of undelivered replies queued for one hook connection before the daemon closes it. |
| `MAX_CONTROL_LINE_BYTES` | 1 MiB | `crates/par-mux/src/mux/server/mod.rs:186` | Bytes accumulated from one control-socket client line before the daemon closes it. |
| `PARTIAL_LINE_STALL` | `Duration::from_secs(10)` | `crates/par-mux/src/mux/server/mod.rs:195` | Seconds a control-socket line may stay partly received with no new bytes before the daemon closes the connection. |
| `MAX_UPLOAD_CHUNK_BYTES` | 64 KiB | `crates/par-mux/src/mux/uploads.rs:33` | Base64-decoded bytes accepted for one `upload-chunk`. |
| `MAX_UPLOAD_TOTAL_BYTES` | 100 MiB | `crates/par-mux/src/mux/uploads.rs:36` | Total bytes one upload may stage. |
| `MAX_UPLOAD_CHUNKS` | 4,096 | `crates/par-mux/src/mux/uploads.rs:39` | Chunks one upload may accept (bounds a tiny-chunk flood below the |
| `MAX_CONCURRENT_UPLOADS` | 8 | `crates/par-mux/src/mux/uploads.rs:43` | Uploads staged concurrently daemon-wide. |
| `MAX_UPLOAD_NAME_BYTES` | 200 | `crates/par-mux/src/mux/uploads.rs:46` | Bytes of one `upload-begin` filename (a bare file name, never a |
| `MAX_BADGE_BYTES` | 4 KiB | `crates/par-term-emu-core/src/badge.rs:12` | Bytes of an evaluated badge text. |
| `MAX_BADGE_FORMAT_LENGTH` | 4 KiB | `crates/par-term-emu-core/src/badge.rs:202` | Badge format bytes accepted from one OSC 1337 SetBadgeFormat payload. |
| `MAX_CELL_BORDER_PAYLOAD_BYTES` | 256 | `crates/par-term-emu-core/src/cell_borders/mod.rs:59` | Bytes of one `cell-border` DCS payload (the body between `ESC P 1 + b` and `ST`) the parser accepts; a longer payload is ignored whole. |
| `MAX_BORDER_SETS` | 65,535 | `crates/par-term-emu-core/src/cell_borders/mod.rs:67` | Distinct border sets one `BorderStore` interns (ids run 1..=MAX_BORDER_SETS); past it a new set is refused and nothing changes. |
| `MAX_ANIMATION_FRAMES` | 1,024 | `crates/par-term-emu-core/src/graphics/animation.rs:18` | Frames retained per kitty animation from escape payloads. |
| `DEFAULT_OUTPUT_MEMORY_BUDGET` | 335,544,320 | `crates/par-term-emu-core/src/graphics/budget.rs:19` | Aggregate bytes of graphics pixels, iTerm2 multipart buffers, and file-transfer payloads retained from untrusted output. |
| `DECODE_PIXELS_PER_INPUT_BYTE` | 1,024 | `crates/par-term-emu-core/src/graphics/budget.rs:22` | Decoded image pixels each byte of terminal input, or of a kitty file medium, adds to the decode allowance. |
| `MAX_IMAGE_DATA_SIZE` | 100 MiB | `crates/par-term-emu-core/src/graphics/iterm.rs:17` | Base64 image bytes accepted from one iTerm2 inline-image sequence. |
| `MAX_FILE_SIZE` | 100 MiB | `crates/par-term-emu-core/src/graphics/kitty/decode.rs:161` | Bytes read from one kitty file medium named by an escape payload. |
| `MAX_KITTY_PAYLOAD_BYTES` | 64 MiB | `crates/par-term-emu-core/src/graphics/kitty/mod.rs:19` | Decoded bytes the kitty transmissions open at once may hold in |
| `MAX_KITTY_DECOMPRESSED_BYTES` | `MAX_IMAGE_PIXELS * 4` | `crates/par-term-emu-core/src/graphics/kitty/mod.rs:28` | Upper bound on one kitty zlib stream's decompressed output |
| `MAX_OPEN_KITTY_TRANSMISSIONS` | 8 | `crates/par-term-emu-core/src/graphics/kitty/mod.rs:34` | Chunked transmissions a terminal holds open at once, keyed by image |
| `MAX_IMAGE_DIMENSION` | 16 KiB | `crates/par-term-emu-core/src/graphics/mod.rs:50` | Width or height accepted for a graphic decoded from a protocol payload. |
| `MAX_PLACEMENT_LINE_FEEDS` | 1,024 | `crates/par-term-emu-core/src/graphics/mod.rs:53` | Line feeds one image placement may move the cursor (RC-001). |
| `MAX_IMAGE_PIXELS` | 67,108,864 | `crates/par-term-emu-core/src/graphics/mod.rs:60` | Total pixels accepted for a graphic decoded from a protocol payload. |
| `DEFAULT_MAX_GRAPHICS_MEMORY_BYTES` | 256 MiB | `crates/par-term-emu-core/src/graphics/mod.rs:68` | Bytes of decoded kitty image and animation-frame pixels retained store-wide. |
| `MAX_KITTY_IMAGES` | 4,096 | `crates/par-term-emu-core/src/graphics/mod.rs:73` | Kitty image IDs (stored images plus animations) retained store-wide. |
| `MAX_VIRTUAL_PLACEMENTS` | 4,096 | `crates/par-term-emu-core/src/graphics/mod.rs:78` | Distinct kitty virtual placements retained from escape payloads. |
| `MAX_EVICTED_ZONES` | 10,000 | `crates/par-term-emu-core/src/grid/zone.rs:11` | Evicted zones buffered per grid before they become events. |
| `MAX_ZONES` | 10,000 | `crates/par-term-emu-core/src/grid/zone.rs:14` | Command zones kept per screen; the oldest tenth is dropped at the cap. |
| `MAX_HELD_HEADER_BYTES` | 8 KiB | `crates/par-term-emu-core/src/pty_session/image_strip.rs:14` | Bytes of a DCS introducer held back until its final byte. A longer |
| `MAX_COMMAND_BYTES` | 4 KiB | `crates/par-term-emu-core/src/shell_integration.rs:14` | Bytes of the command text kept for shell integration marks and zones. |
| `SIXEL_HARD_MAX_WIDTH` | 4 KiB | `crates/par-term-emu-core/src/sixel.rs:25` | Hard ceiling on sixel raster width from payload geometry or user config. |
| `SIXEL_HARD_MAX_HEIGHT` | 4 KiB | `crates/par-term-emu-core/src/sixel.rs:28` | Hard ceiling on sixel raster height from payload geometry or user config. |
| `SIXEL_HARD_MAX_REPEAT` | 10,000 | `crates/par-term-emu-core/src/sixel.rs:31` | Hard ceiling on one sixel repeat count from an escape payload. |
| `SIXEL_HARD_MAX_GRAPHICS` | 1,024 | `crates/par-term-emu-core/src/sixel.rs:34` | Hard ceiling on sixel graphics retained from escape payloads. |
| `SIXEL_DEFAULT_MAX_WIDTH` | 1 KiB | `crates/par-term-emu-core/src/sixel.rs:39` | Default ceiling on sixel raster width from payload geometry or user config. |
| `SIXEL_DEFAULT_MAX_HEIGHT` | 1 KiB | `crates/par-term-emu-core/src/sixel.rs:42` | Default ceiling on sixel raster height from payload geometry or user config. |
| `SIXEL_DEFAULT_MAX_REPEAT` | 10,000 | `crates/par-term-emu-core/src/sixel.rs:45` | Default ceiling on one sixel repeat count from an escape payload. |
| `MAX_KITTY_APC_BYTES` | 96 MiB | `crates/par-term-emu-core/src/terminal/apc_filter.rs:56` | Bytes one Kitty APC payload may accumulate on the wire (SEC-116) |
| `MAX_CLIPBOARD_CONTENT_SIZE` | 10 MiB | `crates/par-term-emu-core/src/terminal/clipboard.rs:6` | Clipboard content bytes accepted from an OSC 52 sequence. |
| `MAX_TERMINAL_EVENTS` | 10,000 | `crates/par-term-emu-core/src/terminal/event_broker.rs:20` | Unpolled terminal events retained from processed output. |
| `MAX_TERMINAL_EVENT_BYTES` | 16 MiB | `crates/par-term-emu-core/src/terminal/event_broker.rs:25` | Unpolled terminal event text bytes retained from processed output. |
| `MAX_BELL_EVENTS` | 1,024 | `crates/par-term-emu-core/src/terminal/event_broker.rs:87` | Undrained bell events retained from processed output. |
| `DEFAULT_MAX_TRANSFER_SIZE` | 50 MiB | `crates/par-term-emu-core/src/terminal/file_transfer.rs:175` | Bytes accepted for one file-transfer payload. |
| `DEFAULT_MIN_COMPLETED` | 32 | `crates/par-term-emu-core/src/terminal/file_transfer.rs:179` | Newest completed transfers kept whatever their size. |
| `MAX_COMPLETED` | 2,048 | `crates/par-term-emu-core/src/terminal/file_transfer.rs:184` | Completed transfers retained from client file-transfer requests. |
| `MAX_COMPLETED_BYTES` | 16 MiB | `crates/par-term-emu-core/src/terminal/file_transfer.rs:188` | Bytes of completed transfers retained beyond the newest 32. |
| `DEFAULT_MAX_ACTIVE_TRANSFERS` | 8 | `crates/par-term-emu-core/src/terminal/file_transfer.rs:198` | Concurrent in-progress downloads from client file-transfer requests. |
| `MAX_RESPONSE_BYTES` | 64 KiB | `crates/par-term-emu-core/src/terminal/mod.rs:106` | Undrained device-query response bytes retained from processed output. |
| `MAX_CLIPBOARD_CONTENT_SIZE` | 10 MiB | `crates/par-term-emu-core/src/terminal/mod.rs:176` | Clipboard content bytes accepted from an OSC 52 sequence. |
| `MAX_BOOKMARKS` | 1,000 | `crates/par-term-emu-core/src/terminal/semantic_snapshot.rs:195` | Bookmark entries retained for one terminal session. |
| `MAX_DCS_BUFFER` | 65,536 | `crates/par-term-emu-core/src/terminal/sequences/dcs/mod.rs:72` | Payload bytes accumulated for one DCS sequence from terminal output. |
| `MAX_SIXEL_DIMENSION` | 16 KiB | `crates/par-term-emu-core/src/terminal/sequences/dcs/sixel.rs:12` | Width or height accepted for a sixel raster declared in a DCS payload. |
| `MAX_SIXEL_COLORS` | 4,096 | `crates/par-term-emu-core/src/terminal/sequences/dcs/sixel.rs:16` | Color registers accepted in a sixel palette from a DCS payload. |
| `MAX_PENDING_NOTIFICATIONS` | 32 | `crates/par-term-emu-core/src/terminal/sequences/osc/notify.rs:15` | Unfinished OSC 99 notifications held at once; the oldest is dropped. |
| `MAX_NOTIFICATION_KEY_BYTES` | 1 KiB | `crates/par-term-emu-core/src/terminal/sequences/osc/notify.rs:18` | Bytes of an OSC 99 id, or of one chunk's action list. |
| `MAX_PENDING_NOTIFICATION_BYTES` | 64 KiB | `crates/par-term-emu-core/src/terminal/sequences/osc/notify.rs:21` | Title or body bytes collected for one unfinished OSC 99 notification. |
| `DEFAULT_MAX_MEMORY_BYTES` | 4 MiB | `crates/par-term-emu-core/src/terminal/snapshot_manager.rs:15` | Memory held by snapshots retained from processed terminal output. |
| `DEFAULT_MAX_NOTIFICATIONS` | 128 | `crates/par-term-emu-core/src/terminal/state.rs:98` | Terminal notifications queued from processed escape-sequence output. |
| `DEFAULT_MAX_CLIPBOARD_SYNC_EVENTS` | 256 | `crates/par-term-emu-core/src/terminal/state.rs:100` | Clipboard sync events queued from processed escape-sequence output. |
| `DEFAULT_MAX_CLIPBOARD_EVENT_BYTES` | 4 KiB | `crates/par-term-emu-core/src/terminal/state.rs:102` | Bytes retained for one queued clipboard sync event. |
| `MAX_KEYBOARD_STACK` | 4,096 | `crates/par-term-emu-core/src/terminal/state.rs:308` | Entries of the Kitty keyboard flag stack of one screen; a push past it drops the oldest. |
| `MAX_TITLE_STACK` | 10 | `crates/par-term-emu-core/src/terminal/state.rs:311` | Titles held by the window title stack; a push past it drops the oldest. |
| `MAX_SYNC_UPDATE_BYTES` | 2 MiB | `crates/par-term-emu-core/src/terminal/state.rs:373` | Bytes of one synchronized update buffered before it is shown anyway. |
| `MAX_HYPERLINKS` | 16,384 | `crates/par-term-emu-core/src/terminal/state.rs:640` | Distinct OSC 8 links kept while cells still use them. |
| `MAX_HYPERLINK_BYTES` | 4 MiB | `crates/par-term-emu-core/src/terminal/state.rs:643` | Total bytes of the kept OSC 8 URLs. |
| `MAX_NAMED_PROGRESS_BARS` | 128 | `crates/par-term-emu-core/src/terminal/state.rs:1457` | Named progress bars kept at once; the oldest is removed. |
| `MAX_PROGRESS_TEXT_BYTES` | 1 KiB | `crates/par-term-emu-core/src/terminal/state.rs:1460` | Bytes of a progress bar id or label; longer bars are ignored. |
| `DEFAULT_MAX_OSC_DATA_LENGTH` | 1 MiB | `crates/par-term-emu-core/src/terminal/state.rs:1650` | Payload bytes accepted for one OSC sequence from terminal output. |
| `MAX_USER_VARS` | 256 | `crates/par-term-emu-core/src/terminal/state.rs:1670` | Distinct user variables (OSC 1337 SetUserVar and trigger set_variable actions) kept. |
| `MAX_USER_VAR_BYTES` | 1 MiB | `crates/par-term-emu-core/src/terminal/state.rs:1673` | Total bytes of user variable names and values. |
| `MAX_UNFINISHED_SEQUENCE_BYTES` | 64 KiB | `crates/par-term-emu-core/src/terminal/unfinished.rs:10` | Bytes of one unfinished escape sequence kept for a snapshot. |
| `MAX_COMBINING_MARKS` | 32 | `crates/par-term-emu-core/src/terminal/write.rs:99` | Combining characters kept in one cell; further ones are dropped. |
| `MAX_UNENDED_LINE` | 16,777,216 | `crates/par-term-emu-core/src/tmux_control/parser.rs:11` | Bytes of an unended control mode line kept between reads; a longer line is dropped. |
| `MAX_ARCHIVE_BYTES` | 50 MiB | `src/bin/streaming_server/frontend_download.rs:35` | Bytes accepted from a downloaded web-frontend archive response. |
| `MAX_SIDECAR_BYTES` | 1 KiB | `src/bin/streaming_server/frontend_download.rs:72` | Bytes accepted from a `.sha256` checksum sidecar response (SEC-203). |
| `MAX_SIGNATURE_BYTES` | 4 KiB | `src/bin/streaming_server/frontend_download.rs:167` | Bytes accepted from a `.minisig` detached-signature sidecar (SEC-001). |
| `HOST_REPLIES_MAX` | 65,536 | `src/python_bindings/pty.rs:64` | Answers to a PtyTerminal host's own queries kept until drain_responses() |
| `MAX_DECOMPRESSED_SIZE` | 9 MiB | `src/streaming/proto.rs:45` | Decompressed bytes accepted from one zlib-compressed client frame. |
| `MAX_SERVER_DECOMPRESSED_SIZE` | 64 MiB | `src/streaming/proto.rs:51` | Decompressed bytes accepted from one zlib-compressed server frame by a client. |
| `MAX_INLINE_IMAGE_BYTES` | 8 MiB | `src/streaming/protocol/common.rs:174` | Image bytes accepted in one InlineImage streaming frame. |
| `MAX_UPLOAD_CHUNK_BYTES` | 64 KiB | `src/streaming/protocol/common.rs:183` | Bytes accepted in one UploadChunk message payload from a streaming client. |
| `MAX_SOURCES` | 4,096 | `src/streaming/server/http.rs:267` | Auth-failure sources tracked before the oldest is evicted. |
| `WS_MAX_MESSAGE_SIZE` | 16 MiB | `src/streaming/server/mod.rs:45` | Bytes accepted in one inbound WebSocket message from a streaming client. |
| `WS_MAX_FRAME_SIZE` | 16 MiB | `src/streaming/server/mod.rs:47` | Bytes accepted in one inbound WebSocket frame from a streaming client. |
| `MAX_INPUT_PAYLOAD_BYTES` | 64 KiB | `src/streaming/server/mod.rs:53` | Bytes accepted in one Input message payload from a streaming client. |
| `MAX_PASTE_PAYLOAD_BYTES` | 256 KiB | `src/streaming/server/mod.rs:57` | Bytes accepted in one Paste message payload from a streaming client. |
| `MAX_CLIPBOARD_SET_BYTES` | 1 MiB | `src/streaming/server/mod.rs:61` | Bytes accepted in one clipboard "set" request from a streaming client. |
| `MAX_COLS` | 1,000 | `src/streaming/server/mod.rs:109` | Columns a streaming client may request for its terminal. |
| `MAX_ROWS` | 500 | `src/streaming/server/mod.rs:112` | Rows a streaming client may request for its terminal. |
| `MAX_SEND_STALL_SECS` | 60 | `src/streaming/server/stall.rs:15` | Seconds a send to a viewer may make no progress before it is dropped. |
| `MAX_SOCKET_WRITE` | 65,536 | `src/streaming/server/stall.rs:25` | Bytes handed to a viewer's socket in one write. |
| `MAX_HEAD_BYTES` | 64 KiB | `src/streaming/server/verify.rs:63` | Bytes of a request head read ahead of the WebSocket handshake. |
| `MAX_HEAD_READS` | 512 | `src/streaming/server/verify.rs:66` | Reads that request head may arrive in. |
| `MAX_CELL_BORDER_FEATURES_BYTES` | `crate::cell_borders::MAX_CELL_BORDER_PAYLOAD_BYTES` | `src/streaming/session.rs:30` | Bytes of a cell_border_support feature list the server parses. |
| `MAX_QUEUED_INPUT_BYTES` | 4 MiB | `src/streaming/session.rs:88` | Client input bytes queued per session pending write to the PTY. |
| `MAX_CONNECT_REPLAY_FRAMES` | 24 | `src/streaming/session.rs:97` | Graphics frames replayed to one client in the connect handshake. |
| `MAX_CONNECT_REPLAY_BYTES` | 8 MiB | `src/streaming/session.rs:103` | Aggregate replay payload bytes carried in one connect handshake. |
| `MAX_IDENTITY_CHANGES` | 4 | `src/streaming/session.rs:157` | viewer_identity changes accepted from one connection. |
| `RING_IMAGE_BYTES` | 256 KiB | `src/streaming/session.rs:162` | Largest image payload held in a session's broadcast ring itself. |
| `PARKED_IMAGE_BYTES` | 64 MiB | `src/streaming/session.rs:165` | Image bytes a session keeps for viewers that have not read them yet. |

<!-- caps-table:end -->

## Reporting Security Issues

If you discover a security vulnerability in par-term-emu-core-rust, please report it to the maintainers privately before public disclosure. Create a security advisory on GitHub or contact the maintainers directly.

## Related Documentation

- [README.md](../README.md) - Project overview and API documentation
- [ARCHITECTURE.md](ARCHITECTURE.md) - Internal architecture and component design
- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced terminal features and capabilities
- [Shell Integration README](../shell_integration/README.md) - Shell integration setup and usage
