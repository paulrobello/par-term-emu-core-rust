# Observer System Guide

This guide explains how to use the terminal observer pattern for push-based event delivery across Rust, Python, and FFI contexts.

## Table of Contents

- [Overview](#overview)
- [Event Categories](#event-categories)
- [Rust Observer API](#rust-observer-api)
- [Python Observer API](#python-observer-api)
- [FFI/C Observer API](#ffic-observer-api)
- [Event Dict Reference](#event-dict-reference)
- [Event Lifecycle](#event-lifecycle)
- [Thread Safety](#thread-safety)
- [Best Practices](#best-practices)
- [Related Documentation](#related-documentation)

## Overview

The observer pattern allows your application to receive terminal events immediately after they occur, without polling. Observers are registered with the terminal and receive callbacks whenever events are emitted during `process()` calls.

### Key Concepts

- **Push-based delivery**: Events are delivered via callbacks, not polling
- **Snapshot dispatch**: Callbacks receive an owned snapshot of pending events. Whether the terminal is still borrowed while they run depends on the API (see [Thread Safety](#thread-safety))
- **Subscription filtering**: Observers can subscribe to specific event types
- **Thread-safe**: Observers must implement `Send + Sync` since they may be called from different threads
- **Dual delivery**: Both observers and `poll_events()` work simultaneously

## Event Categories

Events are routed to category-specific methods before the catch-all `on_event`:

### Zone Events

Lifecycle events for semantic zones (prompt, command, output blocks):

| Event | Description |
|-------|-------------|
| `ZoneOpened` | A zone was created |
| `ZoneClosed` | A zone was completed |
| `ZoneScrolledOut` | A zone left the scrollback, or a program deleted all of its lines |

### Command Events

Shell integration events:

| Event | Description |
|-------|-------------|
| `ShellIntegrationEvent` | Prompt start, command start, command executed, command finished |

### Environment Events

Environment changes:

| Event | Description |
|-------|-------------|
| `CwdChanged` | Current working directory changed |
| `EnvironmentChanged` | Generic environment variable change |
| `RemoteHostTransition` | Hostname changed (SSH/remote session) |
| `SubShellDetected` | Shell nesting depth changed |

### Screen Events

Screen content and metadata changes:

| Event | Description |
|-------|-------------|
| `BellRang` | Bell event (visual, warning, margin) |
| `TitleChanged` | Terminal title changed |
| `PointerShapeChanged` | Pointer shape changed via OSC 22 (`None` restores the terminal's own pointer) |
| `SizeChanged` | Terminal resized |
| `ModeChanged` | Terminal mode toggled (e.g., DECCKM, DECAWM) |
| `GraphicsAdded` | Graphics image added |
| `HyperlinkAdded` | Hyperlink detected |
| `DirtyRegion` | Reserved. Never emitted; use the damage APIs |
| `ScreenCleared` | Screen cleared via ED 2 (ESC[2J), scrollback cleared with the screen kept (ESC[3J), or both by a full reset (ESC c). `lines_dropped` and `screen_top_row` give the scrollback length and the screen's first absolute row from before a scrollback clear, and are 0 otherwise. `alternate` is true when the alternate screen was erased, false for the main screen and for every scrollback clear |
| `InlineImageDropped` | An OSC 1337 inline image was dropped (malformed, rejected, or failed to decode) |
| `UserVarChanged` | User variable set or changed, by `OSC 1337 SetUserVar` or a trigger's `set_variable` action |
| `ProgressBarChanged` | Progress bar updated via OSC 934 |
| `BadgeChanged` | Evaluated badge text changed: `SetBadgeFormat`, or output or a resize that changes a variable the badge shows |
| `TriggerMatched` | Output pattern matched (from `Trigger`) |

A full reset from the program (`ESC c`) raises, before `ScreenCleared`, one event for each thing it takes away: `ZoneClosed` (no exit code) for an open zone, `TitleChanged("")`, `PointerShapeChanged(None)`, `ProgressBarChanged` with `RemoveAll` for named progress bars, and `BadgeChanged` when a badge change was still unpolled or dropping the variables changes the badge text. It raises no `ModeChanged`. A reset the host performs raises nothing.

`BadgeChanged` is raised at once for `SetBadgeFormat`. Otherwise it is raised at most once per processed chunk or resize, and only when the evaluated text differs from the last one. It covers user variables, host, user, path, bell count, size and title. What the host sets through a badge setter raises nothing.

### File Transfer Events

File transfer lifecycle events:

| Event | Description |
|-------|-------------|
| `FileTransferStarted` | A file transfer (download/upload) has started |
| `FileTransferProgress` | Progress update for an active transfer |
| `FileTransferCompleted` | Transfer completed successfully |
| `FileTransferFailed` | Transfer failed with an error |
| `UploadRequested` | Remote application requested an upload |

## Rust Observer API

Implement the `TerminalObserver` trait. All methods have default no-op implementations, so you only need to override the ones you care about.

```rust
use par_term_emu_core_rust::observer::TerminalObserver;
use par_term_emu_core_rust::terminal::TerminalEvent;
use std::sync::Arc;

struct MyObserver;

impl TerminalObserver for MyObserver {
    fn on_zone_event(&self, event: &TerminalEvent) {
        println!("Zone event: {:?}", event);
    }

    fn on_command_event(&self, event: &TerminalEvent) {
        println!("Command event: {:?}", event);
    }

    fn on_environment_event(&self, event: &TerminalEvent) {
        println!("Environment event: {:?}", event);
    }

    fn on_screen_event(&self, event: &TerminalEvent) {
        println!("Screen event: {:?}", event);
    }

    fn on_event(&self, event: &TerminalEvent) {
        // Catch-all for every event (called after category-specific methods)
        println!("Event: {:?}", event);
    }
}

// Register the observer
let mut term = Terminal::new(80, 24);
let observer_id = term.add_observer(Arc::new(MyObserver));

// Check observer count
assert_eq!(term.observer_count(), 1);

// Later: remove the observer
term.remove_observer(observer_id);
```

### Subscription Filtering (Rust)

Override `subscriptions()` to receive only specific event types:

```rust
use std::collections::HashSet;
use par_term_emu_core_rust::terminal::TerminalEventKind;

impl TerminalObserver for MyObserver {
    fn on_screen_event(&self, event: &TerminalEvent) {
        // Only called for title/bell events (due to filter)
        println!("Screen event: {:?}", event);
    }

    fn subscriptions(&self) -> Option<&HashSet<TerminalEventKind>> {
        static KINDS: std::sync::LazyLock<HashSet<TerminalEventKind>> =
            std::sync::LazyLock::new(|| {
                let mut set = HashSet::new();
                set.insert(TerminalEventKind::TitleChanged);
                set.insert(TerminalEventKind::BellRang);
                set
            });
        Some(&KINDS)
    }
}
```

Returning `None` from `subscriptions()` means "receive all events" (default behavior).

## Python Observer API

Python observers are registered via callbacks or async queues.

### Synchronous Observers

```python
from par_term_emu_core_rust import Terminal

term = Terminal(80, 24, scrollback=100)


def my_callback(event: dict) -> None:
    print(f"Event: {event['type']}")
    if event["type"] == "title_changed":
        print(f"New title: {event['title']}")


# Add observer (receives all events)
observer_id = term.add_observer(my_callback)

# Add observer with filter (receives only specific event types)
observer_id = term.add_observer(my_callback, kinds=["title_changed", "bell"])

# Check observer count
print(f"Observers: {term.observer_count()}")

# Process input
term.process(b"\x1b]0;New Title\x07")

# Remove observer
term.remove_observer(observer_id)
```

### Asynchronous Observers

For async applications, use `add_async_observer()` to receive events via a queue:

```python
import asyncio
from par_term_emu_core_rust import Terminal


async def watch_events():
    term = Terminal(80, 24, scrollback=100)
    observer_id, queue = term.add_async_observer()

    # Process input in background
    term.process(b"\x1b]0;Async Title\x07")

    # Consume events from queue
    while not queue.empty():
        event = queue.get_nowait()
        print(f"Async event: {event['type']}")

    term.remove_observer(observer_id)


asyncio.run(watch_events())
```

### Convenience Wrappers

Python provides convenience wrappers for common event types:

```python
from par_term_emu_core_rust.observers import (
    on_bell,
    on_command_complete,
    on_cwd_change,
    on_title_change,
    on_zone_change,
)

term = Terminal(80, 24, scrollback=100)

# Register specific observers
on_bell(term, lambda e: print("Bell rang!"))
on_title_change(term, lambda e: print(f"Title: {e['title']}"))
on_cwd_change(term, lambda e: print(f"CWD: {e['new_cwd']}"))
on_command_complete(term, lambda e: print(f"Exit code: {e.get('exit_code')}"))
on_zone_change(term, lambda e: print(f"Zone {e['type']}: {e.get('zone_type')}"))
```

`on_cwd_change` fires for OSC 7 only after `term.set_accept_osc7(True)`. The setting is off by default, because the reported directory comes from untrusted program output.

### Registration Methods

| Method | Returns | Description |
|--------|---------|-------------|
| `add_observer(callback, kinds=None)` | `int` | Register synchronous callback |
| `add_async_observer(kinds=None)` | `tuple[int, asyncio.Queue]` | Register async queue observer |
| `remove_observer(observer_id)` | `bool` | Remove observer (True if found) |
| `observer_count()` | `int` | Get number of registered observers |

## FFI/C Observer API

For embedding in Swift, Kotlin/JNI, C/C++, and other languages, use the FFI observer interface defined in `src/ffi.rs`.

### TerminalObserverVtable

A C-compatible vtable for terminal event observation:

```c
typedef struct {
    // Called for zone lifecycle events (diagnostic text)
    void (*on_zone_event)(void* user_data, const char* event_text);
    // Called for command/shell integration events (diagnostic text)
    void (*on_command_event)(void* user_data, const char* event_text);
    // Called for environment change events (diagnostic text)
    void (*on_environment_event)(void* user_data, const char* event_text);
    // Called for screen content events (diagnostic text)
    void (*on_screen_event)(void* user_data, const char* event_text);
    // Called for ALL events (catch-all, diagnostic text)
    void (*on_event)(void* user_data, const char* event_text);
    // Called for ALL events with the structured TermEvent (ABI v4)
    void (*on_event_v2)(void* user_data, const TermEvent* event);
    // Opaque pointer passed to every callback
    void* user_data;
} TerminalObserverVtable;
```

The five text slots receive the Rust `Debug` formatting of the event as a NUL-terminated C string. It is **not JSON** and has no stable format: use it for logging only. An interior NUL is replaced with U+FFFD.

`on_event_v2` receives a `TermEvent`: `kind` is a `TERM_EVENT_*` constant, and `payload`/`payload_len` is a length-delimited (not NUL-terminated) UTF-8 JSON object whose keys match the Python event dicts in the [Event Dict Reference](#event-dict-reference) below, including `"type"`, with `null` for an unset optional field.

The callee must NOT free any pointer it receives: the text, the `TermEvent` and its payload are owned by the library and valid only for the duration of the callback. See the [FFI Guide](FFI_GUIDE.md#observers) for the full contract.

### FFI Functions

```c
// Register an FFI observer on the terminal
// Returns an observer ID for later removal
uint64_t ptec_terminal_add_observer(Terminal* term, TerminalObserverVtable vtable);

// Remove a previously registered observer
// Returns true if the observer was found and removed
bool ptec_terminal_remove_observer(Terminal* term, uint64_t id);
```

### Example (C)

```c
void on_event_v2_callback(void* user_data, const TermEvent* event) {
    if (event->kind == TERM_EVENT_TITLE_CHANGED) {
        printf("Event: %.*s\n", (int)event->payload_len, (const char*)event->payload);
    }
}

TerminalObserverVtable vtable = {
    .on_event_v2 = on_event_v2_callback, /* unnamed slots are NULL */
    .user_data = my_context
};

uint64_t observer_id = ptec_terminal_add_observer(term, vtable);

// Later...
ptec_terminal_remove_observer(term, observer_id);
```

## Event Dict Reference

All observer events are delivered as Python dicts with a `"type"` key identifying the event kind.

### Supported Event Types

| Type String | Rust Kind | Category |
|-------------|-----------|----------|
| `bell` | `BellRang` | Screen |
| `title_changed` | `TitleChanged` | Screen |
| `pointer_shape_changed` | `PointerShapeChanged` | Screen |
| `size_changed` | `SizeChanged` | Screen |
| `mode_changed` | `ModeChanged` | Screen |
| `graphics_added` | `GraphicsAdded` | Screen |
| `hyperlink_added` | `HyperlinkAdded` | Screen |
| `dirty_region` | `DirtyRegion` (reserved, never emitted) | Screen |
| `screen_cleared` | `ScreenCleared` | Screen |
| `cwd_changed` | `CwdChanged` | Environment |
| `trigger_matched` | `TriggerMatched` | Screen |
| `user_var_changed` | `UserVarChanged` | Screen |
| `progress_bar_changed` | `ProgressBarChanged` | Screen |
| `badge_changed` | `BadgeChanged` | Screen |
| `shell_integration` | `ShellIntegrationEvent` | Command |
| `zone_opened` | `ZoneOpened` | Zone |
| `zone_closed` | `ZoneClosed` | Zone |
| `zone_scrolled_out` | `ZoneScrolledOut` | Zone |
| `environment_changed` | `EnvironmentChanged` | Environment |
| `remote_host_transition` | `RemoteHostTransition` | Environment |
| `sub_shell_detected` | `SubShellDetected` | Environment |
| `file_transfer_started` | `FileTransferStarted` | Screen |
| `file_transfer_progress` | `FileTransferProgress` | Screen |
| `file_transfer_completed` | `FileTransferCompleted` | Screen |
| `file_transfer_failed` | `FileTransferFailed` | Screen |
| `upload_requested` | `UploadRequested` | Screen |
| `inline_image_dropped` | `InlineImageDropped` | Screen |
| `output_budget_exceeded` | `OutputBudgetExceeded` | Screen |

### Event Fields

Every event dict begins with `"type"`, followed by the event's fields. Values use native Python types: `str` for text, `int` for numeric fields, and `bool` for flags. Optional fields are always present; the value is `None` when unset.

#### Bell Event

```python
{
    "type": "bell",
    "bell_type": "visual" | "warning" | "margin",
    "volume": 5,  # Only present for warning/margin bells (0-8)
}
```

#### Title Changed

```python
{"type": "title_changed", "title": "New Terminal Title"}
```

#### Pointer Shape Changed

```python
# OSC 22; "shape" is None when reset to the terminal's own pointer
{"type": "pointer_shape_changed", "shape": "text"}
```

#### Size Changed

```python
{"type": "size_changed", "cols": 120, "rows": 40}
```

#### Mode Changed

```python
{"type": "mode_changed", "mode": "application_cursor", "enabled": True}
```

`mode` is one of `alternate_screen`, `application_cursor`, `application_keypad`, `auto_wrap`, `bracketed_paste`, `cursor_visible`, `drop_target_reporting`, `focus_tracking`, `insert_mode`, `keyboard_protocol`, `line_feed_new_line_mode`, `lr_margins`, `modify_other_keys`, `mouse_any_event`, `mouse_button_event`, `mouse_normal`, `mouse_sgr`, `mouse_urxvt`, `mouse_utf8`, `mouse_x10`, `origin_mode`, `sixel_display_mode` or `synchronized_updates`.

A sequence from the program raises `keyboard_protocol` or `modify_other_keys` only when it turns the protocol on or off, not for a change between two non-zero values.

#### CWD Changed

```python
{
    "type": "cwd_changed",
    "new_cwd": "/home/user/project",
    "old_cwd": "/home/user",  # None if unknown
    "hostname": "server.example.com",  # None if not provided
    "username": "user",  # None if not provided
    "timestamp": 1708400000000,
}
```

#### Shell Integration

```python
{
    "type": "shell_integration",
    "event_type": "prompt_start"
    | "command_start"
    | "command_executed"
    | "command_finished",
    "command": "ls -la",  # None if not provided
    "exit_code": 0,  # None until command_finished
    "timestamp": 1708400000000,  # None if not provided
    "cursor_line": 42,  # None if not provided
}
```

#### Zone Events

```python
# Zone Opened
{
    "type": "zone_opened",
    "zone_id": 1,
    "zone_type": "prompt" | "command" | "output",
    "abs_row_start": 10,
}

# Zone Closed
{
    "type": "zone_closed",
    "zone_id": 1,
    "zone_type": "output",
    "abs_row_start": 10,
    "abs_row_end": 25,
    "exit_code": 0,  # None if not reported
}

# Zone Scrolled Out
{"type": "zone_scrolled_out", "zone_id": 1, "zone_type": "command"}
```

#### File Transfer Events

```python
# Transfer Started
{
    "type": "file_transfer_started",
    "id": 123,
    "direction": "download" | "upload",
    "filename": "file.txt",  # None if unknown
    "total_bytes": 1024,  # None if unknown
}

# Transfer Progress
{
    "type": "file_transfer_progress",
    "id": 123,
    "bytes_transferred": 512,
    "total_bytes": 1024,  # None if unknown
}

# Transfer Completed
{
    "type": "file_transfer_completed",
    "id": 123,
    "filename": "file.txt",  # None if unknown
    "size": 1024,
}

# Transfer Failed
{"type": "file_transfer_failed", "id": 123, "reason": "Network error"}

# Upload Requested
{"type": "upload_requested", "format": "base64"}
```

#### Other Events

```python
# Trigger Matched
{
    "type": "trigger_matched",
    "trigger_id": 1,
    "row": 10,
    "col": 0,
    "end_col": 15,
    "text": "error: something failed",
    "timestamp": 1708400000000,
}

# Progress Bar Changed
{
    "type": "progress_bar_changed",
    "action": "set" | "remove" | "remove_all",
    "id": "download",
    "state": "normal",  # None unless action is "set"
    "percent": 50,  # None unless action is "set"
    "label": "Downloading...",  # None unless action is "set"
}

# Badge Changed
{
    "type": "badge_changed",
    "badge": "Important",  # None if cleared
}

# Hyperlink Added
{
    "type": "hyperlink_added",
    "url": "https://example.com",
    "row": 5,
    "col": 10,
    "id": 42,  # None if not assigned
}

# User Var Changed
{
    "type": "user_var_changed",
    "name": "MY_VAR",
    "value": "new_value",
    "old_value": "old_value",  # None if no previous value
}

# Environment Changed
{
    "type": "environment_changed",
    "key": "cwd",
    "value": "/new/path",
    "old_value": "/old/path",  # None if no previous value
}

# Remote Host Transition
{
    "type": "remote_host_transition",
    "hostname": "server.example.com",
    "username": "user",  # None if unknown
    "old_hostname": "localhost",  # None if no previous host
    "old_username": "localuser",  # None if no previous user
}

# Sub Shell Detected
{
    "type": "sub_shell_detected",
    "depth": 2,
    "shell_type": "bash",  # None if unknown
}

# Dirty Region (reserved: the library never emits it)
{"type": "dirty_region", "first_row": 0, "last_row": 23}

# Graphics Added
{"type": "graphics_added", "image_id": 1, "row": 10}

# Screen Cleared
{
    "type": "screen_cleared",
    "include_scrollback": False,  # True when scrollback was cleared (ED 3J keeps the screen; ESC c does not)
}

# Inline Image Dropped
{
    "type": "inline_image_dropped",
    "reason": "malformed sequence",  # Why the image was dropped
}
```

## Event Lifecycle

### Dispatch vs Poll

The terminal supports two event delivery mechanisms:

1. **Observers (push)**: Events are delivered via callbacks during `process()` (and `resize()`, which can scroll zones out), or via `process_deferred()` after the caller releases an exclusive lock
2. **Polling (pull)**: Events are queued in a buffer and retrieved via `poll_events()`

Both mechanisms work simultaneously:
- Observers receive events via callbacks
- `poll_events()` returns queued events and clears the queue

### Dispatch Order

When `process()` emits events:

1. Events are added to the internal queue
2. Before `process()` returns (or in the explicit `deliver()` step for `process_deferred()`), observers are notified in order using an owned snapshot of the queue:
   - Category-specific method (`on_zone_event`, `on_command_event`, etc.)
   - Catch-all `on_event` (always called)
3. Application calls `poll_events()` to retrieve queued events (optional)

### Example: Mixed Usage

```python
term = Terminal(80, 24, scrollback=100)

# Add observer for push-based delivery
term.add_observer(lambda e: print(f"Observer: {e['type']}"))

# Process input
term.process(b"\x1b]0;Test\x07")

# Also retrieve events via polling (same events)
events = term.poll_events()
print(f"Polled {len(events)} events")
```

## Thread Safety

What a callback may do depends on how the events are delivered:

- **Python:** `Terminal.process()`, `process_str()`, `resize()`, `resize_pixels()` and `flush_synchronized_updates()` release the terminal before they run observers, so a callback can call the terminal. Events that such a nested call raises are not dispatched to Python observers (ARC-016).
- **Rust:** `Terminal::process()` dispatches while the terminal is mutably borrowed. `process_deferred()` returns a batch for you to `deliver()` afterwards.
- **C:** callbacks run inside `ptec_terminal_feed` and `ptec_terminal_resize` while the terminal is mutably borrowed, and must not call any `ptec_terminal_*` function on the same handle.

For full lock-free delivery, use `process_deferred()` and call `deliver()` on the returned batch after dropping the terminal lock.

Observers must be `Send + Sync` since they may be called from different threads (e.g., in a PTY background reader thread).

## Best Practices

- **Avoid blocking**: Observers should return quickly to avoid delaying subsequent events
- **Error handling**: An exception raised by a Python observer goes to `sys.unraisablehook` and does not stop processing. `KeyboardInterrupt` and `SystemExit` are raised to the caller of the `Terminal` method that delivered the event, when there is one
- **Subscription filtering**: Use filters to reduce overhead when you only need specific events
- **Observer lifetime**: Remove observers before dropping the terminal to avoid dangling callbacks
- **Deferred work**: If an observer needs to perform heavy work, queue it for later processing rather than blocking the callback

## Related Documentation

- [API Reference - Observer API](API_REFERENCE.md#observer-api) - Complete API method signatures
- [FFI Guide](FFI_GUIDE.md) - C API for embedding in native applications
- [Architecture](ARCHITECTURE.md) - Internal design of the event system
- [Shell Integration](ADVANCED_FEATURES.md#shell-integration) - OSC 133 semantic markers
