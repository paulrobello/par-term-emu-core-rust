# Quick Start Guide

Get up and running with par-term-emu-core-rust in minutes!

## Table of Contents
- [Installation](#installation)
- [Your First Terminal](#your-first-terminal)
- [Add Some Color](#add-some-color)
- [Move the Cursor](#move-the-cursor)
- [Inspect Cells](#inspect-cells)
- [Web Terminal Streaming](#web-terminal-streaming)
- [Explore Examples](#explore-examples)
- [Next Steps](#next-steps)
- [Common Patterns](#common-patterns)
  - [Progress Bar](#progress-bar)
  - [Colorful Output](#colorful-output)
  - [Clear and Redraw](#clear-and-redraw)
- [Help & Support](#help--support)

## Installation

### From PyPI (recommended)

```bash
uv add par-term-emu-core-rust
# or
pip install par-term-emu-core-rust
```

**Requirements:** Python 3.12+

### Install from source

For hacking on the library itself. Requires the Rust toolchain version set by `rust-version` in [Cargo.toml](Cargo.toml), and Python 3.12+.

```bash
# Install Rust if you haven't already
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

git clone https://github.com/paulrobello/par-term-emu-core-rust
cd par-term-emu-core-rust

# One-time setup: create .venv and sync dependencies
make setup-venv

# Build the library and install it into the venv (release mode)
make dev

# Verify the import works
uv run python -c "import par_term_emu_core_rust; print(par_term_emu_core_rust.__version__)"
```

## Your First Terminal

```python
from par_term_emu_core_rust import Terminal

# Create a terminal
term = Terminal(80, 24)

# Process some text
term.process_str("Hello, World!\n")

# See the result
print(term.content())
```

## Add Some Color

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Red text
term.process_str("\x1b[31mThis is red!\x1b[0m\n")

# Green background
term.process_str("\x1b[42mGreen background\x1b[0m\n")

# 24-bit RGB
term.process_str("\x1b[38;2;255;128;0mOrange text\x1b[0m\n")

print(term.content())
```

## Move the Cursor

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)

# Move to position (row 5, col 10) and write
term.process_str("\x1b[5;10HX marks the spot!")

# Get cursor position
col, row = term.cursor_position()
print(f"Cursor at ({col}, {row})")
```

## Inspect Cells

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24)
term.process_str("\x1b[1;31mBold Red\x1b[0m")

# Get character
char = term.get_char(0, 0)
print(f"Character: {char}")

# Get color
fg = term.get_fg_color(0, 0)
if fg:
    r, g, b = fg
    print(f"Color: RGB({r}, {g}, {b})")

# Get attributes
attrs = term.get_attributes(0, 0)
if attrs:
    print(f"Bold: {attrs.bold}")
```

## Web Terminal Streaming

Stream terminal sessions to web browsers using the standalone streaming server with real-time WebSocket communication.

**Read-only by default:** since 0.92.0 every client connects read-only — viewers
can watch the terminal but cannot type into it. Pass `--read-write` to let
clients send keystrokes to the PTY, and only on a host you trust: on a shared
host, combine `--read-write` with `--api-key` or HTTP Basic Auth so input stays
authenticated (see [SECURITY.md](docs/SECURITY.md)).

### Quick Start with Pre-built Binaries

**Download the streaming server and web frontend from [GitHub Releases](https://github.com/paulrobello/par-term-emu-core-rust/releases):**

```bash
# Download streaming server binary (Linux example)
wget https://github.com/paulrobello/par-term-emu-core-rust/releases/latest/download/par-term-streamer-linux-x86_64
chmod +x par-term-streamer-linux-x86_64

# Download the par-term-web-frontend-v<version>.tar.gz asset from the
# releases page (https://github.com/paulrobello/par-term-emu-core-rust/releases/latest),
# then extract it — the archive contains the files at its root
mkdir -p ./web_term
tar -xzf par-term-web-frontend-v*.tar.gz -C ./web_term

# Run the server (read-only: clients can watch but not type; add --read-write to allow keystrokes)
./par-term-streamer-linux-x86_64 --web-root ./web_term

# Open browser to http://localhost:8099
```

**Available platforms:**
- Linux (x86_64, ARM64)
- macOS (Intel, Apple Silicon)
- Windows (x86_64)

### Install from crates.io

```bash
# Install the streaming server globally (no-default-features is required:
# the default python feature links libpython and fails at link time)
cargo install par-term-emu-core-rust --no-default-features --features streaming-bin --bin par-term-streamer

# Run the server (read-only: clients can watch but not type; add --read-write to allow keystrokes)
par-term-streamer --port 8099 --theme dracula
```

### Build from Source

```bash
# Build the Rust streaming server
cargo build --bin par-term-streamer --no-default-features --features streaming-bin --release
./target/release/par-term-streamer --help

# Or use the Makefile (also read-only; add --read-write to allow keystrokes)
make streamer-run
```

### Features

- **Real-time streaming**: Sub-100ms latency terminal streaming over WebSocket
- **Multiple viewers**: Support for concurrent viewers per session
- **Authentication**: Optional API key authentication (header or URL parameter)
- **Themes**: Built-in color themes (iTerm2, Monokai, Dracula, Solarized)
- **Auto-resize**: Client-initiated terminal resizing with SIGWINCH support
- **Modern frontend**: Next.js/React with xterm.js and Tailwind CSS v4

### Architecture

```mermaid
graph TB
    subgraph "Backend Server"
        PTY[PTY Session]
        Term[Terminal Emulator]
        WS[WebSocket Server]
        HTTP[HTTP Static Server]
    end

    subgraph "Web Browser"
        Frontend[React Frontend]
        XTerm[xterm.js Renderer]
    end

    PTY -->|ANSI Output| Term
    Term -->|Screen State| WS
    WS -->|Terminal Data| Frontend
    Frontend -->|Render| XTerm
    Frontend -->|User Input| WS
    WS -->|Input| PTY
    HTTP -->|Serve Assets| Frontend

    class PTY active
    class Term info
    class WS primary
    class HTTP http
    class Frontend external
    class XTerm neutral

    classDef primary fill:#e65100,stroke:#ff9800,stroke-width:3px,color:#ffffff
    classDef active fill:#1b5e20,stroke:#4caf50,stroke-width:2px,color:#ffffff
    classDef info fill:#0d47a1,stroke:#2196f3,stroke-width:2px,color:#ffffff
    classDef http fill:#880e4f,stroke:#c2185b,stroke-width:2px,color:#ffffff
    classDef external fill:#4a148c,stroke:#9c27b0,stroke-width:2px,color:#ffffff
    classDef neutral fill:#37474f,stroke:#78909c,stroke-width:2px,color:#ffffff
```

> **Note:** For detailed streaming documentation including protocol specification, advanced features, and troubleshooting, see [docs/STREAMING.md](docs/STREAMING.md)

## Explore Examples

The project includes 39 example scripts demonstrating various features. Explore the `examples/` directory for code samples including PTY sessions, graphics, and advanced terminal features.

```bash
# Run all examples
make examples-all

# Or run individual examples
uv run python examples/colors_demo.py
uv run python examples/pty_shell.py
```

> **Note**: For a full-featured interactive TUI application, check out the sister project [par-term-emu-tui-rust](https://github.com/paulrobello/par-term-emu-tui-rust) ([PyPI](https://pypi.org/project/par-term-emu-tui-rust/)).

## Next Steps

- Check out the [full API documentation](docs/API_REFERENCE.md) for complete method reference
- Explore the [examples directory](examples/) for code samples including PTY, graphics, and advanced features
- Review [Streaming Documentation](docs/STREAMING.md) for WebSocket protocol, advanced features, and troubleshooting
- Read [docs/BUILDING.md](docs/BUILDING.md) for build details and [CONTRIBUTING.md](CONTRIBUTING.md) to contribute
- Check [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) when a build, test, streaming, or par-mux step fails
- Run example demonstrations: `make examples`

## Common Patterns

### Progress Bar

```python
def show_progress(term, percent):
    bar_width = 50
    filled = int(bar_width * percent / 100)
    bar = "█" * filled + "░" * (bar_width - filled)
    term.process_str(f"\r[{bar}] {percent}%")


term = Terminal(80, 24)
for i in range(0, 101, 10):
    show_progress(term, i)
```

### Colorful Output

```python
def print_colored(term, text, color):
    colors = {
        "red": 31,
        "green": 32,
        "yellow": 33,
        "blue": 34,
        "magenta": 35,
        "cyan": 36,
    }
    code = colors.get(color, 37)
    term.process_str(f"\x1b[{code}m{text}\x1b[0m\n")


term = Terminal(80, 24)
print_colored(term, "Success!", "green")
print_colored(term, "Warning!", "yellow")
print_colored(term, "Error!", "red")
```

### Clear and Redraw

```python
def clear_screen(term):
    term.process_str("\x1b[2J\x1b[H")


term = Terminal(80, 24)
term.process_str("Old content\n")
clear_screen(term)
term.process_str("New content\n")
```

## Help & Support

- [Troubleshooting](docs/TROUBLESHOOTING.md) for common build, streaming, and par-mux failures
- [Report issues on GitHub](https://github.com/paulrobello/par-term-emu-core-rust/issues)
- Read the full documentation in README.md
- Check examples/ for more code samples
