# Terminal Streaming

Real-time terminal streaming over WebSocket with browser-based frontend for remote terminal access and viewing.

## Binary Updates

- `--check-update`: report a newer stable GitHub release or "up to date", without changing files.
- `--self-update`: download the exact platform binary and its `<asset>.sha256` sidecar, verify SHA-256, retain `<executable>.previous`, replace, and restart.
- `--auto-update` / `PAR_TERM_AUTO_UPDATE`: opt in to automatic installation at startup and while serving (set it to `true`). Default **off**.
- `--update-interval hourly|daily|weekly` / `PAR_TERM_UPDATE_INTERVAL`: cadence, default **daily**.
- `--launchd-label LABEL` / `PAR_TERM_LAUNCHD_LABEL`: restart label, default `net.pardev.pardeck.streamer`.

A streamer running as the configured launchd job uses `launchctl kickstart -k gui/$UID/LABEL`.
Other invocations re-execute the installed binary with their existing arguments (one-shot update flags removed).
This follows the streamer's existing flag/environment configuration surface, with no new config file.
Updates need `curl` on PATH, HTTPS access to GitHub and its release CDN, and write access to the
executable's directory. Missing checksums fail closed, including older releases that have no binary sidecars.
macOS release binaries are Developer ID signed and notarized by `scripts/ci-macos-sign.sh` (ad-hoc
until the APPLE_* secrets exist), so the macOS application firewall's per-binary allow rule survives
self-update swaps; unsigned swaps would silently drop inbound LAN connections until re-allowed.
Standalone PTY sessions reconnect after restart but are not persisted by the streamer. In mux mirror
mode the mux daemon continues owning the sessions.

## Table of Contents
- [Overview](#overview)
- [Architecture](#architecture)
  - [System Components](#system-components)
  - [Data Flow](#data-flow)
  - [WebSocket Protocol](#websocket-protocol)
- [Server Implementation](#server-implementation)
  - [Rust Standalone Server](#rust-standalone-server)
  - [Command-Line Options and Environment Variables](#command-line-options-and-environment-variables)
  - [OpenTelemetry Metrics](#opentelemetry-metrics)
  - [Python Integration](#python-integration)
  - [Configuration](#configuration)
- [Web Frontend](#web-frontend)
  - [Technology Stack](#technology-stack)
  - [Setup and Development](#setup-and-development)
  - [Mobile Support](#mobile-support)
  - [Theme System](#theme-system)
- [Protocol Specification](#protocol-specification)
  - [Server Messages](#server-messages-servermessage-oneof)
  - [Client Messages](#client-messages-clientmessage-oneof)
  - [ThemeInfo Structure](#themeinfo-structure)
  - [Connection Flow](#connection-flow)
  - [Event Subscription](#event-subscription)
  - [Mouse, Focus, and Paste](#mouse-focus-and-paste)
  - [Cell Borders](#cell-borders)
- [Usage Examples](#usage-examples)
  - [Rust Server](#rust-server)
  - [Python Server](#python-server)
  - [Frontend Connection](#frontend-connection)
- [HTTP Endpoints](#http-endpoints)
  - [Terminal WebSocket](#terminal-websocket-ws)
  - [Sessions Endpoint](#sessions-endpoint-sessions)
  - [Input Drops](#input-drops)
  - [System Stats WebSocket](#system-stats-websocket-stats)
- [Advanced Features](#advanced-features)
  - [Multi-Session Management](#multi-session-management)
  - [Multiple Viewers](#multiple-viewers)
  - [Read-Only Mode](#read-only-mode)
  - [Macro Playback](#macro-playback)
  - [Mux-Backed Sessions](#mux-backed-sessions)
  - [File Transfer Events](#file-transfer-events)
  - [Zone Events](#zone-events)
  - [Semantic Snapshots](#semantic-snapshots)
  - [Environment and Remote Host Tracking](#environment-and-remote-host-tracking)
- [TLS/SSL Configuration](#tlsssl-configuration)
- [Security Considerations](#security-considerations)
- [Performance](#performance)
- [Troubleshooting](#troubleshooting)
- [Related Documentation](#related-documentation)

## Overview

The streaming system enables real-time terminal viewing and interaction through web browsers using WebSocket connections. It consists of:

- **Streaming Server**: Rust/Python server that captures terminal output and forwards it via WebSocket
- **Web Frontend**: Next.js/React application with xterm.js for browser-based terminal rendering
- **Protocol**: Binary Protocol Buffers with optional zlib compression for efficient terminal data, input, and control

**Key Features:**
- Sub-100ms latency for local connections
- Multiple concurrent viewers per terminal session
- Bidirectional communication (view and control)
- Optional read-only mode for viewers
- Color theme synchronization
- Automatic resize handling
- Graphics protocol support (Sixel, Kitty, iTerm2)
- Unicode and emoji support
- Mouse event forwarding (all modes and encodings)
- Focus tracking and bracketed paste support
- Selection and clipboard synchronization
- Shell integration event streaming (FinalTerm/OSC 133)
- Per-client event subscription filtering
- Badge change notifications

## Architecture

### System Components

```mermaid
graph TB
    subgraph "Backend (Rust/Python)"
        PTY[PTY Session]
        Term[Terminal Emulator]
        Server[Streaming Server]
        Broadcast[Session broadcaster loop]
    end

    subgraph "Transport Layer"
        WS[WebSocket Protocol]
    end

    subgraph "Frontend (Next.js)"
        React[React Components]
        XTerm[xterm.js]
        WebGL[WebGL Renderer]
    end

    subgraph "Browser"
        Canvas[Terminal Canvas]
    end

    PTY -->|ANSI Output| Term
    Term -->|Screen State| Server
    Server -->|Protobuf (binary)| Broadcast
    Broadcast -->|Broadcast| WS
    WS -->|Terminal Data| React
    React -->|Write| XTerm
    XTerm -->|Render| WebGL
    WebGL -->|Draw| Canvas
    Canvas -->|User Input| React
    React -->|Input Events| WS
    WS -->|Input| Server
    Server -->|Write| PTY

    style PTY fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    style Term fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style Server fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    style Broadcast fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    style WS fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    style React fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    style XTerm fill:#1a237e,stroke:#3f51b5,stroke-width:2px,color:#ffffff
    style WebGL fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
    style Canvas fill:#2e7d32,stroke:#66bb6a,stroke-width:2px,color:#ffffff
```

### Data Flow

```mermaid
sequenceDiagram
    participant Browser
    participant Server
    participant Terminal
    participant PTY

    Browser->>Server: WebSocket Connect
    Server->>Terminal: Get Current State
    Terminal-->>Server: Screen Snapshot
    Server->>Browser: Connected + Initial Screen + Theme
    Note over Browser,Server: Connection Established

    PTY->>Terminal: Shell Output
    Terminal->>Server: ANSI Data
    Server->>Browser: Output Message
    Browser->>Browser: Render in xterm.js

    Browser->>Server: User Types Input
    Server->>PTY: Write to Shell
    PTY->>Terminal: Command Output
    Terminal->>Server: Output Data
    Server->>Browser: Output Message

    Browser->>Server: Window Resized
    Server->>PTY: Resize Terminal
    PTY->>Terminal: SIGWINCH Signal
    Server->>Browser: Resize Confirmation
```

### WebSocket Protocol

The streaming protocol uses binary Protocol Buffers messages with optional compression:

**Wire Format:**
```text
+----------------+------------------+
| 1 byte: flags  | N bytes: payload |
+----------------+------------------+

Flags byte:
  0x00 = uncompressed protobuf
  0x01 = zlib-compressed protobuf (automatically applied for payloads > 256 bytes)
```

**Protocol Definition:** See `proto/terminal.proto` for the complete schema.

**Compression Behavior:**
- Small messages (≤ 256 bytes): Sent uncompressed (flag = 0x00)
- Large messages (> 256 bytes): Automatically compressed with zlib (flag = 0x01)
- Both client and server automatically handle compression/decompression based on the flag

**Connection Lifecycle:**
1. Client connects to WebSocket endpoint
2. Server sends `connected` message with initial screen
3. Bidirectional streaming begins
4. Client/server can send control messages (resize, ping, etc.)
5. Connection closes gracefully or on error

## Server Implementation

### Rust Standalone Server

The `par-term-streamer` binary (defined in `src/bin/streaming_server/main.rs`) provides a standalone streaming server:

**Build:**
```bash
# Using Makefile (recommended)
make streamer-build-release

# Or directly with cargo
cargo build --release --bin par-term-streamer --no-default-features --features streaming-bin
```

**Run:**
```bash
# Basic usage
par-term-streamer --host 127.0.0.1 --port 8099

# With custom terminal size (using --size shorthand)
par-term-streamer --size 120x40

# Or using separate --cols and --rows
par-term-streamer --cols 120 --rows 40

# Use current terminal size from TTY
par-term-streamer --use-tty-size

# With an initial command (executed after 1 second delay)
par-term-streamer --command "htop"
par-term-streamer -c "vim README.md"

# With theme
par-term-streamer --theme dracula

# With HTTP static file serving
par-term-streamer --enable-http --web-root ./web_term

# Download prebuilt web frontend from GitHub releases
par-term-streamer --download-frontend --web-root ./web_term

# Download specific version of web frontend
par-term-streamer --download-frontend --frontend-version 0.14.0 --web-root ./web_term

# Macro playback mode
par-term-streamer --macro-file demo.yaml --macro-loop --macro-speed 1.5

# With HTTP Basic Authentication (password protection)
# Prefer the file/hash forms: a clear-text --http-password is visible in
# `ps` output and shell history for the server's lifetime
par-term-streamer --enable-http --http-user admin --http-password-file /path/to/password
par-term-streamer --enable-http --http-user admin --http-password-hash '$2y$...'
par-term-streamer --enable-http --http-user admin --http-password secret

# With API key authentication (protects API routes: /ws, /sessions, /stats)
# Prefer the environment variable for the same ps/history reason:
#   export PAR_TERM_API_KEY=my-secret-key
par-term-streamer --enable-http --api-key my-secret-key

# Combined: API key + HTTP Basic Auth (either satisfies auth)
par-term-streamer --enable-http --http-user admin --http-password-file /path/to/password --api-key my-secret-key
```

**Non-loopback binds (SEC-001/SEC-002):** a bind whose host is not loopback
refuses to start when no authentication is configured
(`--allow-unauthenticated` acknowledges that risk), and again when
authentication is configured but TLS is off, since the credentials would
cross the network in cleartext (`--allow-cleartext-auth` acknowledges that
one). The loopback default never trips either gate.

### Command-Line Options and Environment Variables

Every CLI option has an environment-variable equivalent with the `PAR_TERM_` prefix. The table below is the complete option reference:

**Environment Variables:**

All CLI options support environment variables with `PAR_TERM_` prefix:

```bash
# Server configuration
export PAR_TERM_HOST=0.0.0.0
export PAR_TERM_PORT=8099
export PAR_TERM_THEME=dracula

# API Key Authentication
export PAR_TERM_API_KEY=my-secret-key

# HTTP Basic Authentication
export PAR_TERM_HTTP_USER=admin
export PAR_TERM_HTTP_PASSWORD=secret
# Or use hash: export PAR_TERM_HTTP_PASSWORD_HASH='$apr1$...'
# Or use file: export PAR_TERM_HTTP_PASSWORD_FILE=/path/to/password

# TLS configuration
export PAR_TERM_TLS_CERT=/path/to/cert.pem
export PAR_TERM_TLS_KEY=/path/to/key.pem

# Then run with minimal flags
par-term-streamer --enable-http
```

| Environment Variable | CLI Option | Description |
|---------------------|------------|-------------|
| `PAR_TERM_HOST` | `--host` | Server bind address |
| `PAR_TERM_PORT` | `--port` | Server port |
| `PAR_TERM_SIZE` | `--size` | Terminal size (COLSxROWS) |
| `PAR_TERM_COLS` | `--cols` | Terminal columns |
| `PAR_TERM_ROWS` | `--rows` | Terminal rows |
| `PAR_TERM_THEME` | `--theme` | Color theme |
| `PAR_TERM_HTTP_USER` | `--http-user` | HTTP Basic Auth username |
| `PAR_TERM_HTTP_PASSWORD` | `--http-password` | HTTP Basic Auth password (clear text) |
| `PAR_TERM_HTTP_PASSWORD_HASH` | `--http-password-hash` | HTTP Basic Auth password (htpasswd hash) |
| `PAR_TERM_HTTP_PASSWORD_FILE` | `--http-password-file` | Password file path |
| `PAR_TERM_REQUIRE_BCRYPT` | `--require-bcrypt` | Refuse cleartext and legacy htpasswd hashes at startup |
| `PAR_TERM_ALLOW_LEGACY_HASH` | `--allow-legacy-hash` | Accept a legacy `{SHA}` / `$1$` / `$apr1$` htpasswd hash (refused by default) |
| `PAR_TERM_TLS_CERT` | `--tls-cert` | TLS certificate file |
| `PAR_TERM_TLS_KEY` | `--tls-key` | TLS private key file |
| `PAR_TERM_TLS_PEM` | `--tls-pem` | Combined TLS PEM file |
| `PAR_TERM_ENABLE_HTTP` | `--enable-http` | Enable HTTP serving |
| `PAR_TERM_WEB_ROOT` | `--web-root` | Static files directory |
| `PAR_TERM_API_KEY` | `--api-key` | WebSocket API key |
| `PAR_TERM_API_KEY_FILE` | `--api-key-file` | Read the WebSocket API key from a file (first line, trimmed; keeps the secret out of `ps`/shell history; mutually exclusive with `--api-key`) |
| `PAR_TERM_MAX_SESSIONS` | `--max-sessions` | Maximum concurrent sessions |
| `PAR_TERM_SESSION_IDLE_TIMEOUT` | `--session-idle-timeout` | Idle session timeout (seconds); mirror sessions (par-mux) are exempt — each ends when its last viewer leaves or its pane dies |
| `PAR_TERM_ENABLE_SYSTEM_STATS` | `--enable-system-stats` | Enable system stats collection |
| `PAR_TERM_SYSTEM_STATS_INTERVAL` | `--system-stats-interval` | Stats collection interval (seconds, at most 24 hours) |
| `PAR_TERM_ALLOW_API_KEY_IN_QUERY` | `--allow-api-key-in-query` | Allow API key in URL query param (not recommended) |
| `PAR_TERM_ALLOW_PANE_CREATE` | `--allow-pane-create` | Let writable clients create panes on the mux daemon (`pane_create_request`; default off, fail-closed; read-only connections always refused) |
| `PAR_TERM_CSP_CONNECT_ORIGINS` | `--csp-connect-origins` | Append HTTPS origins to the CSP's connect-src so a custom web root can fetch public APIs directly (comma-separated or repeat the flag; each value must be the strict `https://host[:port]` form in ASCII (punycode for international names) with no `;`, anything else is rejected at startup naming the value, and a Rust embedder's unusable entry is dropped with a warning; default off, the ENH-059 policy stays byte-identical) |
| `PAR_TERM_ALLOW_UNAUTHENTICATED` | `--allow-unauthenticated` | Let the server bind a non-loopback host with no authentication (SEC-002). Off by default: that configuration refuses to start; prefer `--host 127.0.0.1`, `--api-key`, or HTTP Basic Auth |
| `PAR_TERM_ALLOW_CLEARTEXT_AUTH` | `--allow-cleartext-auth` | Let the server send auth credentials unencrypted on a non-loopback bind with no TLS (SEC-001). Off by default: that configuration refuses to start; prefer `--tls-pem` or `--tls-cert`/`--tls-key` |
| `PAR_TERM_MAX_CLIENTS_PER_SESSION` | `--max-clients-per-session` | Maximum clients per session (0=unlimited) |
| `PAR_TERM_INPUT_RATE_LIMIT` | `--input-rate-limit` | Per-client input rate limit (bytes/sec; default 1048576 = 1 MiB/s, 0=unlimited) |
| `PAR_TERM_KITTY_FILE_MEDIA` | `--kitty-file-media` | Kitty graphics file media: `off` \| `temp_only` (default) \| `all` — see [SECURITY.md](SECURITY.md#kitty-graphics-protocol-file-transmission) |
| `PAR_TERM_SCROLLBACK` | `--scrollback` | Scrollback buffer size (lines) |
| `PAR_TERM_SHELL` | `--shell` | Shell to spawn (default: auto-detected) |
| `PAR_TERM_COMMAND` | `--command` | Command to run instead of a shell |
| `PAR_TERM_VERBOSE` | `--verbose` / `-v` | Enable verbose logging |
| `PAR_TERM_KEEPALIVE` | `--keepalive` | WebSocket keepalive interval (seconds, at most 24 hours); a client that leaves the pings of max(2× this, 10 s) unanswered is closed (with more time while output it has not acknowledged is in flight), and so is one whose socket accepts no bytes for that long, capped at 60 s (30 s with keepalive off). Any bytes received from the client count as a sign of life, part of a message still arriving included, and one message may take any length of time |
| `PAR_TERM_MAX_CLIENTS` | `--max-clients` | Maximum total clients (0 rejects all connections; unlike `--max-clients-per-session`, there is no unlimited zero-case) |
| `PAR_TERM_USE_TTY_SIZE` | `--use-tty-size` | Use the current TTY size for the terminal |
| `PAR_TERM_NO_RESTART_SHELL` | `--no-restart-shell` | Don't restart the shell on exit |
| `PAR_TERM_DOWNLOAD_FRONTEND` | `--download-frontend` | Download the web frontend on startup |
| `PAR_TERM_FRONTEND_VERSION` | `--frontend-version` | Web frontend version to download |
| `PAR_TERM_FORCE_WEB_DOWNLOAD` | `--force-web-download` | Let `--download-frontend` replace a web root that has no `index.html` |
| `PAR_TERM_MACRO_FILE` | `--macro-file` | Macro file for playback |
| `PAR_TERM_MACRO_SPEED` | `--macro-speed` | Macro playback speed multiplier |
| `PAR_TERM_MACRO_LOOP` | `--macro-loop` | Loop macro playback |
| `PAR_TERM_MUX_SOCKET` | `--mux-socket` | Mirror par-mux panes from the daemon on this socket instead of spawning shells (needs a build with the `mux` feature; see [Mux-Backed Sessions](#mux-backed-sessions)) |
| `PAR_TERM_ALLOWED_ORIGINS` | `--allowed-origins` | Allowed browser origins (CORS/WS, SEC-005) |
| `PAR_TERM_STREAMER_OTEL_ENABLED` | `--otel-enabled` | Export OpenTelemetry metrics over OTLP (default off; zero OTLP calls when off) |
| `PAR_TERM_STREAMER_OTEL_ENDPOINT` | `--otel-endpoint` | OTLP collector endpoint (default `http://127.0.0.1:4317` for gRPC; with `--otel-protocol http`, the full `/v1/metrics` URL) |
| `PAR_TERM_STREAMER_OTEL_PROTOCOL` | `--otel-protocol` | OTLP exporter transport: `grpc` (default) or `http` (protobuf POSTed to the full endpoint URL, e.g. a CF-Access-fronted collector) |
| `PAR_TERM_STREAMER_OTEL_HEADERS` | `--otel-headers` | Newline-separated `Key: Value` headers attached to HTTP OTLP exports (e.g. CF-Access service-token pair + `Authorization: Bearer`); never logged |
| `PAR_TERM_STREAMER_OTEL_SERVICE_NAME` | `--otel-service-name` | OTel `service.name` resource attribute (default `par-term-streamer`) |
| *(none)* | `--preset` | Shell preset in `name=command` form (repeatable, e.g. `--preset python=python3`). Clients connect with `?preset=name` to get a session running that command. A value that does not name a program as a whole is split like a shell command line, so `top=htop -d 10` passes arguments |

**Download Web Frontend:**

The `--download-frontend` option downloads the prebuilt web frontend from GitHub releases, so you don't need Node.js/npm installed:

```bash
# Download latest version to default location (./web_term)
par-term-streamer --download-frontend

# Download to custom location
par-term-streamer --download-frontend --web-root /path/to/web

# Download specific version
par-term-streamer --download-frontend --frontend-version 0.14.0

# Then run server with downloaded frontend
par-term-streamer --enable-http --web-root ./web_term
```

Before extracting, the archive's SHA-256 is checked against the release's
`par-term-web-frontend-v<version>.tar.gz.sha256` asset; a mismatch or an
unreadable checksum file aborts without touching the web root. A release from
v0.58.1 on that lacks the checksum asset is refused. Only releases published
before v0.58.1, which predate the checksum asset, download with a warning
(TLS-only integrity). Extraction then writes regular files and directories
only — an archive carrying symlink, hardlink, device, or FIFO entries is
refused instead of unpacked. Building the frontend into the web root with
`make web-build-static` avoids the download entirely.

**Available Themes:**
- `iterm2-dark` (default) - iTerm2 Dark color scheme
- `monokai` - Monokai color scheme
- `dracula` - Dracula color scheme
- `solarized-dark` - Solarized Dark color scheme

> **Note:** Theme names are case-sensitive and must use lowercase with hyphens.

### OpenTelemetry Metrics

The streamer exports health metrics over OTLP gRPC for the fleet observability
stack (par-obs). Off by default at two levels: the `otel` cargo feature must be
compiled in, and `--otel-enabled` / `PAR_TERM_STREAMER_OTEL_ENABLED` must be
set — a default build carries no OpenTelemetry code, and a feature build makes
zero OTLP calls until enabled. The exporter ships every 15 s to
`--otel-endpoint` (default `http://127.0.0.1:4317`).
The transport is selected by `--otel-protocol` /
`PAR_TERM_STREAMER_OTEL_PROTOCOL` (`grpc` default, or `http` = protobuf POSTed
to the full endpoint URL — the transport CF-Access-fronted collectors like
par-obs's obs-ingest expose), and `--otel-headers` /
`PAR_TERM_STREAMER_OTEL_HEADERS` carries a newline-separated `Key: Value`
header list for the HTTP transport (e.g. the CF-Access service-token pair
plus `Authorization: Bearer`); parsed values are never logged.

```bash
# Build with metrics support
cargo build --locked -p par-term-emu-core-rust --no-default-features \
  --features rust-only,streaming-bin,otel

# Run against a local collector
par-term-streamer --mux-socket ... --otel-enabled --otel-endpoint http://127.0.0.1:4317
```

Series (all prefixed `ptec.streamer.`):

| Series | Kind | Meaning |
|---|---|---|
| `ptec.streamer.connected_clients` | up-down counter | WebSocket clients currently connected |
| `ptec.streamer.active_sessions` | up-down counter | sessions currently in the registry |
| `ptec.streamer.event_send_latency` | histogram (ms) | dequeue of a pane event → written on the client socket |
| `ptec.streamer.protobuf_encode_latency` | histogram (ms) | one `ServerMessage` → protobuf bytes |
| `ptec.streamer.client_connections` | counter | accepted client connections, by `session` + `transport` |
| `ptec.streamer.client_reconnects` | counter | connections whose session saw a client leave within the last 5 minutes |
| `ptec.streamer.mux_socket_errors` | counter | par-mux control-socket errors, by `operation` |

`service.name` defaults to `par-term-streamer` (`--otel-service-name` to
change).

### Python Integration

PyPI wheels are built with the streaming feature enabled, so `pip install par-term-emu-core-rust` provides everything below. Every maturin build includes it too (`pyproject.toml` `[tool.maturin] features` lists `streaming`); only a build that drops it from that list omits the streaming classes. Detect the capability at runtime:

```python
from par_term_emu_core_rust import _native

if not _native.HAS_STREAMING:
    raise RuntimeError("this build lacks the streaming feature")
```

**Basic Usage:**

```python
import par_term_emu_core_rust as terminal_core
import time

# Create PTY terminal
pty_terminal = terminal_core.PtyTerminal(80, 24, 10000)

# Start shell
pty_terminal.spawn_shell()

# Create streaming server (adds its own output listener; yours stays)
addr = "127.0.0.1:8080"
streaming_server = terminal_core.StreamingServer(pty_terminal, addr)

# Start server (non-blocking, spawns background thread)
streaming_server.start()

# Main loop
while pty_terminal.is_running():
    # Handle resize requests from clients
    resize = streaming_server.poll_resize()
    if resize:
        cols, rows = resize
        pty_terminal.resize(cols, rows)
        streaming_server.send_resize(cols, rows)

    time.sleep(0.1)

# Cleanup
streaming_server.shutdown("Server stopping")
```

`start()` binds the listener before it returns and raises `OSError` when the address cannot be parsed or bound. `shutdown()` closes the listener and ends every session before it returns, and the server cannot be started again. `send_output()` raises `RuntimeError` for a payload too large to fit one frame (about 9 MiB). When the server's output queue is full, the terminal's output waits for it instead of being dropped, while `send_output()` raises. The server listens beside any output callback you set, so two servers can share one terminal, and it keeps the `PtyTerminal` and its child alive until `shutdown()` or until the server is dropped.

**Creating a Custom StreamingConfig:**

```python
import par_term_emu_core_rust as terminal_core

# Create a custom configuration
config = terminal_core.StreamingConfig(
    max_clients=50,
    send_initial_screen=True,
    keepalive_interval=30,
    default_read_only=True,
    initial_cols=120,
    initial_rows=40,
    enable_http=True,
    web_root="./my_web_frontend",
    enable_system_stats=True,
    system_stats_interval_secs=5,
    api_key="my-secret-key",  # Protect /ws, /sessions, /stats
)

# Create server with custom config
pty_terminal = terminal_core.PtyTerminal(80, 24)
pty_terminal.spawn_shell()
server = terminal_core.StreamingServer(pty_terminal, "127.0.0.1:8099", config)
```

**Configuring TLS:**

```python
import par_term_emu_core_rust as terminal_core

# Create config
config = terminal_core.StreamingConfig()

# From separate certificate and key files
config.set_tls_from_files("cert.pem", "key.pem")

# Or from combined PEM file
config.set_tls_from_pem("combined.pem")

# Check TLS status
print(f"TLS enabled: {config.tls_enabled}")  # True

# Disable TLS if needed
config.disable_tls()

# Use config with server
pty_terminal = terminal_core.PtyTerminal(80, 24)
pty_terminal.spawn_shell()
server = terminal_core.StreamingServer(pty_terminal, "0.0.0.0:8099", config)
server.start()

# Clients must now use wss://host:8099/ws
```

**Setting an API Key:**

```python
import par_term_emu_core_rust as terminal_core

# Via constructor
config = terminal_core.StreamingConfig(api_key="my-secret-key")

# Or via setter
config = terminal_core.StreamingConfig()
config.api_key = "my-secret-key"

# Allow API key in query parameter (disabled by default for security)
config.allow_api_key_in_query = True

# Check if API key is set
if config.api_key:
    print("API key configured")

# Create server with API key protection
pty_terminal = terminal_core.PtyTerminal(80, 24)
pty_terminal.spawn_shell()
server = terminal_core.StreamingServer(pty_terminal, "127.0.0.1:8099", config)
server.start()

# Clients must authenticate via:
#   - Header: Authorization: Bearer my-secret-key
#   - Header: X-API-Key: my-secret-key
#   - Query:  ws://localhost:8099/ws?api_key=my-secret-key
```

### Configuration

**StreamingConfig:**

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `max_clients` | usize | 1000 | Maximum concurrent client connections |
| `send_initial_screen` | bool | true | Send screen snapshot on connect |
| `keepalive_interval` | u64 | 30 | Ping interval in seconds (0=disabled) |
| `default_read_only` | bool | true | New clients read-only by default (set false to restore client write access) |
| `enable_http` | bool | false | Enable HTTP static file serving (requires Axum) |
| `web_root` | String | "./web_term" | Web root directory for static files |
| `initial_cols` | u16 | 0 | Initial terminal columns for sessions the server creates (0 = use the terminal's current size). A Python `StreamingServer` wraps an existing `PtyTerminal`, so it has no effect there |
| `initial_rows` | u16 | 0 | Initial terminal rows (0=use terminal's current size) |
| `tls` | Option\<TlsConfig\> | None | TLS configuration for HTTPS/WSS (see [TLS Configuration](#tlsssl-configuration)). Uses rustls for cross-platform compatibility |
| `http_basic_auth` | Option\<HttpBasicAuthConfig\> | None | HTTP Basic Authentication for web frontend protection (username + password/hash) |
| `max_sessions` | usize | 10 | Maximum concurrent terminal sessions |
| `session_idle_timeout` | u64 | 900 | Idle session timeout in seconds (0=never timeout) |
| `presets` | HashMap | {} | Shell presets: name → command mapping |
| `max_clients_per_session` | usize | 0 | Maximum clients per session (0=unlimited) |
| `input_rate_limit_bytes_per_sec` | usize | 1048576 | Input rate limit in bytes/sec (0=unlimited) |
| `enable_system_stats` | bool | false | Enable system resource statistics (CPU, memory, disk, network). The library serves them on `/stats` (needs `enable_http`). Only the `par-term-streamer` binary also broadcasts them to terminal clients |
| `system_stats_interval_secs` | u64 | 5 | System stats collection interval in seconds |
| `api_key` | Option\<String\> | None | API key for authenticating API routes (`/ws`, `/sessions`, `/stats`). Accepted via `Authorization: Bearer <key>`, `X-API-Key: <key>` header, or `?api_key=<key>` query param. When both API key and Basic Auth are configured, either satisfies auth. Static files remain unprotected so the web frontend loads without auth, except that with Basic Auth on the pages (`/` and `*.html`) require a login. An empty key is refused at startup |
| `allow_api_key_in_query` | bool | false | Allow API key authentication via query parameter (?api_key=...). Disabled by default because query params are logged by proxies/firewalls, saved in browser history, and leaked via Referer headers. |
| `allowed_origins` | Option\<Vec\<String\>\> | None | Allowed browser `Origin` values for WebSocket/CORS requests (CSRF defense, SEC-005). `None` applies the default policy: loopback and non-browser clients allowed, remote browser origins rejected. |
| `kitty_file_media` | FileMediaMode / str | `"temp_only"` | Kitty graphics file-media gate applied to sessions the server creates: `off` \| `temp_only` \| `all` — see [SECURITY.md](SECURITY.md#kitty-graphics-protocol-file-transmission) |

**Python Example:**
```python
config = terminal_core.StreamingConfig(
    max_clients=100,
    send_initial_screen=True,
    keepalive_interval=30,
    default_read_only=True,
    initial_cols=120,
    initial_rows=40,
)

server = terminal_core.StreamingServer(pty_terminal, addr, config)
```

**Rust Example:**
```rust
use par_term_emu_core_rust::streaming::{
    HttpBasicAuthConfig, StreamingConfig, StreamingServer, TlsConfig
};
use std::sync::{Arc, Mutex};

let config = StreamingConfig {
    max_clients: 100,
    send_initial_screen: true,
    keepalive_interval: 30,
    default_read_only: true,
    enable_http: true,
    web_root: "./web_term".to_string(),
    initial_cols: 120,
    initial_rows: 40,
    tls: None, // Or Some(TlsConfig::from_files("cert.pem", "key.pem")?)
    http_basic_auth: Some(HttpBasicAuthConfig::with_password(
        "admin".to_string(),
        "secret".to_string(),
    )), // Or None for no auth
    api_key: Some("my-secret-key".to_string()), // Or None for no API key auth
    allow_api_key_in_query: false, // Set to true to allow ?api_key= in URL (not recommended)
    ..Default::default()
};

let server = StreamingServer::with_config(terminal, addr, config);
```

## Web Frontend

### Technology Stack

**Core Dependencies:**
- **Next.js** 16.4+ - React framework with App Router (configured for static export)
- **React** 19.3+ - UI library
- **TypeScript** 7 - Type safety
- **Tailwind CSS** 4.3+ - Utility-first styling

**Protocol Buffers:**
- **@bufbuild/protobuf** 2.16+ - Protocol Buffers runtime for binary message encoding/decoding
- **@bufbuild/buf** 1.73+ - Buf CLI for proto code generation
- **pako** 3.0+ - Zlib compression/decompression for large messages (> 256 bytes)

**Terminal Components:**
- **@xterm/xterm** 6.0+ - Terminal emulator core with VT sequences support
- **@xterm/addon-fit** 0.11+ - Auto-sizing addon for responsive layouts
- **@xterm/addon-webgl** 0.19+ - Hardware-accelerated WebGL renderer (60 FPS)
- **@xterm/addon-web-links** 0.12+ - Clickable URLs in terminal output
- **@xterm/addon-unicode11** 0.9+ - fallback width tables; the page registers its own provider (`lib/unicode-widths.ts`), which counts widths as the server's terminal does

### Setup and Development

**Quick Start (Using Makefile):**
```bash
# Install dependencies
make web-install

# Run development server
make web-dev

# Build static export and copy to web_term/ directory
make web-build-static

# Clean build artifacts
make web-clean
```

**Manual Setup:**
```bash
cd web-terminal-frontend

# Install dependencies
npm install

# Development server (binds to 127.0.0.1:3000)
npm run dev

# LAN/mobile testing: opt in to binding all interfaces
npx next dev -H 0.0.0.0

# Production build (creates Next.js server build)
npm run build
npm run start

# Static export build (creates static HTML/JS in 'out' directory)
npm run build  # Next.js configured with output: 'export'
```

**Mobile Development Testing:**
```bash
# Start dev server (binds to all interfaces)
npm run dev

# Access from mobile device on same network:
# http://<your-computer-ip>:3000
# Example: http://192.168.1.100:3000
```

**Project Structure:**
```text
web-terminal-frontend/
├── app/
│   ├── globals.css       # Global styles and Tailwind
│   ├── layout.tsx        # Root layout with fonts
│   └── page.tsx          # Main page component
├── components/
│   └── Terminal.tsx      # Terminal component with xterm.js
├── lib/
│   └── proto/
│       └── terminal_pb.ts  # Generated Protocol Buffers types
├── buf.gen.yaml          # Buf code generation config
├── next.config.js        # Next.js configuration
├── tailwind.config.ts    # Tailwind configuration
└── package.json          # Dependencies
```

**Regenerating Protocol Buffers:**
```bash
# After modifying proto/terminal.proto
cd web-terminal-frontend
npm run proto:generate
```

**Component Overview:**

- `web-terminal-frontend/app/page.tsx`: Main application UI with connection controls and status indicator
- `web-terminal-frontend/components/Terminal.tsx`: xterm.js integration with binary WebSocket handling, mouse/focus/paste forwarding
- `web-terminal-frontend/lib/protocol.ts`: Message encoding/decoding with helper factories (`createInputMessage`, `createResizeMessage`, `createPingMessage`, `createRefreshMessage`, `createMouseMessage`, `createFocusMessage`, `createPasteMessage`, `createSubscribeMessage`)
- `web-terminal-frontend/lib/proto/terminal_pb.ts`: Generated Protocol Buffers types (from `proto/terminal.proto`)
- `web-terminal-frontend/next.config.js`: Configures Next.js for static export (`output: 'export'`)

### Mobile Support

The web frontend is fully responsive and optimized for mobile devices:

**Server sizes:** the frontend refuses a server-sent size above 1000x500, the limit a client may request, and logs one warning. The standalone server holds `--size`, `--cols`, `--rows` and `--use-tty-size` to the same limit.

**Responsive Features:**

| Feature | Mobile | Tablet | Desktop |
|---------|--------|--------|---------|
| Font Size | 4-5px | 6-10px | 14px |
| Scrollback | 500 lines | 500 lines | 1000 lines |
| Cursor Blink | Disabled | Disabled | Enabled |
| UI Controls | Hideable | Hideable | Always visible |

**Adaptive Font Sizing:**
```typescript
// Font size automatically adjusts based on screen dimensions
const getResponsiveFontSize = (): number => {
  const width = window.innerWidth;
  const height = window.innerHeight;
  const minDim = Math.min(width, height);

  if (minDim < 500) {
    // Phone: use height-based sizing for landscape
    return height < width ? (height < 400 ? 4 : 5) : 4;
  }
  if (minDim < 768) return 6;    // Small tablets
  if (width < 1024) return 10;   // Tablets
  return 14;                      // Desktop
};
```

**Mobile-Specific Optimizations:**
- **Hideable Header/Footer**: Toggle button to maximize terminal space on small screens
- **Touch Support**: Tap terminal to activate mobile keyboard
- **Orientation Handling**: Automatic refit on orientation change
- **Battery Savings**: Cursor blink disabled on mobile devices
- **Reduced Scrollback**: 500 lines vs 1000 to conserve memory

**Auto-Reconnect:**
- Exponential backoff: 500ms → 1s → 2s → 4s → 5s (max)
- Infinite retry with cancel button
  - Exception: when the server refuses with `session_refused` because the session id is invalid (`invalid session id`, or `session id is not valid or out of range`), or because the pane of a `pane-N` session does not exist, the page stops retrying and reports the session as ended. A manual connect still dials
- Connection state preserved across reconnects

**UI Toggle:**
```text
┌─────────────────────────────────┐
│ [Header - WebSocket URL input]  │  ← Hideable
├─────────────────────────────────┤
│                                 │
│         Terminal Area           │  ← Expands when controls hidden
│                                 │
├─────────────────────────────────┤
│ [Footer - Links]                │  ← Hideable
└─────────────────────────────────┘
         [▼] Toggle Button          ← Always visible
```

**React StrictMode Compatibility:**
The terminal component handles React's StrictMode double-invocation pattern by preserving the xterm.js instance across the unmount/remount cycle, preventing duplicate terminals in the DOM.

### Theme System

There are **two separate theme systems** in the web frontend:

1. **Terminal Emulator Theme** - ANSI colors sent from the server (see below)
2. **UI Chrome Theme** - Status bar, buttons, containers (editable CSS file)

#### UI Chrome Theme (Customizable Without Rebuild)

The UI chrome colors are defined in `theme.css`, which is **not bundled** during build. You can edit this file after deployment without rebuilding:

**Location:** `web_term/theme.css` (after static build)

```css
:root {
  --terminal-bg: #0a0a0a;      /* Main background */
  --terminal-surface: #1a1a1a; /* Status bar, cards */
  --terminal-border: #2a2a2a;  /* Borders */
  --terminal-accent: #3a3a3a;  /* Scrollbar, accents */
  --terminal-text: #e0e0e0;    /* Primary text */
}
```

To customize: Edit the file and refresh the page. No rebuild required.

#### Terminal Emulator Theme (Server-Controlled)

The server can send color theme information to clients on connection:

**Theme Structure:**
```typescript
interface ThemeInfo {
  name: string;
  background: [number, number, number];
  foreground: [number, number, number];
  normal: [
    [number, number, number],  // 0: black
    [number, number, number],  // 1: red
    [number, number, number],  // 2: green
    [number, number, number],  // 3: yellow
    [number, number, number],  // 4: blue
    [number, number, number],  // 5: magenta
    [number, number, number],  // 6: cyan
    [number, number, number],  // 7: white
  ];
  bright: [
    [number, number, number],  // 8: bright black
    // ... 9-15: bright variants
  ];
}
```

**Client-Side Theme Application:**
```typescript
// Received in connected message
const applyTheme = (theme: ThemeInfo) => {
  xtermRef.current.options.theme = {
    background: rgbToHex(theme.background),
    foreground: rgbToHex(theme.foreground),
    black: rgbToHex(theme.normal[0]),
    red: rgbToHex(theme.normal[1]),
    // ... map all 16 colors
  };
};
```

## Protocol Specification

The protocol is defined in `proto/terminal.proto`. Messages use Protocol Buffers (protobuf) binary encoding with a 1-byte compression header, processed by the `prost` library in Rust and `@bufbuild/protobuf` in TypeScript.

### Server Messages (ServerMessage oneof)

| Message | Fields | Description |
|---------|--------|-------------|
| `output` | `data: bytes`, `timestamp?: uint64`, `damage?: DamageRange[]`, `damage_generation?: uint64` | Terminal output data (the timestamp is never populated; see the note below the table). `damage` is a list of `{start_row, end_row}` — 0-based, inclusive, viewport-relative, ascending, non-overlapping — the rows those `data` bytes changed relative to the pane’s previous state. Absent damage fields (both keys missing) mean `“unknown — full scan”`; `damage_generation` present with an empty `damage` list means the chunk changed no viewport row. A chunk whose change cannot be expressed compactly (scroll, alternate-screen switch, RIS, resize, snapshot restore) carries ranges covering the whole viewport — the complete-coverage form; there is no sentinel variant. Clients may always ignore the fields and full-scan. Damage flows end-to-end from the pane terminal’s tracker through `%pane-damage` (docs/MUX.md “Notifications”); mux-backed mirrors attach it when the daemon supplied it, and any chunk without damage information flushes with the fields absent |
| `resize` | `cols: uint32`, `rows: uint32` | Terminal size changed. A client must send `refresh` after applying it: a screen built from `initial_screen` or `refresh` carries no soft-wrap marks and may reflow differently |
| `title` | `title: string` | Terminal title changed. Also sent right after `connected` when the session already has a title; empty means none |
| `connected` | `cols`, `rows`, `initial_screen?: bytes`, `session_id: string`, `theme?: ThemeInfo`, `badge?: string`, `faint_text_alpha?: float`, `cwd?: string`, `cwd_hostname?: string`, `cwd_is_local?: bool`, `modify_other_keys?: uint32`, `client_id?: string`, `readonly?: bool`, `pointer_shape?: string`, `graphics: InlineImageFrame[]`, `pane_create_allowed?: bool`, `pane_resize_reflow?: bool`, `cell_borders?: CellBorderUpdate`, `drop_cell_supported?: bool` | Connection established. The `cwd` fields are set only for mux-backed sessions and by embedders that call `set_accept_osc7(true)`. `pane_create_allowed` is the server's opt-in answer (`--allow-pane-create` AND a writable connection): present means a modern server (a `pane_create_request` is admitted when true and refused with `pane_create_read_only`/`pane_create_disabled` when false), absent means a pre-feature server. The cwd fields carry the pane's working directory and its locality: `cwd` is the daemon's known pane path (OSC 7 → child kernel cwd → spawn floor), `cwd_hostname`/`cwd_is_local` report the OSC 7 host and its SEC-128 locality verdict; `cwd_hostname`/`cwd_is_local` report the OSC 7 host and its SEC-128 locality verdict; both absent on pre-feature servers. `pane_resize_reflow` (ENH-045) reports the session terminal's resize mode — `true` when mux panes run `[daemon] xterm-resize-reflow` and the session mirror locked onto it (a mirroring client reflows identically), `false` = classic visible-screen-only reflow, absent = a pre-0.84 server. `drop_cell_supported` says whether `drop_col` and `drop_row` on `upload_commit` are honoured: `true` only when this streamer and its par-mux daemon both support them and the connection may write. `false` or absent means unsupported, so a client that wants the pane to get a drop report sends it as input itself. A daemon restart ends the session, and the next `connected` carries the new answer. Colors a program set with OSC 4, 10, 11 and 12 follow the screen in `initial_screen` and `refresh` content as those sequences; a host theme is not sent. A `refresh` and a lag resync first reset the viewer's colors with OSC 104 and 110 to 112. A mux mirror takes the colors set before it was created from its par-mux daemon; an older daemon does not name them, and the mirror then lacks them. |
| `refresh` | `cols`, `rows`, `screen_content: bytes` | Full screen content. It restores input modes, origin mode, the scroll region and the cursor. The content always starts with OSC 104 and sets each input mode that is on, and no sequence for one that is off (the client's reset turns those off), so a client takes its input modes from the content and not from earlier `mode_changed` messages. It drops the oldest scrollback lines to keep the snapshot within 1 MiB; the visible screen is always sent whole. It carries the keyboard state: the Kitty keyboard flags with their stack (at most the 16 newest entries), pushed so the program's `CSI < u` brings back the flags below, and `modifyOtherKeys`. A join and a lag resync carry the same. While the alternate screen is shown the content also carries the main screen's Kitty keyboard flags and stack, ahead of the screen restore, and Sixel display mode (`CSI ? 80 h`) and the DECSACE stream extent (`CSI 1 * x`) are included when on. A client resets its terminal before applying the content, and first writes `ESC \` to end an open sequence: `CAN` does not end a Kitty APC. An `inline_image` frame follows for each image stored on the current screen, oldest first and within the connect replay caps, to a viewer that takes the `Graphics` event: the client resets on a refresh, so draw them after the screen |
| `cursor` | `col: uint32`, `row: uint32`, `visible: bool` | Cursor position |
| `bell` | (none) | Bell event |
| `cwd_changed` | `old_cwd?: string`, `new_cwd: string`, `hostname?: string`, `username?: string`, `is_local?: bool`, `timestamp?: uint64` | Working directory changed (OSC 7), sent by mux-backed sessions and by embedders that call `set_accept_osc7(true)`, never by `par-term-streamer` shell sessions; `is_local` is the SEC-128 locality verdict of the reported host, absent on pre-feature servers. A lag resync repeats the current directory without `old_cwd` and `timestamp` |
| `trigger_matched` | `trigger_id: uint64`, `row: uint32`, `col: uint32`, `end_col: uint32`, `text: string`, `captures: string[]`, `timestamp: uint64` | Trigger pattern matched |
| `action_notify` | `trigger_id: uint64`, `title: string`, `message: string` | Trigger action: notification |
| `action_mark_line` | `trigger_id: uint64`, `row: uint32`, `label?: string`, `color?: Color` | Trigger action: mark line |
| `mode_changed` | `mode: string`, `enabled: bool` | Terminal mode changed (cursor visibility, mouse tracking, etc.) |
| `graphics_added` | `row: uint32`, `format?: string` | Graphics/image added (Sixel, iTerm2, Kitty) |
| `hyperlink_added` | `url: string`, `row: uint32`, `col: uint32`, `id?: string` | Hyperlink added (OSC 8) |
| `user_var_changed` | `name: string`, `value: string`, `old_value?: string` | User variable changed (OSC 1337 SetUserVar or a trigger's `set_variable` action) |
| `progress_bar_changed` | `action: string`, `id: string`, `state?: string`, `percent?: uint32`, `label?: string` | Named progress bar changed (OSC 934). One `set` per held bar is also sent right after `connected` |
| `badge_changed` | `badge?: string` | Badge text changed: OSC 1337 SetBadgeFormat, or a change to something the format reads, such as the title, a user variable or the size. On a mux session a user title (`select-pane -T`) is the title the badge shows |
| `selection_changed` | `start_col?: uint32`, `start_row?: uint32`, `end_col?: uint32`, `end_row?: uint32`, `text?: string`, `mode: string`, `cleared: bool` | Selection state changed |
| `clipboard_sync` | `operation: string`, `content: string`, `target?: string` | Clipboard content sync (OSC 52). Sent to the session when a viewer sets the clipboard (`operation` `set`) and to the asking viewer as the reply to a get (`get_response`). A program's OSC 52 is not reported by it but stays in the output |
| `shell_integration_event` | `event_type: string`, `command?: string`, `exit_code?: int32`, `timestamp?: uint64`, `cursor_line?: uint64` | Shell integration marker (FinalTerm OSC 133) |
| `system_stats` | `cpu?, memory?, disks[], networks[], load_average?, hostname?, os_name?, os_version?, kernel_version?, uptime_secs?, timestamp?` | System resource statistics (requires `--enable-system-stats`) |
| `zone_opened` | `zone_id: uint64`, `zone_type: string`, `abs_row_start: uint64` | Zone opened (prompt, command, or output block started) |
| `zone_closed` | `zone_id: uint64`, `zone_type: string`, `abs_row_start: uint64`, `abs_row_end: uint64`, `exit_code?: int32` | Zone closed (prompt, command, or output block ended) |
| `zone_scrolled_out` | `zone_id: uint64`, `zone_type: string` | A zone left the scrollback, or a program deleted all of its lines |
| `environment_changed` | `key: string`, `value: string`, `old_value?: string` | Environment variable changed |
| `remote_host_transition` | `hostname: string`, `username?: string`, `old_hostname?: string`, `old_username?: string` | Remote host transition detected |
| `sub_shell_detected` | `depth: uint64`, `shell_type?: string` | Sub-shell detected |
| `semantic_snapshot` | `snapshot_json: string` | Semantic snapshot of terminal state (JSON-encoded) |
| `file_transfer_started` | `id: uint64`, `direction: string`, `filename?: string`, `total_bytes?: uint64` | File transfer started (download or upload) |
| `file_transfer_progress` | `id: uint64`, `bytes_transferred: uint64`, `total_bytes?: uint64` | File transfer progress update |
| `file_transfer_completed` | `id: uint64`, `filename?: string`, `size: uint64` | File transfer completed successfully |
| `file_transfer_failed` | `id: uint64`, `reason: string` | File transfer failed |
| `upload_requested` | `format: string` | Upload requested by terminal application |
| `error` | `message: string`, `code?: string` | Error occurred. Not always fatal: after `input_dropped`, `payload_too_large` or `read_only` the connection stays open |
| `shutdown` | `reason: string` | Server shutting down |
| `pong` | (none) | Keepalive response |
| `screen_cleared` | `include_scrollback: bool`, `lines_dropped: u64`, `screen_top_row: u64`, `alternate: bool` | Screen cleared (ED 2J), or scrollback cleared with the screen kept (ED 3J, `include_scrollback` true). The counts are the scrollback length and the screen's first absolute row before a scrollback clear; both are 0 when the history was kept, or from a server that does not send them. `alternate` is true when the alternate screen was erased; it is false for the main screen, for a scrollback clear, and from a server that does not send it |
| `agent_roster` | `agents: AgentEntry[]` | Full agent roster snapshot (pane-id ascending), pushed once per client connect in mux-backed sessions |
| `agent_state_changed` | `agent?: AgentEntry`, `released: bool` | Roster delta: upsert `agent`, or remove it when `released` is `true` |
| `mux_tree_snapshot` | `workspaces: MuxTreeWorkspace[]` | Full par-mux tree snapshot (every workspace, session, window and pane). Pushed on connect and after every structural change in mux-backed servers; also the reply to `mux_tree_request`. See [Mux tree metadata](#mux-tree-metadata) |
| `pane_process_state` | `pane_id: string`, `state: string`, `exit_code?: int` | A mirrored pane's process lifecycle transition: `state` is `running` \| `exited`, `exit_code` rides only with `exited` when the daemon read the status. Sent to the pane's session viewers on the transition and to every connecting viewer as the current state. See [Pane process lifecycle](#pane-process-lifecycle) |
| `cell_borders` | `sets: CellBorderSetEntry[]`, `rows: CellBorderRow[]` | Cell border snapshot: the border table entries the viewer may not hold and every bordered screen and scrollback row, replacing its whole border state. Sent after the `refresh` reply (to a connection that declared `cell_border_support`), after the in-band screen restore of a lag resync, and as the direct reply to a fresh `cell_border_support` declaration. See [Cell Borders](#cell-borders) |
| `cell_border_rows` | `sets: CellBorderSetEntry[]`, `rows: CellBorderRow[]` | Cell border row updates, following the `output` frames they describe: each listed row replaces that row's borders (a row with no runs clears it), and `sets` defines the border sets the stream has not defined yet. See [Cell Borders](#cell-borders) |
| `pane_created` | `correlation_id: string`, `session_id: string`, `window_id: string`, `pane_id: string` | Reply to `pane_create_request` on success: the new default-shell window and its single pane, with the request's correlation id echoed. Opt-in server-side (`--allow-pane-create`, default off); daemon refusals arrive as the error message with codes `pane_create_disabled` / `pane_create_read_only` / `pane_create_no_daemon` / `pane_create_failed`. See [Mux tree metadata](#mux-tree-metadata) |
| `pointer_shape_changed` | `shape?: string` | Pointer shape changed (OSC 22); absent = the client's own pointer applies |
| `inline_image` | `image_id: uint64`, `pane_id?: uint32`, `format: string`, `width: uint32`, `height: uint32`, `data: bytes`, `col: uint32`, `row: uint32`, `pane?: string`, `cols?: uint32`, `rows?: uint32` | One image frame a pane app placed (OSC 1337, Sixel, or Kitty), placed at its stored cell; subscription-gated under the Graphics event. See [Inline Images](#inline-images) |
| `upload_started` | `upload_id: uint64` | A client upload began staging daemon-side; `upload_id` keys the matching `upload_finished` |
| `upload_finished` | `upload_id: uint64`, `path?: string`, `error?: string` | An upload settled: committed (`path` = the bracket-pasted file), or failed/aborted (`error`; only a commit that fails while pasting the path, after the file was sealed, leaves the file in place and names it in the message; a commit of an incomplete upload aborts it and deletes its file; a commit that times out cannot name a file). Sent to the uploading session only |

`AgentEntry` fields: `pane_id` (par-mux pane `%N`), `agent`, `state`, `source` (`hook`, `self` for the pane's own report through the `report-state` verb, or `scrape`), `reason` (decoded blocked reason, empty when none), `workspace` (par-mux workspace id from the roster row's `ws=` token, empty when unknown), `project` (host-probe-attributed project from the roster row's `host_telemetry` token, empty when unattributed), and `pane_label` (the pane's effective title from the watcher's one bounded `list-panes -F '#{pane_id} #{pane_title}'` query, refreshed by `%pane-title-changed` pushes, empty when none is set). The v0.72 activity/presence stats ride the entry additively: `last_activity_at` (unix ms of the pane's last processed output read or accepted hook report), `last_report_at` (unix ms of the last accepted hook report; scrape classification never sets it), `last_input_at` (unix ms of the last CLIENT-sent keystroke or paste — the human-presence clock), `viewer_count` (attached clients whose focused window shows the pane), `last_viewed_at` (unix ms a viewer last held the pane; live while viewed, frozen at the last viewer's leave), `cpu_ms` (cumulative CPU milliseconds of the pane's child process tree), and `stalled` (`working` with no activity for the daemon's stall window). All timestamps are `0` and `viewer_count`/`cpu_ms` are `0` when the daemon pre-dates the token or the value is absent — absent beats guessed. Both roster messages are always sent — event subscriptions do not filter them. State-change deltas carry a full entry per pane, enriched from the watcher's cache: a pane the watcher has already fetched keeps its last known `project`, `pane_label`, and activity/presence stats on every upsert, because the wire push itself is identity-only (the state push carries none of those tokens, so the fetched values hold until the next full snapshot refetches them). The one cold-cache case is a pane first seen via a state push between full snapshots — its first delta carries the push's bare (empty) label and project until the next full `agent_roster` snapshot refills the cache (any telemetry push or watcher reconnect triggers a refetch). A watcher that (re)connects always sends a fresh full snapshot before it streams any delta, so a restarted watcher never sends stale cached labels. Clients therefore do not need to special-case upserts to preserve cached title/project values. Enrichment behavior is pinned by `state_deltas_enrich_from_the_cache_and_first_seen_panes_send_bare`.

`output` frames carry no `timestamp` today. The field is reserved in the schema (proto field 2, Unix epoch milliseconds) but is never populated: standalone PTY sessions and mux-backed pane mirrors feed the same batching broadcaster (`output_broadcaster_loop`), and every frame it emits — batch-window flushes, size-cap flushes, and shutdown drains alike — leaves the field absent (the JSON key is omitted, the protobuf field unset). There is no capture-versus-send-time distinction to draw yet; a latency harness that needs transport-only delay cannot derive it from `output` frames and would need a ping/echo-style control message instead. Population behavior is pinned by `output_broadcaster_frames_carry_no_timestamp`.

`output` damage is batch-merged (card 01a19ca4): the broadcaster groups chunks on its 16 ms window, and a batch flushes with damage fields only when EVERY chunk in the batch carried them — the generation is the maximum and the ranges the sorted, coalesced union (every row any chunk changed is claimed; no clean row is). One damage-less chunk in a batch drops the fields for the whole frame, the conservative direction. Merge behavior is pinned by `output_batch_damage_merges_union_max_generation_and_a_plain_chunk_poisons`.

#### Ordering and limits a viewer sees

- A session's `shutdown` follows the output queued before it. The server waits at most 150 ms for output still on its way.
- A viewer that joins while its session closes, or lags past the `shutdown` message, still receives it, and the socket then closes.
- On mux-backed and shell sessions, an `inline_image` follows the output that placed it, and `mode_changed`, `title`, `badge_changed`, `pointer_shape_changed` and `bell` follow their output batch.
- On mux-backed sessions, output after a layout change waits for the pane's new size. If the reply is lost, it waits about 1 s, or less once 512 lines are held.
- A mux mirror waits 5 ms for a chunk's damage report. A later report leaves the frame without damage fields, so the client has to scan the whole screen.
- A screen frame (connect, resync or pane switch) that would be too large for the decoder loses its oldest history. The visible screen stays.
- A lag resync on a mux-backed session and on a `par-term-streamer` shell session also sends `title`, `badge_changed`, `pointer_shape_changed` and, when a directory is known, `cwd_changed`, to a viewer that takes their events. It also sends `progress_bar_changed`: a `remove_all`, then one `set` per held bar.
- A session keeps at most 64 MiB of large image payloads for viewers that have not read them. A viewer further behind misses the older images.

### Inline Images

`inline_image` carries one decoded image frame — the pixels behind a `graphics_added` announce. `GraphicsAdded` events surface the placement's store id (`image_id`) instead of a bare row, and the streamer fetches that id from the pane's graphics store and emits the announce plus the frame. The frame rides the `Graphics` event subscription; the payload is capped at `MAX_INLINE_IMAGE_BYTES` (8 MiB) at both wire boundaries, and an oversize store graphic is logged and skipped, never truncated. In mux-backed sessions the pane's own raw `%output` decodes on each session's mirror terminal, and the mirror's `GraphicsAdded` becomes an announce plus a frame tagged with the pane id (`pane_id`) and the serving pane's session-style id (`pane`, `pane-N`; the announce carries `pane` too). A per-mirror sent-set guarantees a graphic streams once, not on every status poll. A late joiner gets the frames too: the connect handshake's `Connected.graphics` replays every graphic in the store (cap-checked; oversize logged and skipped) with its cell position, so a client connecting after the fact renders the images already on screen. Replayed frames carry no numeric `pane_id`; mux-backed sessions stamp each frame's `pane` from the mirror factory's graphics-id attribution map, and a `workspace-active` re-seed replaces the tags of the frames it re-seeds with the new pane.

**Display size.** A placement with a requested size (Kitty `c=`/`r=`, iTerm2 `width=`/`height=`) also carries `cols` and `rows`: the cells the picture still fills, starting at `col`, `row`. A client stretches the frame's pixels over those cells, and cuts both in the same proportion when they run past its last row. Both fields are absent for an image drawn at its pixel size, and a client that does not know them draws every image that way.

Rendering is the client's call: the web frontend re-materializes an `rgba` frame as the iTerm2 sequence the xterm ImageAddon already decodes, and a Rust/Python mirror can ingest the frame into its own emulator's graphics machinery (`streaming::apply_inline_image`).

**Mux pane resizes.** The daemon reports a resize after applying it, so pane output can reach the mirror on the other side of the resize. Once no resize has followed for 100 ms (at most 500 ms into a drag), the mirror asks the daemon for the pane's screen. If it differs from the mirror's, viewers receive a full reset, that screen and its inline images again: their selection and scroll position are lost, and their scrollback is replaced by the pane's. If it is the same, viewers receive nothing further, except after a width change under an image: a viewer's terminal may wrap differently there, so they are reset too. A daemon older than the replay stamp is not asked.

A viewer who joins while the alternate screen is up gets the main screen's images when the program leaves it.

The connect handshake's replay is bounded: NEWEST graphics seed first — the ones likeliest still on screen — and the walk stops at the first frame that would bust either bound, `MAX_CONNECT_REPLAY_FRAMES` (24) or `MAX_CONNECT_REPLAY_BYTES` (8 MiB aggregate frame payload, never more than the single-frame cap); the skipped tail is logged, never truncated. The values live in SECURITY.md's [caps table](SECURITY.md#resource-limits-reference).

The replies to `refresh` and the lag resync replay the stored images the same way, oldest first, so a client that rebuilds its screen gets its pictures back.

**Inline images are output-only over the streaming path; input is the upload pipeline.** The streamer never accepts image data for pane input, and the mux daemon never injects escape sequences carrying bytes into pane input: an OSC 1337 `File=` sequence written into a pane would be indistinguishable from the pane's own app sending an image, and every pane app would need to opt in to receive one. The input half is the control-verb pipeline documented in [MUX.md — Client uploads](MUX.md#client-uploads): a client sends `upload_begin`/`upload_chunk`/`upload_commit`/`upload_abort` (chunk payload capped at `MAX_UPLOAD_CHUNK_BYTES`, 64 KiB — an over-cap chunk is refused with `upload_finished.error` and the connection stays up), the daemon stages the bytes in bounded spool storage, and commit materializes the file and bracket-pastes its PATH into the session's pane — never an injected escape sequence.

### Client Messages (ClientMessage oneof)

| Message | Fields | Description |
|---------|--------|-------------|
| `input` | `data: bytes` | Keyboard input |
| `resize` | `cols: uint32`, `rows: uint32` | Request terminal resize |
| `ping` | (none) | Keepalive ping |
| `refresh` | (none) | Request full screen refresh |
| `subscribe` | `events: EventType[]` | Subscribe to specific event types (filters server messages) |
| `mouse` | `col: uint32`, `row: uint32`, `button: uint32`, `shift: bool`, `ctrl: bool`, `alt: bool`, `event_type: string` | Mouse input (press/release/move/scroll). `button` is the raw SGR code space — see [Mouse, Focus, and Paste](#mouse-focus-and-paste) |
| `focus` | `focused: bool` | Window focus change (in/out) |
| `paste` | `content: string` | Paste content (auto-wrapped in bracketed paste when active) |
| `selection` | `start_col: uint32`, `start_row: uint32`, `end_col: uint32`, `end_row: uint32`, `mode: string` | Selection request (chars/line/block/word/clear). Any other mode is treated as `chars`, and `selection_changed` reports `chars` for it |
| `clipboard` | `operation: string`, `content?: string`, `target?: string` | Clipboard get/set request. A `set` whose text or target is over 1 MiB (`MAX_CLIPBOARD_SET_BYTES`) is dropped with an `error` of code `payload_too_large` |
| `snapshot_request` | `scope: string`, `max_commands?: uint32` | Request a semantic snapshot (scope: "visible", "recent", "full") |
| `upload_begin` | `filename: string`, `total_bytes: uint64` | Begin a chunked upload into the session's pane (mux-backed sessions); replies `upload_started`/`upload_finished`. See [MUX.md — Client uploads](MUX.md#client-uploads) |
| `upload_chunk` | `data: bytes` | One chunk (≤ `MAX_UPLOAD_CHUNK_BYTES`, 64 KiB); a rejected chunk aborts the upload daemon-side |
| `upload_commit` | `drop_col?: uint32`, `drop_row?: uint32` | Seal the staged file and bracket-paste its PATH into the pane; replies `upload_finished` with the path. A commit before the last chunk aborts the upload. The path is written behind all input the session accepted before the commit and ahead of input it accepts later. If the program has not read the earlier input within 10 s, the upload is aborted and `upload_finished.error` says so. For a file dropped on the pane, the two fields name its 1-based cell: a pane with drop-target reporting on (DECSET 2032) gets `CSI ? 2032 ; col ; row n` and the path in one write, so do not also send the report as input. Ignored with one field missing or 0, when the pane did not ask for reports, and when `connected` did not say `drop_cell_supported: true` |
| `upload_abort` | (none) | Abandon the staged upload (spool file deleted); replies `upload_finished` with `error: "aborted"` |
| `mux_tree_request` | (none) | Request the current par-mux tree snapshot; answered from the server's cache (no daemon round trip) with `mux_tree_snapshot` |
| `cell_border_support` | `features: string` | Declare the cell-border features this connection can draw, as the protocol's comma-separated feature list (`"pen,rect,half,center,palette,priority,style,round,outside,radius"`); empty withdraws the declaration. A fresh declaration of a session that holds borders is answered with a `cell_borders` snapshot. See [Cell Borders](#cell-borders) |
| `pane_create_request` | `correlation_id: string`, `session_id: string`, `name?: string` | Create one new default-shell window (a single new pane) in the daemon session named by `session_id` (`$N` or name). `name` (≤ 64 bytes, no control characters) names the created window via `new-window -n` — absent keeps the daemon default, violations are refused with `pane_create_failed`. Opt-in server-side (`--allow-pane-create`, default off); read-only connections are refused regardless of the flag. See [Mux tree metadata](#mux-tree-metadata) |

> **Note: protobuf names vs serde-JSON tags.** The tables above use the
> protobuf field/message names. The Rust types in `src/streaming/protocol/` (per-direction files re-exported from `mod.rs`)
> also derive serde `Serialize`/`Deserialize`, and their JSON `"type"` tags do
> **not** always match: variants without an explicit `#[serde(rename)]` use
> plain lowercase, dropping the underscores. JSON consumers must use the serde
> tags, not the protobuf names:
>
> | Protobuf name | serde-JSON `"type"` tag |
> |---|---|
> | `cwd_changed` | `cwdchanged` |
> | `trigger_matched` | `triggermatched` |
> | `action_notify` | `actionnotify` |
> | `action_mark_line` | `actionmarkline` |
> | `mode_changed` | `modechanged` |
> | `graphics_added` | `graphicsadded` |
> | `hyperlink_added` | `hyperlinkadded` |
> | `shell_integration_event` | `shell_integration` (explicit rename) |
>
> This table is the complete divergence list. Single-word names (`output`,
> `resize`, `bell`, `pong`) are identical in both forms, and every other
> multi-word name carries an explicit rename that preserves the underscores
> (`user_var_changed`, `zone_opened`, `file_transfer_started`, ...). The
> WebSocket wire protocol itself is protobuf — this divergence only affects
> code that serde-serializes `ServerMessage`/`ClientMessage` to JSON.
>
> **Python names.** The `type` strings of `encode_client_message`, `encode_server_message` and the decode functions differ from the protobuf names in four places:
>
> | Protobuf name | Python `type` |
> |---|---|
> | `focus` | `focus_change` |
> | `selection` | `selection_request` |
> | `clipboard` | `clipboard_request` |
> | `shell_integration_event` | `shell_integration` |

### ThemeInfo Structure

The theme information is sent from server to client during the `connected` message handshake:

```protobuf
message ThemeInfo {
  string name = 1;              // Theme name (e.g., "iterm2-dark")
  Color background = 2;         // Background color RGB
  Color foreground = 3;         // Foreground (text) color RGB
  repeated Color normal = 4;    // 8 normal ANSI colors (indices 0-7)
  repeated Color bright = 5;    // 8 bright ANSI colors (indices 8-15)
}

message Color {
  uint32 r = 1;  // Red component (0-255)
  uint32 g = 2;  // Green component (0-255)
  uint32 b = 3;  // Blue component (0-255)
}
```

**Implementation Notes:**
- The server sends the theme to clients via `ThemeInfo`
- A session without a theme of its own sends one named `terminal`, made of the default colours and palette the host configured on the terminal (`set_default_fg`, `set_default_bg`, `set_ansi_palette_color`), with built-in colours for the rest. Colours a program set are not part of it. A host that configured none sends no theme
- Client (xterm.js) applies the theme on connection for consistent colors
- Theme is synchronized across all connected clients

### Connection Flow

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: Client Initiates
    Connecting --> Connected: Server Accepts
    Connecting --> Error: Connection Failed

    Connected --> Streaming: Start Data Flow
    Streaming --> Streaming: Output/Input/Control
    Streaming --> Error: Network Error
    Streaming --> Disconnected: Close/Shutdown

    Error --> Disconnected: Cleanup
    Disconnected --> [*]

    note right of Connected
        Server sends:
        - connected message
        - initial screen
        - theme info
    end note

    note right of Streaming
        Bidirectional:
        - Terminal output
        - User input
        - Resize events
        - Mouse/Focus/Paste
        - Selection/Clipboard
        - Shell integration
        - Control messages
    end note
```

### Event Subscription

Clients can subscribe to specific event types to filter server messages and reduce bandwidth. By default, clients receive all events.

**EventType Values:**

| EventType | Value | Description |
|-----------|-------|-------------|
| `UNSPECIFIED` | 0 | Reserved |
| `OUTPUT` | 1 | Terminal output data |
| `CURSOR` | 2 | Cursor position updates |
| `BELL` | 3 | Bell events |
| `TITLE` | 4 | Title changes |
| `RESIZE` | 5 | Resize events |
| `CWD` | 6 | Working directory changes |
| `TRIGGER` | 7 | Trigger matches |
| `ACTION` | 8 | Trigger action results |
| `MODE` | 9 | Terminal mode changes |
| `GRAPHICS` | 10 | Graphics events |
| `HYPERLINK` | 11 | Hyperlink events |
| `USER_VAR` | 12 | User variable changes |
| `PROGRESS_BAR` | 13 | Progress bar changes |
| `BADGE` | 14 | Badge text changes |
| `SELECTION` | 15 | Selection changes |
| `CLIPBOARD` | 16 | Clipboard events |
| `SHELL` | 17 | Shell integration events |
| `SYSTEM_STATS` | 18 | System resource statistics |
| `ZONE` | 19 | Zone events (opened, closed, scrolled out) |
| `ENVIRONMENT` | 20 | Environment change events |
| `REMOTE_HOST` | 21 | Remote host transition events |
| `SUB_SHELL` | 22 | Sub-shell detection events |
| `SNAPSHOT` | 23 | Semantic snapshot events |
| `FILE_TRANSFER` | 24 | File transfer events (started, progress, completed, failed) |
| `UPLOAD_REQUEST` | 25 | Upload request events |
| `SCREEN_CLEARED` | 26 | Screen or scrollback cleared (ED 2J / ED 3J) |
| `POINTER_SHAPE` | 27 | Pointer shape changes (OSC 22) |

**Example (TypeScript):**
```typescript
import { EventType } from '@/lib/proto/terminal_pb';
import { createSubscribeMessage, encodeClientMessage } from '@/lib/protocol';

// Subscribe only to output, resize, and mode changes
const msg = createSubscribeMessage([
  EventType.OUTPUT,
  EventType.RESIZE,
  EventType.MODE,
]);
ws.send(encodeClientMessage(msg));
```

### Mouse, Focus, and Paste

The web frontend automatically handles mouse, focus, and paste events based on terminal mode state:

**Mouse Events:**
- The server syncs mouse state through `modeChanged` messages that carry the terminal's exact mode names — tracking: `mouse_x10` (DECSET 9), `mouse_normal` (1000), `mouse_button_event` (1002), `mouse_any_event` (1003); encoding: `mouse_sgr` (1006), `mouse_utf8` (1005), `mouse_urxvt` (1015). They arrive at connect time from the mode-sync block for already-active modes and live as the pane app sets or clears them. The bundled frontend applies them to xterm.js, which builds the reports itself and sends them as `Input` bytes. After a `refresh` it takes the input modes from the content, and re-applies the `modeChanged` ones only for an older server whose content does not start with OSC 104.
- Other clients may send `MouseInput` messages instead and let the server encode them
- `button` is the RAW SGR code: 0=left, 1=middle, 2=right, 3=none/release, with the motion bit 32 and the wheel bit 64 ORed on top (wheel up=64, wheel down=65). Send `press`/`release`/`scroll` verbatim. For `move`, send either the raw code (32 = left-drag motion, 35 = buttonless motion) or the logical button (0 = left-held, 3 = buttonless) — the server normalizes a `move` with an idempotent `| 32`, so both encode identically. A move with button 0 reports `<32;…M`; button 3 reports `<35;…M`.
- Modifiers: shift, ctrl, alt flags (the report ORs shift=4, alt=8, ctrl=16 into the SGR code)

**Focus Events:**
- When the server sends `modeChanged` with `mode: "focus_tracking"` and `enabled: true`, xterm.js reports focus changes as `Input` bytes. Other clients may send `FocusChange` messages

**Paste Events:**
- The frontend sends every paste as a `PasteInput` message, whatever the terminal mode. The server wraps it in bracketed paste sequences when that mode is on, and strips characters that could end the bracket early

### Cell Borders

The cell border protocol (`DCS 1 + b cell-border`, [VT_SEQUENCES.md](VT_SEQUENCES.md)) draws thin, styled
lines on the edges and centrelines of cells without spending a character position. A terminal that can
draw them stores an interned border set per cell; the application asks whether the terminal can with
`cell-border;q` and falls back to box-drawing characters when nothing answers.

The streaming server sends that state as data, not bytes. xterm.js exposes no per-cell attribute store
and its DCS handler cannot see the leading parameter, so a client cannot track the border pen through the
byte stream. The server owns the exact per-cell border state of its terminal, and sends it on a side
channel to viewers that declared `cell_border_support`; nothing is sent for a session without borders.

**Negotiation.** A client sends `cell_border_support` once after connecting, with the features it can draw.
The server answers the application's capability query for a session it owns while **any connected viewer
declares support**, with the features every declaring viewer can draw (the intersection), and withdraws
the answer when the last declaring viewer leaves (plan D13). Storing, once enabled, stays enabled, so the
terminal state stays faithful for a viewer that joins later. A viewer that cannot draw borders — or one that
joins after an application already detected support — shows that application without its borders; the layout
is intact because borders take no space. That is a documented degradation the server cannot prevent: the
application decided at query time. A declaration over `MAX_CELL_BORDER_PAYLOAD_BYTES` (256 bytes) is dropped.

For mux-backed sessions, the mirror stores borders but leaves replies to the daemon that owns the pane.
The mirror reports its viewers' common features on its control connection when the daemon supports the
command. Reports follow pane retargeting and are withdrawn when the connection closes. An idle mirror
can take up to one second to report a change. Retargeting sends a replacement border snapshot after the
screen restore, even if the new pane has no borders.

**The snapshot.** `Connected.cell_borders` carries the border table and every bordered screen and scrollback
row with `initial_screen`, read under the same lock. A `refresh` reply is followed by a `cell_borders` frame
(to a declaring viewer) because the refresh rebuilds the client's screen, a lag resync sends one after
its in-band screen restore, and a fresh `cell_border_support` declaration is itself answered with one —
a viewer that declares after connecting learns the session's table without ever sending a `refresh`.
`cell_borders` replaces the client's whole border state.

**Row updates.** After every `output` frame of a session that holds borders, the server sends
`cell_border_rows` with the rows the frame damaged and, because a cell's geometry reads its neighbours, the
rows above and below. Each listed row is a whole replacement of that row's borders: cells in no run have no
borders, and a row with no runs clears it. `sets` carries the border sets the stream has not defined yet —
including an id the server's table was compacted onto, so a stale table entry is corrected by value.

**Wire shape.**

```protobuf
message CellBorderColor   { string kind = 1; uint32 value = 2; }        // default_fg | rgb | palette | default_bg
message CellBorderStroke  { uint32 width = 1; CellBorderColor color = 2; bool centered = 3; bool above = 4; uint32 priority = 5; string style = 6; }
message CellBorderSet     { repeated CellBorderStroke strokes = 1; uint32 joints = 2; CellBorderColor outside = 3; uint32 radius = 4; }
message CellBorderSetEntry { uint32 id = 1; CellBorderSet set = 2; }
message CellBorderRun     { uint32 col = 1; uint32 len = 2; uint32 set = 3; }
message CellBorderRow     { sint32 row = 1; repeated CellBorderRun runs = 2; }
message CellBorderUpdate { repeated CellBorderSetEntry sets = 1; repeated CellBorderRow rows = 2; }
```

A set mirrors the protocol's set field for field: twelve strokes in segment-bit order, the eight joint flags as
a bit set (`1` `CORNER_TOP_LEFT` … `128` `CENTER_TOP_LEFT`), the outside colour, and the radius in 1/256 of the
cell width. `row` is viewport-relative and signed like `DamageRange` for the screen — `0` the top screen row —
with negative numbers for scrollback: `-1` is the line directly above the screen. A client stores a row at
`baseY + row` of its buffer once the bytes before it are applied, so a line keeps its key as the screen scrolls
it into scrollback; it shifts the key space when its scrollback evicts lines. Colours resolve at draw time
against the `ThemeInfo`: palette and default colours follow theme changes. A set that arrives with any other
stroke count than twelve, or a missing colour, draws nothing wrong (absent strokes, the default foreground).

**The bundled web client does not declare cell-border support and ignores unsolicited border
snapshots and row updates.** Its xterm.js renderer composites cell backgrounds and glyphs in the
same pass from the client's point of view. A canvas over the terminal can cover glyphs with
outside fills or below-text strokes, so border rendering is disabled. External viewers that
composite all three layers correctly can still negotiate the protocol. A web-only session does
not answer `cell-border;q`, so applications can fall back to box drawing. If another viewer
negotiates borders, the bundled client still shows the session without them.

## Usage Examples

### Quick Start: Complete Setup

**Easiest Setup (Download Prebuilt Frontend):**

```bash
# 1. Build the streaming server
make streamer-build-release

# 2. Download prebuilt web frontend from GitHub releases
./target/release/par-term-streamer --download-frontend

# 3. Run the server with HTTP enabled
./target/release/par-term-streamer --enable-http

# 4. Open browser to http://127.0.0.1:8099
```

**End-to-End Setup with HTTP Server (Build Frontend Locally):**

```bash
# 1. Build the static web frontend (requires Node.js)
make web-build-static

# 2. Build the streaming server
make streamer-build-release

# 3. Run the server with HTTP enabled
make streamer-run-http

# 4. Open browser to http://127.0.0.1:8099
```

The server will:
- Serve the web frontend at `http://127.0.0.1:8099/`
- Accept WebSocket connections at `ws://127.0.0.1:8099/ws`
- Stream the terminal session in real-time

**WebSocket-Only Setup (No HTTP):**

```bash
# 1. Build and run streaming server
make streamer-build-release
./target/release/par-term-streamer --port 8099

# 2. In another terminal, run web frontend development server
make web-dev

# 3. Open browser to http://localhost:3000
# 4. Enter WebSocket URL: ws://127.0.0.1:8099
```

### Rust Server

**Using the Standalone Binary:**
```bash
# Build the streaming server binary
make streamer-build-release

# Run with default settings
./target/release/par-term-streamer

# Or using Makefile shortcuts
make streamer-run          # Run with default settings
make streamer-run-http     # Run with HTTP static file serving enabled
make streamer-run-macro    # Run with macro playback demo
```

**Basic Standalone Server (Rust Code):**
```rust
use par_term_emu_core_rust::{
    pty_session::PtySession,
    streaming::{StreamingConfig, StreamingServer},
};
use parking_lot::Mutex;
use std::sync::Arc;
use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    // Create PTY session
    let pty_session = PtySession::new(80, 24, 10000);
    let terminal = pty_session.terminal();
    let pty_session = Arc::new(Mutex::new(pty_session));

    // Spawn shell
    {
        let mut session = pty_session.lock();
        session.spawn_shell()?;
    }

    // Create streaming server
    let config = StreamingConfig::default();
    let server = Arc::new(StreamingServer::with_config(
        terminal,
        "127.0.0.1:8099".to_string(),
        config
    ));

    // Start server (this blocks until shutdown)
    server.start().await?;

    Ok(())
}
```

**With Output Callback:**

Send PTY output through the session's `OutputProducer`. It keeps a UTF-8 character that two PTY reads split, keeps output and resizes in order, and counts output so a joining viewer is not sent what its snapshot already holds. Converting each read with `String::from_utf8_lossy` does none of these. Add this to the server above, after `server` is created and before `server.start()`:

```rust
// Set up output forwarding from PTY to streaming server
let producer = server
    .get_session("default")
    .expect("the server has a default session")
    .output_producer();

{
    let mut session = pty_session.lock();
    // Runs under the terminal lock: it only queues.
    let queue = Arc::clone(&producer);
    session.set_applied_output_callback(Arc::new(move |data, size| match data {
        Some(data) => queue.applied(data, size),
        None => {
            // The child's output ended.
            queue.finish();
            queue.pump();
        }
    }));
    // Runs on the PTY reader thread after the lock is released: it sends,
    // and may block while the broadcaster catches up.
    session.set_output_callback(Arc::new(move |_| producer.pump()));
}
```

### Python Server

**Complete Example:**
```python
#!/usr/bin/env python3
import time
import select
import sys
import par_term_emu_core_rust as terminal_core


def main():
    # Create terminal
    pty_terminal = terminal_core.PtyTerminal(80, 24, 10000)

    # Apply theme (optional - can be done before or after creating server)
    pty_terminal.set_default_bg(0, 0, 0)
    pty_terminal.set_default_fg(255, 255, 255)

    # Set ANSI colors (0-15)
    colors = [
        (0, 0, 0),  # black
        (201, 27, 0),  # red
        # ... more colors
    ]
    for i, (r, g, b) in enumerate(colors):
        pty_terminal.set_ansi_palette_color(i, r, g, b)

    # Start shell (must be done BEFORE creating StreamingServer)
    # Track OSC 7 working-directory reports (off by default)
    pty_terminal.set_accept_osc7(True)
    pty_terminal.spawn_shell()

    # Create streaming server (adds its own output listener, attaches the PTY writer)
    addr = "127.0.0.1:8080"
    config = terminal_core.StreamingConfig(
        api_key="my-secret-key",  # Protect /ws, /sessions, /stats
        enable_system_stats=True,  # Enable CPU/memory/disk/network stats
        system_stats_interval_secs=5,  # Stats every 5 seconds
    )
    server = terminal_core.StreamingServer(pty_terminal, addr, config)

    # Start server in background thread (non-blocking)
    server.start()

    print(f"Streaming server running on ws://{addr}")

    last_cwd = None
    last_title = ""

    try:
        while pty_terminal.is_running():
            # Handle resize requests from clients
            resize = server.poll_resize()
            if resize:
                cols, rows = resize
                print(f"Resizing to {cols}x{rows}")
                pty_terminal.resize(cols, rows)
                server.send_resize(cols, rows)

            # Broadcast changes to clients. PtyTerminal has no event queue, so
            # compare its state with what was last sent.
            cwd = pty_terminal.current_directory()
            if cwd and cwd != last_cwd:
                server.send_cwd_changed(cwd, old_cwd=last_cwd)
                last_cwd = cwd

            title = pty_terminal.title()
            if title != last_title:
                server.send_title(title)
                last_title = title

            # Check for user commands (Unix only)
            if sys.platform != "win32":
                ready, _, _ = select.select([sys.stdin], [], [], 0)
                if ready:
                    cmd = sys.stdin.readline().strip()
                    if cmd == "s":
                        print(f"Clients: {server.client_count()}")

            time.sleep(0.1)

    except KeyboardInterrupt:
        print("\nShutting down...")

    finally:
        server.shutdown("Server stopping")
        print("Goodbye!")


if __name__ == "__main__":
    main()
```

### Frontend Connection

**Basic Connection (Binary Protocol Buffers):**

The protocol uses binary Protocol Buffers with a 1-byte compression header. See `web-terminal-frontend/lib/proto/terminal_pb.ts` for generated TypeScript types (auto-generated from `proto/terminal.proto` using `@bufbuild/buf`).

```typescript
import { create, toBinary, fromBinary } from "@bufbuild/protobuf";
import * as pako from "pako";
import {
  ClientMessageSchema,
  ServerMessageSchema,
  ClientResizeSchema,
  InputSchema,
  RequestRefreshSchema,
  type ClientMessage,
  type ServerMessage,
} from "@/lib/proto/terminal_pb";

// When server has HTTP enabled, connect to /ws endpoint
// When server has TLS enabled, use wss:// instead of ws://
const ws = new WebSocket('ws://127.0.0.1:8099/ws');
ws.binaryType = 'arraybuffer';  // Required for binary protobuf messages

// Decode server message with decompression
function decodeServerMessage(data: ArrayBuffer): ServerMessage {
  const bytes = new Uint8Array(data);
  const flags = bytes[0];
  let payload = bytes.slice(1);

  // Decompress if flag is set (0x01)
  if (flags & 0x01) {
    payload = pako.inflate(payload);
  }

  return fromBinary(ServerMessageSchema, payload);
}

// Encode client message with optional compression
function encodeClientMessage(msg: ClientMessage): ArrayBuffer {
  const payload = toBinary(ClientMessageSchema, msg);

  // Compress if payload > 256 bytes (matches server behavior)
  if (payload.length > 256) {
    const compressed = pako.deflate(payload);
    // Only use compression if it actually reduces size
    if (compressed.length < payload.length) {
      const result = new Uint8Array(compressed.length + 1);
      result[0] = 0x01; // Compressed flag
      result.set(compressed, 1);
      return result.buffer;
    }
  }

  // Send uncompressed for small messages or when compression doesn't help
  const result = new Uint8Array(payload.length + 1);
  result[0] = 0x00; // Uncompressed flag
  result.set(payload, 1);
  return result.buffer;
}

ws.onopen = () => {
  console.log('Connected');
  // Send initial resize
  const resizeMsg = create(ClientMessageSchema, {
    message: {
      case: "resize",
      value: create(ClientResizeSchema, {
        cols: terminal.cols,
        rows: terminal.rows,
      }),
    },
  });
  ws.send(encodeClientMessage(resizeMsg));
};

ws.onmessage = (event) => {
  const msg = decodeServerMessage(event.data);

  switch (msg.message.case) {
    case 'connected':
      console.log('Session:', msg.message.value.sessionId);
      if (msg.message.value.theme) applyTheme(msg.message.value.theme);
      if (msg.message.value.initialScreen) {
        const text = new TextDecoder().decode(msg.message.value.initialScreen);
        terminal.write(text);
      }
      break;

    case 'output':
      const outputText = new TextDecoder().decode(msg.message.value.data);
      terminal.write(outputText);
      break;

    case 'resize':
      terminal.resize(msg.message.value.cols, msg.message.value.rows);
      // The screen may hold lines this client cannot reflow as the terminal did.
      ws.send(encodeClientMessage(create(ClientMessageSchema, {
        message: { case: "refresh", value: create(RequestRefreshSchema, {}) },
      })));
      break;

    case 'refresh':
      terminal.reset();
      terminal.write(new TextDecoder().decode(msg.message.value.screenContent));
      break;
  }
};

// Send user input
terminal.onData((data) => {
  const inputMsg = create(ClientMessageSchema, {
    message: {
      case: "input",
      value: create(InputSchema, {
        data: new TextEncoder().encode(data),
      }),
    },
  });
  ws.send(encodeClientMessage(inputMsg));
});
```

## HTTP Endpoints

When running with `--enable-http`, the streaming server exposes the following endpoints:

| Endpoint | Protocol | Description |
|----------|----------|-------------|
| `/` | HTTP | Static files from web root directory (symlinks that resolve outside the root answer 404) |
| `/ws` | WebSocket | Terminal streaming connection |
| `/sessions` | HTTP | List active terminal sessions (JSON) |
| `/stats` | WebSocket | System resource statistics stream (requires `--enable-system-stats`) |

### Terminal WebSocket (`/ws`)

The main terminal streaming endpoint. Clients connect here for bidirectional terminal communication.

```javascript
// Connect to terminal
const ws = new WebSocket('ws://localhost:8081/ws');

// With session selection
const ws = new WebSocket('ws://localhost:8081/ws?session=my-session');

// With shell preset
const ws = new WebSocket('ws://localhost:8081/ws?preset=zsh');

// With API key authentication
const ws = new WebSocket('ws://localhost:8081/ws?api_key=your-key');
```

**Refused connections.** The origin policy and API-key authentication answer before the upgrade, as HTTP errors — and so does a full server: when the global client cap (`max_clients`) is already reached, the connection is answered `503 Service Unavailable` before any `101 Switching Protocols` (a socket probe that never reaches the WebSocket handshake still closes silently). Malformed upgrade requests are answered per RFC 6455 §4.2.1/§4.2.2 on every upgrade route — the websocket-only listeners and the `--enable-http` axum routes (`/ws`, `/stats`) alike: a wrong or missing `Sec-WebSocket-Version` gets `426 Upgrade Required` naming version 13 (on the axum routes the HTTP layer answers `400` for it), a missing, empty or short `Sec-WebSocket-Key` or a missing or empty `Host` header gets `400 Bad Request` (a handshake the bundled HTTP layer itself rejects — oversized headers, or a handshake slower than the 10-second limit — still closes without a response; the reason is in the server log). The 0.100.3 release applied these checks to the websocket-only listeners only; the axum routes are covered since the next cut (card 01a291b5, found by mux-xr's 0.100.3 pin qualification).

With HTTP Basic Auth on, the server challenges the page load itself, however the path is spelled (a directory, a percent-encoded extension, `.htm` or `.xhtml` included), so the browser asks for credentials before it opens the WebSocket. WebKit sends no `Authorization` header on a WebSocket, so a page load that passed Basic Auth also receives a session cookie (`par_term_ws_<port>`; `HttpOnly`, `SameSite=Strict`, `Path=/ws`, plus `Secure` when the server terminates TLS itself):

- The cookie opens the `/ws` upgrade only. It does not open `/sessions`, `/stats` or any page.
- It is accepted only when the request carries an `Origin` whose host and port equal the request's `Host` (hosts compare without case, and default ports are implied). On a TLS listener the origin must be `https`. `allowed_origins`, when set, must also list the origin, so a listed origin on another host or port still needs an `Authorization` or API-key header.
- It lasts 12 hours, and at most 256 are live: each authenticated page load issues one and the oldest is dropped. A server restart ends them all. After that, reload the page. An open WebSocket is not closed when its cookie expires or is dropped.
- A TLS-terminating reverse proxy in front of a plain listener must pass `Host` through unchanged; with a rewritten `Host` the cookie is refused. The server cannot see the proxy's TLS, so the cookie has no `Secure` attribute there.

Everything else decided when a session is resolved comes after the `101 Switching Protocols`: a session id that no session factory can create, the session cap (`max_sessions`), the per-session viewer cap (`max_clients_per_session`), and a mux handshake that fails. The client receives one short `error` message with code `session_refused` naming the reason class (no such pane, daemon unreachable, daemon unresponsive, session is full, session limit reached, the session's command could not be started), then a close frame with status 1013, before the socket drops. The raw refusal stays in the server log.

Protocol violations after the upgrade carry RFC 6455 §7.4.1 close codes: 1002 for framing violations (unmasked frames, RSV bits, reserved opcodes), 1007 for undecodable payloads, 1009 for frame/message/decompression limits. A server shutdown closes viewers, `/stats` viewers included, with 1001. A message that decodes cleanly but names no known `ClientMessage` member is ignored (forward compatibility), not treated as a failure. A client that sends nothing while keepalive pings are enabled is closed after `max(2 × keepalive interval, 10 s)` of silence with close status 1000 and reason `keepalive timeout`. A ping waits behind output the viewer has not read yet, so output it has not acknowledged adds one second per 64 KiB to that silence, at most 60 s. The ping payload carries the server's count of bytes sent, and only a pong that echoes it acknowledges them, as RFC 6455 requires a pong to. A dead viewer with much unread output therefore holds its slot up to 60 s longer. `/stats` viewers get no extra time.

**Request head.** The HTTP and HTTPS listeners close a connection that has not finished its request head within 10 s, which also ends idle keep-alive HTTP/1.1 connections. An HTTP/2 connection with no request in flight for 10 s is closed too. Any HTTP or HTTPS connection, HTTP/1.1 or HTTP/2, is also closed when the client stops taking a response for the send-stall limit: `max(2 × keepalive interval, 10 s)` capped at 60 s, or 30 s with keepalive disabled. The whole connection closes, which on HTTP/2 includes its other responses. The timer measures bytes the server's socket accepts, not bytes the client reads, and a socket takes more only after a good part of its buffer has drained, so a very slow client that is still reading can also be closed; a longer keepalive interval raises the limit, up to 60 s. On HTTP/2 the same limit also applies to each response, so a client that keeps one response's flow-control window shut for that long has its connection closed even while the socket still accepts bytes.

**Stalled viewers.** A viewer is also dropped, without a closing handshake, when it takes no bytes for that keepalive deadline, capped at 60 s, or 30 s with keepalive disabled. On Linux and macOS the server counts the bytes the viewer's TCP has acknowledged; on Windows it counts the bytes its own socket accepts, so a slow viewer can be dropped there while it reads. After a server shutdown, queued frames get 2 s to leave. A slow viewer that keeps reading stays connected within two limits. Its TCP reopens a full receive window in steps, so a viewer slow enough to take one step in longer than the deadline is dropped. A ping waits behind the queued output, and the server allows for a read rate of 64 KiB/s with at most 60 s of extra time, so a slower viewer of output that never pauses can miss the ping deadline. In a test on Linux loopback, a viewer reading 50 kB/s with a 32 KiB receive buffer and `--keepalive 1` stayed connected for 32 s.

**Session ids and admission.** With the mux bridge, `pane-N` names daemon pane N strictly: a number that fits `u32` resolves to that pane; one that does not (or carries a sign) is refused. A session id is 1 to 64 characters of `A-Z a-z 0-9 _ -`; anything else is refused. An invalid `pane-…` or `workspace-…` id is refused too. Any other valid id that names no session mints a new named session by design (ST-006, documented decision): admission control is the operator's `--max-sessions` cap (default 10), and the server binds loopback by default with optional `--api-key` auth, so an idle-connection lockout requires a client that can already reach the server. Raise `--max-sessions` for more concurrent named sessions; front the server with auth if untrusted local clients exist.

### Sessions Endpoint (`/sessions`)

Returns JSON with active sessions info. Without API-key or Basic authentication, a server bound to a loopback address answers `403 Host not allowed` unless the `Host` header names `127.0.0.1`, `::1`, `localhost` or the bind address, in any spelling of the address (`[::ffff:7f00:1]` for `[::ffff:127.0.0.1]`). An IPv4-mapped loopback bind such as `::ffff:127.0.0.1` counts as loopback. A same-host reverse proxy in front of an unauthenticated server must therefore send one of those as `Host`, or authentication must be configured (with authentication on, the `Host` is not checked here).

```bash
curl http://localhost:8081/sessions
```

Response:
```json
{
  "sessions": [
    {
      "id": "default",
      "created": 1707840000,
      "clients": 1,
      "idle_seconds": 0,
      "cols": 120,
      "rows": 40,
      "cwd": "/home/user",
      "messages_sent": 1532,
      "bytes_sent": 482113,
      "input_bytes": 2048,
      "errors": 0,
      "dropped_messages": 0
    }
  ],
  "max_sessions": 10,
  "available": 9
}
```

`cwd` is `null` until the shell reports a working directory. Only mux-backed sessions, and embedders that call `set_accept_osc7(true)`, track it: `par-term-streamer`'s shell sessions ignore the report, so their `cwd` stays `null`.

### Input Drops

Client input can be dropped before it reaches the PTY. Every input drop increments the session's `dropped_messages` counter, which `/sessions` reports, and is logged. Queue drops are logged at most once per second.

| Cause | Behavior |
|-------|----------|
| Input, Paste or clipboard `set` payload over its size cap (`MAX_INPUT_PAYLOAD_BYTES`, `MAX_PASTE_PAYLOAD_BYTES`, `MAX_CLIPBOARD_SET_BYTES`) | That message is dropped, and the client that sent it gets an `error` with code `payload_too_large` naming the kind and the cap in bytes, at most one per second. The connection stays open |
| Client over its `--input-rate-limit` budget | That message is dropped |
| Session input queue over its byte budget (`MAX_QUEUED_INPUT_BYTES`, in `src/streaming/session.rs`; each queued message also costs 64 bytes), because the child is not reading stdin | That message is dropped, and the client that sent it gets an `error` with code `input_dropped`, at most one per second. The connection stays open |
| Session has no PTY writer | That message is dropped; the connection stays open (see below) |
| Mux session torn down (its last viewer left) and its program does not read the input accepted before that | What is still unwritten 2 s after the teardown is dropped. Input of a later connection, from any session on the pane, comes behind it |

Cap values are in the [SECURITY.md Resource Limits Reference](SECURITY.md#resource-limits-reference).

A session with no PTY writer drops Input, Paste, Mouse and FocusChange from a non-read-only client. A session has no writer when none was attached (the Python `StreamingServer(pty_terminal, ...)` constructor attaches the PTY's writer; a Rust embedder calls `StreamingServer::set_pty_writer`), or when the session was closed, which detaches it. After a close this applies to input that arrives afterwards: input accepted before it is still written (on a mux session for at most 2 s, as the table above says). Each dropped message is logged server-side and counted in `dropped_messages`. The client receives no reply or notification, and its WebSocket stays open, so the bundled frontend does not reconnect. Non-input messages (Ping, RequestRefresh, and so on) still get their replies. Macro playback (`par-term-streamer --macro-file`) has no PTY writer and serves every viewer read-only, so its viewers' input is ignored before this check and is not counted.

`dropped_messages` is not input-only: a server message broadcast while the session has no connected client also counts, so the counter grows on an idle session that keeps producing output. To diagnose input loss, compare the counter before and after typing while a client is connected.

### System Stats WebSocket (`/stats`)

Streams system resource statistics as JSON over WebSocket. Requires `--enable-system-stats` flag. Each viewer counts toward `max_clients`, and one that stops answering keepalive pings is dropped.

```bash
# Enable system stats when starting server
par-term-streamer --enable-http --enable-system-stats --system-stats-interval 5
```

```javascript
// Connect to stats stream
const ws = new WebSocket('ws://localhost:8081/stats');

ws.onmessage = (event) => {
  const stats = JSON.parse(event.data);
  console.log('CPU:', stats.cpu.overall_usage_percent, '%');
  console.log('Memory:', stats.memory.used_bytes, '/', stats.memory.total_bytes);
};
```

**Stats JSON Schema:**

```json
{
  "cpu": {
    "overall_usage_percent": 25.5,
    "physical_core_count": 8,
    "per_core_usage_percent": [30.0, 20.0, 25.0, 28.0, 22.0, 26.0, 24.0, 27.0],
    "brand": "Apple M1 Pro",
    "frequency_mhz": 3200
  },
  "memory": {
    "total_bytes": 17179869184,
    "used_bytes": 8589934592,
    "available_bytes": 8589934592,
    "swap_total_bytes": 2147483648,
    "swap_used_bytes": 0
  },
  "disks": [
    {
      "name": "disk0s1",
      "mount_point": "/",
      "total_bytes": 500000000000,
      "available_bytes": 250000000000,
      "kind": "SSD",
      "file_system": "APFS",
      "is_removable": false
    }
  ],
  "networks": [
    {
      "name": "en0",
      "received_bytes": 1024000,
      "transmitted_bytes": 512000,
      "total_received_bytes": 10240000,
      "total_transmitted_bytes": 5120000,
      "packets_received": 10000,
      "packets_transmitted": 5000,
      "errors_received": 0,
      "errors_transmitted": 0
    }
  ],
  "load_average": {
    "one_minute": 2.5,
    "five_minutes": 2.0,
    "fifteen_minutes": 1.8
  },
  "hostname": "my-server",
  "os_name": "macOS",
  "os_version": "14.0",
  "kernel_version": "23.0.0",
  "uptime_secs": 86400,
  "timestamp": 1707840000000
}
```

**Note:** `par-term-streamer` also broadcasts system stats to all connected terminal WebSocket clients. A library or Python `StreamingServer` serves them on `/stats` only.

## Advanced Features

### Multi-Session Management

The streaming server supports hosting multiple independent terminal sessions simultaneously.

**Connecting to Sessions:**
- **Default Session:** Connect to `ws://host:port/ws` (creates a default session if none exists)
- **Named Session:** Connect to `ws://host:port/ws?session=my-dev-session` (joins or creates session "my-dev-session")
- **Shell Presets:** Connect to `ws://host:port/ws?preset=python`. Each connection without `session` gets its own new session running the preset, which counts toward `--max-sessions` until it is reaped. To rejoin it, connect with `?preset=python&session=<id>`, using `session_id` from the `Connected` message. The web page does this on automatic reconnects; a reload starts a new session. An unknown preset is refused by name. An invalid `session` id alongside `preset` is ignored, so the connection gets its own preset session.

**Configuration:** session limits and presets are `par-term-streamer` flags (`StreamingConfig` fields of the same names in Rust). The Python `StreamingConfig` accepts `max_clients_per_session`, which limits the viewers of the Python server's one session, and `max_sessions` and `session_idle_timeout`, which have no effect on that single session. Presets are not available in Python.
```bash
par-term-streamer --max-sessions 10 --session-idle-timeout 900 \
  --preset python=python3 --preset top=htop
```

**Client Isolation:**
- Each session has its own PTY, screen state, and history
- Clients in the same session see the same screen (shared state)
- Clients in different sessions are completely isolated

### Multiple Viewers

The server supports multiple concurrent viewers of the same terminal session:

**Broadcast Architecture:**
Each session owns its client set and runs one output broadcaster loop (`StreamSessionState::output_broadcaster_loop`) that batches pane output and fans it out to that session's clients. There is no server-wide broadcaster type; `StreamingServer::broadcast_all` sends a message to every session's clients.

**Client Limit:**
Configure maximum concurrent clients, `/stats` viewers included. The same number bounds handshakes that have not finished: on the WebSocket-only listeners (without `enable_http`), past it the oldest pending handshake is dropped, so half-open connections cannot lock out new viewers.
```python
config = terminal_core.StreamingConfig(max_clients=100)
```

### Read-Only Mode

Clients can be set to read-only mode to prevent input:

**Server Configuration:**
```python
config = terminal_core.StreamingConfig(default_read_only=True)
```

**Per-Client Control:**
```rust
let client = Client::new(ws_stream, read_only=true);
```

> **📝 Note:** Read-only clients receive all output. A write-class frame (input, paste, mouse, focus, selection or resize) is refused with one `error` reply carrying code `read_only` per connection; later write frames are silent again. Upload and pane-create refusals keep their own, more specific replies.

The bundled web frontend reads `connected.readonly`: a read-only session shows a badge with the session name, sends nothing and has Upload disabled. It also sends nothing before `connected` arrives.

### Macro Playback

The standalone server supports macro playback instead of shell:

**Record Macro:**
```python
# Record terminal session
pty_terminal.start_recording("Demo Session")
# ... perform actions ...
session = pty_terminal.stop_recording()
macro = pty_terminal.recording_to_macro(session, "Demo Session")
macro.save_yaml("demo.yaml")
```

**Playback:**
```bash
# Play macro to connected clients
par-term-streamer --macro-file demo.yaml --macro-speed 1.5 --macro-loop
```

The server starts a shell and plays the macro into it. Macro viewers are always read-only: `--read-write` is ignored with `--macro-file`. Without `--macro-loop`, the shell and the server stay up after the last event. The server stops when that shell exits.

**Use Cases:**
- Interactive demos
- Tutorial recordings
- Automated testing
- Presentation mode

### Mux-Backed Sessions

A streaming session can mirror a pane owned by the [par-mux daemon](MUX.md) instead of spawning its own shell. The pane keeps exactly one terminal, in the daemon; the streaming session holds a mirror fed by the daemon's screen replay and then its `%output` deltas. A mux-backed session is an ordinary session to the web and mobile frontend. Alongside pane size and viewer-presence snapshots, the server supports agent-roster mirroring: the server streams `agent_roster` (a full snapshot on connect) and `agent_state_changed` (upsert/remove deltas) derived from the daemon's `list-agents` state.

```bash
# Build with both features, then point the server at a running daemon
cargo build --bin par-term-streamer --no-default-features --features streaming-bin,mux
par-mux --cmd 'new-session -s work'          # if the daemon has no session yet
# The daemon's socket path: see MUX.md "Socket and State Paths" (par-mux logs it at startup)
par-term-streamer --mux-socket /path/to/par-mux-default.sock --enable-http
# Browse to http://127.0.0.1:8099/?session=pane-3 to view pane %3
# — or ?session=workspace-active to follow whatever pane the daemon's
# active workspace shows (re-resolved on every change of the active pane, window, session or workspace)
```

The session id selects the pane: `pane-N` mirrors pane `%N`; `workspace-active` follows the daemon's active workspace; an id longer than 64 characters or with a character outside `A-Z a-z 0-9 _ -` is refused, as is an invalid `pane-` or `workspace-` id; any other id mirrors the daemon's first pane (`list-panes`). The connect handshake reports which pane a session landed on: a `workspace-active` dial's `Connected.session_id` is the resolved `pane-N` (the pane being mirrored right now, re-resolved after every follow), so the client can label the pane without a second control round-trip; every other id echoes the requested id verbatim. From Rust, build the server with `MuxSessionFactory::new(socket, MuxPaneSelector::FromSessionId)` (or `MuxPaneSelector::Pane(n)` for a fixed pane) through `StreamingServer::with_factory`; it needs the `streaming` and `mux` features together.

| Concern | Behavior |
|---------|----------|
| Initial screen | Seeded from the daemon's `refresh-client -t %N` replay (scrollback, styled screen, cursor, input modes, alternate screen). Output produced after the seed arrives as deltas. |
| Input | Keys, paste, focus, and mouse reports reach the pane as `send-keys -t %N -H <hex>` (1 KiB per command). Mouse encoding uses the pane's own mouse modes, which the seed carries. |
| Terminal queries | The daemon's pane answers them; the mirror's own replies are discarded so nothing is answered twice. |
| Size | The mirror starts at the pane's current size (`pane-info`), never the viewer's, so opening a viewer never resizes the pane. A viewer's `Resize` message becomes `refresh-client -t %N -C WxH`, the streaming session connection's sizing contribution under the daemon's smallest-attached-client rule. Viewers sharing one session share that contribution. A session has one unanswered request with the daemon at a time: sizes a newer request replaced may be skipped, and the last one is always applied. The mirror follows the pane's layout changes and sends viewers a `resize`. |
| Several viewers | Each streaming session has its own daemon connection; two viewers of one pane both stay live. When the last websocket viewing a session disconnects, the mirror connection closes and withdraws its size contribution immediately, without waiting for the idle timeout. Remaining daemon viewers determine the pane's size. Reconnecting creates a fresh mirror at that size. |
| Workspace follows | A `workspace-active` mirror re-resolves the daemon's active workspace's active pane on every change of the active pane, window, session or workspace and re-seeds the attached viewers in place — reset + fresh screen replay on the SAME streaming session, no reconnect; input and size contributions follow the new pane. Input the streamer had not yet sent at the switch is dropped, and a bracketed paste cut there is closed with its end marker; input already sent to the daemon stays addressed to the old pane and reaches it if its program reads. `pane-N` and fixed-pane sessions never follow. The new pane is read over a second connection and replayed once more on the mirror's own, which applies the keyboard state, badge and pointer shape changed in between. A color set in that gap is learnt, but a color reset in it is not; a title a program changes in the gap is not learnt until it is set again, and a badge or pointer shape removed in it stays until the next change. |
| Events | Viewers get `user_var_changed`, `hyperlink_added`, `progress_bar_changed`, `screen_cleared`, `shell_integration`, `zone_opened`, `zone_closed`, `zone_scrolled_out`, `sub_shell_detected`, `remote_host_transition` and `environment_changed` (not for the key `cwd`) for output after the seed. Zone rows count in the mirror's own scrollback. File transfer, upload request, size and trigger events are not sent from the pane's terminal. Zone ids and rows start again after a re-seed, and an open zone is closed then (`zone_closed` with no exit code). A resize keeps named progress bars; a pane switch, respawn or reconnect sends `progress_bar_changed` with `remove_all`, and a bar still in use after a reconnect returns with its next update. |
| Title | A `select-pane -T` title is shown and stays over the program's titles until it is cleared. |
| Join state | A new viewer also gets the colors set before the mirror was created, the pane's user variables (those the badge names first, 64 KiB in total), Sixel display mode, the DECSACE extent, the Kitty keyboard flag stack and relative Kitty placements. An older daemon does not send them. |
| Pane closes | A pane killed (`kill-pane`, `kill-window`, `kill-session`) or missing from its window's new layout (moved away by `break-pane`/`join-pane`), a closed window, or a daemon shutdown ends the session. The `shutdown` reason is "mux pane closed" when the daemon reported that the pane or window went, and "mux connection lost" when the connection to the daemon ended without such a report and without `%exit`, and could not be replaced; the pane may then still be alive, and a new dial reconnects to it. A connection that ends that way (the daemon evicts a client whose queue is full, which heavy output can do to a healthy one) is first replaced, on the same session: viewers stay connected. A daemon that stops cleanly sends `%exit`, which gives "mux pane closed". Closing a streaming session never kills the pane. A `workspace-active` session instead moves to the active pane, on the same stream, and ends only when no pane is left to show. |
| Process exits | By default the pane is removed: viewers get `pane_process_state` (`exited`), then `shutdown` "mux pane closed", the socket closes, and a new viewer is refused with "mux pane does not exist". The pane is held on its frozen screen only with `remain-on-exit = true` or an exit action of `hold` (`set-exit-action`): the session stays open, viewers get `pane_process_state` (`exited`, with the status when known) naming the pane, and `respawn-pane` pushes `running` on the same stream and re-seeds the fresh screen in place. See [Pane process lifecycle](#pane-process-lifecycle). A `workspace-active` session is not ended while another pane is active: it moves to that pane on the same stream. |
| Not applicable | `--shell`, `--command`, `--preset`, and shell restart: the daemon owns the process. |

**Reconnecting to the daemon.** Titles and color palettes the program had saved (`CSI 22 t`, `CSI # P`) are not restored after a reconnect, since a push or pop may have been missed. A mirror whose daemon connection ends with no word about the pane connects again, reads the pane (a `workspace-active` mirror reads the active one), sends the viewers' size again and redraws them from that replay, as after `respawn-pane`: a screen reset and the pane's screen and history in an `output` frame, preceded by `resize` when the size changed, and then live output. Nothing is printed twice. A connection that lasted under 30 s is replaced after a delay that doubles from 100 ms to 5 s; a daemon that does not answer is tried for about 10 s. Input still reaches the pane meanwhile, as it travels on its own connection. The mirror never attaches to a different daemon that has taken over the socket, since its pane numbers name other programs: that is told by the server's process id (Linux, Windows) and by the socket file (Unix).

#### Pane size status and viewer presence

After `connected`, mux-backed clients receive `pane_size_status` and `viewer_presence`. Both are available in JSON and protobuf and bypass event subscription filters.

- `pane_size_status`: `{cols, rows, column_viewer, row_viewer}` contains the effective pane grid and the independent owners of the window's minimum column and row reports. Owners are `attach:N` or `stream:N` daemon connection identities, or null when no report remains. Equal reports use the lowest connection id. A stream identity represents the session's shared size contribution, not a particular websocket. Pane chrome and split geometry are already reflected in `cols`/`rows`.
- `viewer_presence`: `{count, viewers}` is a full replacement set, including the receiving websocket. Entries are `attach:N`, `web:<uuid>`, or `mobile:<uuid>`. Attach clients viewing the pane's window are combined with this streaming session's websocket viewers. Mirror control connections are excluded, as are other streaming sessions/servers' websocket viewers (the daemon does not know those individual connections). No labels are supplied.
- Websockets default to `web`. A client may send `{"type":"viewer_identity","kind":"mobile"}` (or `web`) to declare its kind. Other kinds are ignored. Join, leave, and kind changes push a new full set to remaining clients. Only four kind changes per connection take effect; later ones are ignored.

The mirror queries `pane-info` once per second and immediately after `%client-attached`/`%client-left`. It pushes changed size/constraint or presence snapshots without reconnecting, including constraint-owner changes at an unchanged grid and viewers switching windows. The one-second reconciliation also repairs missed daemon notifications. Snapshot delivery on connect subscribes before reading the cache. `viewer_status_tracks_attach_membership_and_unchanged_grid_constraints` and `viewer_presence_composes_attach_web_mobile_and_pushes_leave` pin these contracts.

The bundled web frontend handles the size policy per viewer; the pane itself keeps one size:

| Viewer | Behavior |
|--------|----------|
| Larger than the pane | The surplus right of and below the grid is filled with dim dots aligned to the cells, as tmux does (not stretched, not blank). |
| Phone smaller than the pane | The full grid is shown fit to the width by default. Pinch to zoom, drag to pan; when the grid does not overflow vertically, a vertical drag scrolls scrollback. Zoom is a font size, so selection, links, and mouse reports stay aligned with the cells. The font-size buttons are the zoom after connect. |
| Phone resize sends | Only on a deliberate action: the Fit button on the keyboard bar, or opening the on-screen keyboard. Connecting, rotating, zooming, and window resizes never resize the pane. A phone detected by width under 640 px or a mobile user agent. |
| Desktop | Fits the pane to its window on connect and on window resize, as before. |
| Read-only desktop smaller than the pane | It cannot resize the pane, so the font shrinks until the whole grid fits, never above the chosen size. |
| Any viewer | A server-sent `resize` is applied without being echoed back, so it cannot undo a newer resize from another client. |

Phones apply the same deliberate-only rule to plain (non-mux) sessions: they open at the server's current size instead of resizing the PTY to the phone.

**Keys.** The page sends legacy key bytes whatever kitty keyboard flags or `modifyOtherKeys` a program has set, although the server's terminal answers the query for them. Programs that use these protocols accept the legacy bytes, so what is lost is the difference between keys such as Tab and Ctrl+I.

**Files.** A file dropped on the terminal, or pasted where the clipboard holds no text, is uploaded to the pane as the Upload button does (mux-backed sessions). One file is taken at a time. A file dropped elsewhere on the page does nothing. A file dropped on the terminal also reports its cell (`upload_commit.drop_col`/`drop_row`, 1-based) when the server's `connected` message says `drop_cell_supported` and the view is not scrolled into history. A pasted file and the Upload button send no cell.

**Pastes.** The page does not send a paste over 256 KiB, the server's limit; it shows a notice with the size.

**What the page cannot draw itself.** xterm.js has no left/right margins (DECLRMM, DECSLRM) and no rectangle commands (DECCRA, DECFRA, DECERA, DECSERA, DECCARA, DECRARA). When the output contains one, the page asks the server for the screen, at most once a second. It does the same when it cuts a `CSI b` repeat shorter than the server's terminal does, and after XTPOPCOLORS (`CSI # Q`) or a full reset (`ESC c`), since the screen carries the colors in force. A program that keeps margins on and goes on scrolling is shown wrongly until the next refresh. It also asks after each Sixel, iTerm2 or Kitty image command in the output (not after a Kitty query or animation command): xterm.js moves the cursor by its own cell height where the pane uses its own, and ignores Kitty commands, so only the screen shows the pane's rows and remaining images. Rows can therefore be wrong for up to about a second after an image, and a program that draws images all the time causes one refresh a second, each of which also returns the page to the bottom. A frame is cut to the screen rows below its own, so drawing it never scrolls the page. A refresh moves a viewer who scrolled up back to the bottom.

#### Pane process lifecycle

A mirrored pane's process lifecycle is explicit protocol state, never an inference from output silence, the agent roster, or a re-seed. It is carried by two surfaces that state the same fact one way:

- `pane_process_state` events, sent to the pane session's viewers: `{pane_id, state, exit_code?}` with `state` ∈ `running` \| `exited`. `exited` means the pane's process ended. Whether the pane stays is the daemon's exit action: a held pane (remain-on-exit, or `hold`) keeps its window and frozen screen in the tree and the stream stays open, while the default `remove` sends `exited` and then removes the pane, which ends its stream (see the table above). A pane restarted in place (the `shell` exit action, or a workspace that keeps its last pane) sends `exited` and then `running`. The event names the pane (`%N`) and carries the status the daemon read; a death whose status the daemon could not read arrives as `exited` with `exit_code` absent. `running` clears the exited state in place, without a reconnect.
- The tree surface: every `MuxTreePane` in `mux_tree_snapshot` carries `process_state` (same vocabulary, plus `""` from a pre-lifecycle producer, which reads as running) and `exit_code`. `%pane-exited`/`%pane-respawned` are structural for the tree watcher, so tree browsers — including `?metadata=1` clients, which never receive the per-pane event — see the transition in the next full snapshot.

Late joiners and reconnects: the attach's `pane-info` row carries the pane's current `exited=` token, so a viewer connecting after an exit reads `exited` (with the status) at connect, and after a respawn reads no exited state. The same holds after a `workspace-active` retarget: the re-seed's own pane-info row is the evidence, so a mirror that lands on a held-dead pane publishes THAT pane's state, and landing back on a live pane republishes `running` under the new pane id. The daemon contract is that `exited=` rides only on a held-dead pane, so absence of the token is the daemon's own running verdict, not an inference.

Three terminal conditions stay distinct, and a client can rely on the difference:

| Condition | Wire evidence | What the viewer sees |
|-----------|---------------|----------------------|
| Process exit (held) | `pane_process_state` `exited` (+ `exit_code` when known) | Stream stays open; frozen screen; respawn clears it in place |
| Pane deletion (`kill-pane`, window/session cascade, moved away) | No lifecycle event; `window_close` / tree snapshot without the pane; the pane's session closes | Stream ends for that pane |
| Daemon disconnect (daemon gone, connection lost) | No lifecycle event. When the connection ends without `%exit` the mirror first reconnects; the stream closes (`shutdown` "mux connection lost") only when that fails, with "mux pane closed" when the daemon sent `%exit` or no longer has the pane, or with `error` | Stream ends; the watcher re-syncs the tree on redial |

Deletion and disconnect are never reported as lifecycle transitions; the real-daemon suite pins the distinctions in `pane_deletion_and_daemon_disconnect_are_not_lifecycle_transitions`. Badge and auto-respawn behavior are client decisions — the server never restarts a process.

Respawn detail: the daemon gives the pane a fresh terminal, so on `%pane-respawned` the mirror re-seeds in place over a short-lived daemon connection (the same shape the retarget uses) and pushes the fresh screen through a screen-restore frame, then publishes `running` — the exited state clears on the same stream, no reconnect.

**A session that streams its own PTY** (not a mux pane, which re-seeds as above): when its program is respawned after exiting inside an escape sequence or a synchronized update, the server first sends viewers `CAN` and `ESC \` if a sequence or held output is unfinished, and `CSI ? 2026 l` if the update is still open, so the new program's output is not read as part of the old one's. A character the exit cut in half is dropped, not sent as `U+FFFD`.

#### Mux tree metadata

A mux-backed server also exposes the daemon's whole tree — every workspace, session, window and pane, including inactive and non-agent ones — as read-only metadata. Terminal content streaming is unchanged; this surface carries structure only, and it never touches the daemon's selection or pane sizing: the fetch runs only `list-*` queries (`list-workspaces`, `list-sessions -F`, `list-windows -a -F`, `list-panes -F`), never `select-*` or resize commands.

`mux_tree_snapshot` is a full replacement, nested `workspaces > sessions > windows > panes` (the nesting is the parent link), in daemon tree order. Every node carries its verbatim par-mux id (`+N`, `$N`, `@N`, `%N` — stable for the node's lifetime), `name`, and an `active` marker at its own level: workspace = the daemon's active workspace, session = its workspace's active session, window = its session's current window, pane = its window's active pane. A window additionally carries `layout`, the full (unzoomed) tmux layout string, and its panes carry the same geometry pre-parsed as `cols`/`rows`/`x`/`y` rectangles, so a client can compose the window without a layout-string parser. Pane `title` is the effective title (empty when none). Every pane also carries the process lifecycle — `process_state` (`running` \| `exited`, `""` from a pre-lifecycle producer reads as running) and `exit_code` — from the daemon's `#{pane_dead}`/`#{pane_exit_code}` tokens; see [Pane process lifecycle](#pane-process-lifecycle).

Delivery is reconciliation by full snapshot, never deltas:

- On connect (after the roster push) every client receives the current snapshot from the watcher's cache.
- The server keeps one daemon control connection (the tree watcher, mirroring the roster watcher), which, like the roster watcher's, asks to be sent no pane output: the daemon's structural notifications (`%workspaces-changed`, `%sessions-changed`, window add/close/rename and their unlinked twins, `%session-renamed`, `%client-session-changed`, `%session-window-changed`, `%window-pane-changed`, `%layout-change`, `%pane-title-changed`, `%pane-exited`, `%pane-respawned`) each trigger a refetch, and the fresh full snapshot is broadcast to every client. A notification burst folds into one refetch.
- A client may request the snapshot at any time with `mux_tree_request`; the reply is served from the watcher's cache with no daemon round trip.

Races and reconnects: the cache is updated before the matching broadcast, so a request that races a change reads either the pre-change or the post-change state and the change's own push corrects a stale read — applying every push (each one a whole replacement) converges on the daemon's state with no merge logic. A watcher reconnect (daemon restart, dropped connection) always fetches and broadcasts a fresh snapshot before anything else, so no window or pane from before the restart survives as a ghost; a reconnecting client resyncs the same way, through its own connect push and, on a broadcast overflow (lagged receiver), an immediate fresh snapshot resync.

#### Metadata-only connections (`?metadata=1`)

A browser that only wants the tree — no pane content, no mirror session, no size contribution — connects to `/ws?metadata=1` (same auth and origin enforcement as any other connection; `ConnectionParams::metadata` from Rust). The connection creates no pane session: it rides a factory-free routing state under the reserved registry id `metadata` (never listed by `/sessions`; a connection that asks for `session=metadata` without `?metadata=1` is refused), the connection is forced read-only (every write path refuses), and it receives the normal connect pushes (`mux_tree_snapshot`, and the roster when a watcher is attached) plus every subsequent tree broadcast. `mux_tree_request` works as on any connection. The routing state exists only while a metadata client is connected and disappears with its last client.

### File Transfer Events

The streaming protocol supports bidirectional file transfer events compatible with iTerm2's OSC 1337 protocol.

**Server → Client Events:**
- `file_transfer_started`: Download/upload started (id, filename, total_bytes)
- `file_transfer_progress`: Progress update (bytes_transferred)
- `file_transfer_completed`: Transfer finished successully
- `file_transfer_failed`: Transfer failed or cancelled
- `upload_requested`: Host requested a file upload

**Handling in Frontend:**
Frontends should subscribe to these events and implement UI for:
1. **Downloads:** Show progress bar, and on completion, offer the file for saving (blob download)
2. **Uploads:** When `upload_requested` is received, open file picker, read file, and send data back via `input` message (encoded as base64 within the terminal stream)

### Zone Events

The streaming protocol reports semantic zone boundaries (prompt, command, output blocks) based on shell integration (OSC 133) sequences.

**Zone Types:**
- `prompt`: Shell prompt zone
- `command`: Command input zone
- `output`: Command output zone

**Server → Client Events:**
- `zone_opened`: Zone started (zone_id, zone_type, abs_row_start)
- `zone_closed`: Zone ended (zone_id, zone_type, abs_row_start, abs_row_end, exit_code for output zones)
- `zone_scrolled_out`: A zone left the scrollback, or a program deleted all of its lines (zone_id, zone_type)

**Use Cases:**
- Command history navigation
- Output block collapsing/expanding
- Semantic search within terminal output
- Exit code indicators on command blocks

### Semantic Snapshots

Clients can request a semantic snapshot of the terminal state for advanced UI features.

**Client Request:**
```typescript
// `create` comes from @bufbuild/protobuf; SnapshotRequestSchema and
// ClientMessageSchema from @/lib/proto/terminal_pb
const msg = create(ClientMessageSchema, {
  message: {
    case: "snapshot_request",
    value: create(SnapshotRequestSchema, { scope: "recent", maxCommands: 10 }),  // Last 10 commands
  },
});
ws.send(encodeClientMessage(msg));
```

**Scope Options:**
- `visible`: Current visible screen only
- `recent`: Last N commands (specify max_commands)
- `full`: Full scrollback history

The `text` of the oldest zones is empty when overlapping zones cover more than four times the buffer. A snapshot whose JSON does not fit one frame loses its oldest text, in this order: the zones' `text`, the commands' `output`, then whole leading lines of `scrollback_text`. If it is still too large the server answers with an `error` that names the limit.

**Server Response:**
- `semantic_snapshot`: JSON-encoded snapshot with command history, zones, exit codes
- An unrecognized scope gets an `error` reply naming the valid scopes

### Environment and Remote Host Tracking

The streaming protocol tracks environment changes and remote host transitions.

**Server → Client Events:**
- `environment_changed`: Environment variable changed (key, value, old_value) - typically for "cwd", "hostname", "username"
- `remote_host_transition`: SSH/su transition detected (hostname, username, old_hostname, old_username)
- `sub_shell_detected`: Nested shell detected (depth, shell_type)

**Use Cases:**
- Dynamic prompt rendering
- Remote host indicators in UI
- Shell nesting level display

### TLS/SSL Configuration

The streaming server supports TLS/SSL for secure HTTPS and WSS (WebSocket Secure) connections.

### TLS CLI Options

**Using Separate Certificate and Key Files:**
```bash
par-term-streamer --enable-http --tls-cert /path/to/cert.pem --tls-key /path/to/key.pem
```

**Using Combined PEM File:**
```bash
par-term-streamer --enable-http --tls-pem /path/to/combined.pem
```

| Option | Description |
|--------|-------------|
| `--tls-cert <PATH>` | TLS certificate file (PEM format). Use with `--tls-key` |
| `--tls-key <PATH>` | TLS private key file (PEM format). Use with `--tls-cert` |
| `--tls-pem <PATH>` | Combined PEM file containing both certificate and private key |

### Rust API

```rust
use par_term_emu_core_rust::streaming::{StreamingConfig, StreamingServer, TlsConfig};

// From separate files
let tls = TlsConfig::from_files("cert.pem", "key.pem")?;

// From combined PEM
let tls = TlsConfig::from_pem("combined.pem")?;

let config = StreamingConfig {
    enable_http: true,
    tls: Some(tls),
    ..Default::default()
};

let server = StreamingServer::with_config(terminal, "0.0.0.0:8099".to_string(), config);
```

### Python API

```python
import par_term_emu_core_rust as terminal_core

config = terminal_core.StreamingConfig()

# From separate files
config.set_tls_from_files("cert.pem", "key.pem")

# Or from combined PEM
config.set_tls_from_pem("combined.pem")

# Check TLS status
print(config.tls_enabled)  # True

# Disable TLS
config.disable_tls()
```

### Generating Self-Signed Certificates (Development)

For local development and testing:

```bash
# Generate a self-signed certificate valid for 365 days
openssl req -x509 -newkey rsa:4096 -keyout key.pem -out cert.pem -days 365 -nodes \
  -subj "/CN=localhost"

# Or generate a combined PEM file
openssl req -x509 -newkey rsa:4096 -out combined.pem -days 365 -nodes \
  -subj "/CN=localhost" -keyout - >> combined.pem
```

> **⚠️ Warning:** Self-signed certificates will trigger browser warnings. For production, use certificates from a trusted Certificate Authority (e.g., Let's Encrypt).

> **ℹ️ Implementation Note:** The server uses rustls (not OpenSSL) for TLS, providing consistent cross-platform support.

### Let's Encrypt (Production)

For production deployments using certbot:

```bash
# Obtain certificate
sudo certbot certonly --standalone -d your-domain.com

# Certificate files location
# /etc/letsencrypt/live/your-domain.com/fullchain.pem (certificate)
# /etc/letsencrypt/live/your-domain.com/privkey.pem (key)

# Run server with Let's Encrypt certificate
par-term-streamer --enable-http \
  --tls-cert /etc/letsencrypt/live/your-domain.com/fullchain.pem \
  --tls-key /etc/letsencrypt/live/your-domain.com/privkey.pem
```

### Connection URLs with TLS

When TLS is enabled, clients must use secure URLs:

| Without TLS | With TLS |
|-------------|----------|
| `http://localhost:8099` | `https://localhost:8099` |
| `ws://localhost:8099/ws` | `wss://localhost:8099/ws` |

## Security Considerations

> **🔒 Security:** Streaming terminals exposes shell access over the network. Use appropriate security measures.

**Best Practices:**

1. **Network Binding:**
   - Bind to `127.0.0.1` for local-only access
   - Use firewall rules for remote access
   - Consider VPN or SSH tunneling

2. **Authentication & Encryption:**
   - **API Key** for API routes (`/ws`, `/sessions`, `/stats`): `--api-key` — clients authenticate via `Authorization: Bearer <key>`, `X-API-Key: <key>` header, or `?api_key=<key>` query param. The query form is honored only when the server is started with `--allow-api-key-in-query` (default off) — query strings are recorded in proxy and server access logs and saved in browser history, so header-based authentication is preferred. The bundled web frontend adds a `?api_key=` page parameter to the WebSocket URL when it dials (browsers cannot set headers on a WebSocket), so that flow works only with the flag enabled. Its URL box does not show the key: a key pasted or typed into the box is taken out of it, and each key is sent only to the scheme and host it came with. Static files (web frontend) remain unprotected so the browser can load the page, then authenticate the WebSocket; with Basic Auth on, the pages themselves also require a login.
   - **HTTP Basic Auth** for API routes and the web pages: `--http-user` with `--http-password`, `--http-password-hash`, or `--http-password-file`. A successful page login also issues a session cookie that opens the `/ws` upgrade, described under Refused connections above
   - When both API key and Basic Auth are configured, **either one satisfies authentication**
   - **Enable TLS for production** using `--tls-cert`/`--tls-key` or `--tls-pem` (see [TLS Configuration](#tlsssl-configuration))
   - Use `wss://` (secure WebSocket) instead of `ws://` in production
   - Uses rustls for cross-platform TLS support

3. **Input Validation:**
   - Server validates all client messages
   - Invalid protobuf messages are rejected
   - Text WebSocket messages are not supported (binary only)

4. **Resource Limits:**
   - Configure `max_clients` to prevent DoS
   - Implement connection timeouts
   - Monitor memory usage

5. **Access Control:**
   - Use read-only mode for viewers
   - Implement session-based permissions
   - Log all client connections
   - The API key / Basic credential is a single trust boundary — any authenticated client may attach to any session

**Example with Authentication:**
```bash
# Server with API key (protects /ws, /sessions, /stats; static files remain public)
par-term-streamer --enable-http --api-key secret-token-here

# Server with HTTP Basic Auth (protects /ws, /sessions, /stats)
par-term-streamer --enable-http --http-user admin --http-password secret

# Server with a bcrypt htpasswd hash (`htpasswd -nB admin`); legacy apr1/sha1/md5crypt
# hashes are refused at startup unless --allow-legacy-hash is passed
par-term-streamer --enable-http --http-user admin --http-password-hash '$2y$05$hash...'

# Server with password from file (reads first line, auto-detects hash vs clear text)
par-term-streamer --enable-http --http-user admin --http-password-file /etc/par-term/password

# Combined: API key + HTTP Basic Auth (either satisfies auth)
par-term-streamer --enable-http --http-user admin --http-password secret --api-key ws-token

# Restrict which browser Origins may open a WebSocket connection (CSRF defense, SEC-005)
par-term-streamer --enable-http --allowed-origins https://app.example.com

# Multiple allowed origins: repeat the flag, use a comma-separated value, or set
# PAR_TERM_ALLOWED_ORIGINS (comma-separated)
par-term-streamer --enable-http --allowed-origins https://app.example.com,https://staging.example.com

# Static-bundle Host allowlist (DNS-rebinding defense, SEC-003): when the server
# binds a loopback address (the default 127.0.0.1), requests for the static web
# frontend are refused with 403 unless their Host header names 127.0.0.1, ::1,
# localhost, the configured bind address, or the host of an --allowed-origins
# entry — a page on attacker.com whose DNS
# rebinds to 127.0.0.1 cannot load the frontend bundle. Always on for loopback
# binds (there is no flag: loopback Host values are a closed set, so this cannot
# break legitimate loopback use); inactive when binding a non-loopback address.
# An IPv4-mapped loopback address (::ffff:127.0.0.1) is a loopback bind.
# Without authentication, /sessions applies this check without the hosts of the
# --allowed-origins entries, so it still refuses them.

# Clients can authenticate API key via:
#   Header: Authorization: Bearer secret-token-here
#   Header: X-API-Key: secret-token-here
#   Query:  ws://localhost:8099/ws?api_key=secret-token-here
#           (only honored when the server runs --allow-api-key-in-query)
#
# Web frontend auto-passes api_key when loaded with:
#   http://localhost:8099/?api_key=secret-token-here
#   (the key rides in the URL, so it lands in access logs and browser
#    history — enable --allow-api-key-in-query only for trusted local use)
```

## Performance

**Latency:**
- Local connections: <100ms typical
- Network connections: Depends on network latency
- WebGL rendering: 60 FPS for smooth animations

**Throughput:**
- Output streaming: Limited by terminal processing speed
- Supports high-volume output (build logs, streaming data)
- Automatic backpressure handling

**Resource Usage:**

| Component | Memory | CPU | Notes |
|-----------|--------|-----|-------|
| Server (Idle) | ~5 MB | <1% | Per session |
| Server (Active) | ~10 MB | 1-5% | With 10 clients |
| Frontend | ~50 MB | 5-10% | xterm.js + WebGL |
| WebSocket | ~100 KB | Minimal | Per connection |

**Optimization Tips:**

1. **Enable WebGL:** Significant rendering performance improvement
   ```typescript
   const webglAddon = new WebglAddon();
   term.loadAddon(webglAddon);
   ```

2. **Configure Buffer Size:** Adjust for your network
   ```rust
   let (broadcast_tx, _) = broadcast::channel(100);  // Buffer size
   ```

3. **Keepalive Tuning:** Balance between responsiveness and overhead
   ```python
   config.keepalive_interval = 60  # Seconds
   ```

4. **Limit Scrollback:** Reduce memory for view-only sessions
   ```python
   pty_terminal = terminal_core.PtyTerminal(80, 24, scrollback=1000)
   ```

**Built-in Performance Optimizations:**

- **TCP_NODELAY:** Enabled by default for low-latency keystroke delivery (disables Nagle's algorithm)
- **Output Batching:** Time-based batching with 16ms window (60 FPS) and 8KB buffer, reducing WebSocket overhead by 50-80% during burst output
- **Optional jemalloc:** 5-15% throughput improvement (enabled via `jemalloc` feature, Unix only)

## Troubleshooting

### Connection Issues

**Problem:** WebSocket connection fails

**Solutions:**
- Verify server is running: `lsof -i :8099` or `netstat -an | grep 8099`
- Check firewall rules allow port access
- Ensure correct protocol (ws:// for HTTP, wss:// for HTTPS)
- Verify URL matches server address

**Problem:** The socket opens and closes at once with close code 1013

A refused connection gets an `error` message with code `session_refused` followed by close code 1013. When `--max-clients` is reached it gets close code 1013 with reason `server full` and no `error` message. A close with code 1006 is a lost connection or a viewer dropped as stalled, not a refusal.

**Solutions:**
- Admission is decided after the upgrade (see [Terminal WebSocket](#terminal-websocket-ws)). The `error` message names the reason class, and the raw refusal is in the server log.
- `mux pane does not exist`: the daemon has no pane with the number of a `pane-N` id. A `workspace-active` or first-pane dial reads the same if the pane it picked kept closing for 2 s.
- `session unavailable`: a `workspace-active` dial found no active workspace session, or a dial that takes the daemon's first pane found no panes. It is also the answer when a dial found its session gone or not yet registered and no mirror could be kept for 2 s; a dial that meets the last viewer leaving, or another dial to the same new pane, is retried within that time and not refused. Any other failure without a text of its own reads the same.
- `session is full`: the session has `max_clients_per_session` viewers; close one or raise the cap.
- `session limit reached`: raise `--max-sessions`, or close viewers of another session.
- `mux daemon unreachable` or `mux daemon unresponsive`: check that the par-mux daemon is running and answering on `--mux-socket`.
- `invalid session id`: an id longer than 64 characters, or with a character other than ASCII letters, digits, `-` and `_`.
- `session id is not valid or out of range`: a malformed `pane-` or `workspace-` id, or a pane number above 4294967295.
- `session is closing, retry`: the id's previous session is still being torn down; connect again.
- `the session's command could not be started` or `unknown preset '<name>'`: a shell session's command or `preset` is wrong.

**Problem:** Client connects but no output

**Solutions:**
- Check browser console for JavaScript errors
- Verify PTY session is running: `pty_terminal.is_running()`
- Ensure output callback is set correctly
- Test with simple output: `server.send_output("test\r\n")`

**Problem:** Keystrokes have no effect

**Solutions:**
- Check `dropped_messages` for the session: `curl http://localhost:8099/sessions`
- Macro playback (`--macro-file`) serves every viewer read-only, so typing does nothing and the counter does not move; this is expected
- A session with no PTY writer drops input and counts it, and the connection stays open; a Rust embedder must call `StreamingServer::set_pty_writer` before clients can type, and a closed session never regains its writer, so reconnect to a live session
- A count that rises while you type with a client connected means the rate limit or the input queue is dropping input; raise `--input-rate-limit`, or check that the child process reads stdin. See [Input Drops](#input-drops)

### Rendering Issues

**Problem:** Terminal display is corrupted

**Solutions:**
- Request screen refresh from client: Send `{type: "refresh"}`
- Check terminal size matches: Client and server `cols`×`rows` should match
- Verify UTF-8 encoding is preserved
- Check for partial ANSI sequences

**Problem:** Colors are incorrect

**Solutions:**
- Verify theme was applied on server
- Check theme message was received by client
- Ensure RGB values are in range 0-255
- Test with default theme first

### Performance Issues

**Problem:** High latency or lag

**Solutions:**
- Enable WebGL renderer in frontend
- Check network latency: `ping <server-host>`
- Reduce keepalive interval
- Monitor server CPU/memory usage
- Consider local deployment instead of remote

**Problem:** Memory leak over time

**Solutions:**
- Verify clients are properly disconnected
- Check scrollback buffer size isn't excessive
- Monitor with `server.client_count()`
- Ensure failed clients are removed from broadcaster

### Graphics Issues

**Problem:** Sixel/Kitty graphics not displaying

**Solutions:**
- Graphics require xterm.js 6.0.0+
- Verify graphics support is enabled in terminal
- Check browser supports canvas/WebGL
- See `GRAPHICS_TESTING.md` for detailed troubleshooting

> **✅ Tip:** Enable verbose logging with `--verbose` flag on standalone server for detailed diagnostics.

## Related Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) - System architecture and component details
- [API_REFERENCE.md](API_REFERENCE.md) - Complete Python API reference
- [BUILDING.md](BUILDING.md) - Build instructions and dependencies
- [SECURITY.md](SECURITY.md) - Security considerations for PTY usage
- [ADVANCED_FEATURES.md](ADVANCED_FEATURES.md) - Advanced terminal features including graphics
- [GRAPHICS_TESTING.md](GRAPHICS_TESTING.md) - Graphics protocol testing procedures
- [RUST_USAGE.md](RUST_USAGE.md) - Using the library from Rust code
- [Web Frontend README](../web-terminal-frontend/README.md) - Next.js frontend documentation
