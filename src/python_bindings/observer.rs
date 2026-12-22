//! Python observer bindings for push-based event delivery
//!
//! Provides `PyCallbackObserver` (sync callback) and `PyQueueObserver` (asyncio.Queue)
//! that bridge the Rust `TerminalObserver` trait to Python callables.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::Mutex;

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};

use crate::observer::TerminalObserver;
use crate::terminal::event_fields::{event_fields, EventField};
use crate::terminal::{ObserverDispatchBatch, TerminalEvent, TerminalEventKind};

/// Convert a `TerminalEvent` to a Python dictionary with native value types
/// (`int` for numeric fields, `bool` for flags, `None` for unset optional
/// fields, `str` for text). Shared by `poll_events()`,
/// `poll_subscribed_events()`, and observer dispatch.
pub(crate) fn event_to_dict<'py>(py: Python<'py>, event: &TerminalEvent) -> Bound<'py, PyDict> {
    let dict = PyDict::new(py);
    for (key, field) in event_fields(event) {
        match field {
            EventField::Str(s) => dict.set_item(key, s),
            EventField::Int(i) => dict.set_item(key, i),
            EventField::Bool(b) => dict.set_item(key, b),
            EventField::None => dict.set_item(key, py.None()),
        }
        .expect("PyDict::set_item with a str key and a native value cannot fail");
    }
    dict
}

thread_local! {
    /// Reentrancy guard for Python observer callbacks (ARC-016).
    ///
    /// While a Python observer callback runs on this thread, further observer
    /// events are dropped instead of dispatched. This breaks the reentrant
    /// cycle — `process()` → dispatch → Python callback → terminal method →
    /// `process()` again — that would otherwise deadlock on the non-reentrant
    /// `parking_lot` Terminal mutex already held by the calling thread.
    static IN_PY_OBSERVER_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

/// Clears the reentrancy flag on drop, including when the callback panics.
struct PyCallbackReentrancyGuard;
impl Drop for PyCallbackReentrancyGuard {
    fn drop(&mut self) {
        IN_PY_OBSERVER_CALLBACK.set(false);
    }
}

/// Run `f` only if this thread is not already inside a Python observer
/// callback; arm the reentrancy guard while it runs. Returns `None` (and skips
/// dispatch) on reentrant entry. See ARC-016.
fn with_py_callback_reentrancy_guard<R>(f: impl FnOnce() -> R) -> Option<R> {
    let already_inside = IN_PY_OBSERVER_CALLBACK.replace(true);
    if already_inside {
        // Nested entry: the outer callback is still running (flag stays true).
        return None;
    }
    let _guard = PyCallbackReentrancyGuard;
    Some(f())
}

thread_local! {
    /// Set while [`deliver`] runs: its caller can raise what a callback raised.
    static CAN_RAISE: Cell<bool> = const { Cell::new(false) };
    static PENDING_EXIT: RefCell<Option<PyErr>> = const { RefCell::new(None) };
}

/// Deliver a batch on behalf of a Python call, raising a `KeyboardInterrupt`
/// or `SystemExit` that a callback raised.
pub(crate) fn deliver(batch: ObserverDispatchBatch) -> PyResult<()> {
    let outer = CAN_RAISE.replace(true);
    batch.deliver();
    CAN_RAISE.set(outer);
    if !outer {
        if let Some(err) = PENDING_EXIT.take() {
            return Err(err);
        }
    }
    Ok(())
}

/// Report an exception raised by observer code: exits reach the Python
/// caller when there is one, everything else goes to `sys.unraisablehook`.
fn report(py: Python<'_>, err: PyErr, source: &Py<PyAny>) {
    if CAN_RAISE.get() && !err.is_instance_of::<pyo3::exceptions::PyException>(py) {
        PENDING_EXIT.set(Some(err));
    } else {
        err.write_unraisable(py, Some(source.bind(py)));
    }
}

/// An observer's callback, shared with the owning terminal for garbage
/// collection; `None` once collected.
pub(crate) type CallbackSlot = Arc<Mutex<Option<Py<PyAny>>>>;

/// Observer that calls a Python callable for each event
pub(crate) struct PyCallbackObserver {
    callback: CallbackSlot,
    subscriptions: Option<HashSet<TerminalEventKind>>,
}

impl PyCallbackObserver {
    /// Wrap `callback`; `subscriptions` limits delivery to those event kinds (`None` = all).
    pub fn new(callback: Py<PyAny>, subscriptions: Option<HashSet<TerminalEventKind>>) -> Self {
        Self {
            callback: Arc::new(Mutex::new(Some(callback))),
            subscriptions,
        }
    }

    /// The shared callback slot.
    pub fn slot(&self) -> CallbackSlot {
        Arc::clone(&self.callback)
    }
}

impl TerminalObserver for PyCallbackObserver {
    fn on_event(&self, event: &TerminalEvent) {
        // Guard against reentrant dispatch deadlocking on the Terminal mutex
        // (ARC-016): drop the event if this thread is already inside a Python
        // observer callback.
        let _ = with_py_callback_reentrancy_guard(|| {
            Python::attach(|py| {
                // The lock is released before Python runs.
                let callback = self.callback.lock().as_ref().map(|c| c.clone_ref(py));
                let Some(callback) = callback else {
                    return;
                };
                let dict = event_to_dict(py, event);
                if let Err(e) = callback.call1(py, (dict,)) {
                    report(py, e, &callback);
                }
            });
        });
    }

    fn subscriptions(&self) -> Option<&HashSet<TerminalEventKind>> {
        self.subscriptions.as_ref()
    }
}

/// Observer that pushes events into a Python asyncio.Queue via put_nowait
pub(crate) struct PyQueueObserver {
    queue: Py<PyAny>,
    /// The loop the queue's consumer runs on, when there was one.
    event_loop: Option<Py<PyAny>>,
    subscriptions: Option<HashSet<TerminalEventKind>>,
}

impl PyQueueObserver {
    /// Wrap an asyncio queue; `subscriptions` limits delivery to those event kinds (`None` = all).
    pub fn new(
        queue: Py<PyAny>,
        event_loop: Option<Py<PyAny>>,
        subscriptions: Option<HashSet<TerminalEventKind>>,
    ) -> Self {
        Self {
            queue,
            event_loop,
            subscriptions,
        }
    }

    fn push(&self, py: Python<'_>, event: &TerminalEvent) -> PyResult<()> {
        let dict = event_to_dict(py, event);
        if let Some(event_loop) = &self.event_loop {
            let running = py.import("asyncio")?.call_method0("_get_running_loop")?;
            if !running.is(event_loop.bind(py)) && !is_closed(py, event_loop)? {
                // Only the loop's own thread may touch the queue.
                let put = self.queue.getattr(py, "put_nowait")?;
                event_loop.call_method1(py, "call_soon_threadsafe", (put, dict))?;
                return Ok(());
            }
        }
        self.queue.call_method1(py, "put_nowait", (dict,))?;
        Ok(())
    }
}

fn is_closed(py: Python<'_>, event_loop: &Py<PyAny>) -> PyResult<bool> {
    event_loop.call_method0(py, "is_closed")?.extract(py)
}

impl TerminalObserver for PyQueueObserver {
    fn on_event(&self, event: &TerminalEvent) {
        // Same reentrancy guard as the sync callback (ARC-016).
        let _ = with_py_callback_reentrancy_guard(|| {
            Python::attach(|py| {
                if let Err(e) = self.push(py, event) {
                    report(py, e, &self.queue);
                }
            });
        });
    }

    fn subscriptions(&self) -> Option<&HashSet<TerminalEventKind>> {
        self.subscriptions.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `script` against a fresh `Terminal` bound to `term`, with a
    /// callback that reads the terminal and records each title and bell.
    fn run_sync_update(script: &std::ffi::CStr) {
        Python::attach(|py| {
            let globals = pyo3::types::PyDict::new(py);
            let class = py.get_type::<crate::python_bindings::terminal::PyTerminal>();
            let term = class.call1((20, 5)).expect("terminal");
            globals.set_item("term", term).expect("bind");
            py.run(
                c"
seen, errors = [], []
def callback(event):
    try:
        term.content()
        term.set_answerback_string('x')
    except Exception as error:
        errors.append(repr(error))
    seen.append(event.get('title', event['type']))
term.add_observer(callback, kinds=['title_changed', 'bell'])
update = b'\\x1b]0;one\\x07\\x07\\x1b]0;two\\x07'
expected = ['one', 'bell', 'two']
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            py.run(script, Some(&globals), None)
                .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    #[test]
    fn a_callback_can_call_the_terminal_during_a_closed_sync_update() {
        run_sync_update(
            c"
term.process(b'\x1b[?2026h')
term.process(update + b'\x1b[?2026l')
term.process(b'x')
assert not errors, errors
assert seen == expected, seen
",
        );
    }

    #[test]
    fn a_callback_can_call_the_terminal_during_an_explicit_flush() {
        run_sync_update(
            c"
term.process(b'\x1b[?2026h')
term.process(update)
assert seen == [], seen
term.flush_synchronized_updates()
term.flush_synchronized_updates()
assert not errors, errors
assert seen == expected, seen
",
        );
    }

    #[test]
    fn an_exit_raised_during_an_explicit_flush_propagates() {
        run_sync_update(
            c"
def leave(event):
    raise SystemExit(3)
term.add_observer(leave, kinds=['bell'])
term.process(b'\x1b[?2026h')
term.process(b'\x07')
try:
    term.flush_synchronized_updates()
except SystemExit as error:
    assert error.code == 3
else:
    raise AssertionError('SystemExit was swallowed')
",
        );
    }

    // pyo3 implements Send + Sync for Py<T>, so both observers get the auto
    // traits without an `unsafe impl`; this fails to compile if a future
    // field breaks that.
    #[test]
    fn python_observers_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PyCallbackObserver>();
        assert_send_sync::<PyQueueObserver>();
    }

    #[test]
    fn reentrancy_guard_blocks_nested_dispatch_and_clears_on_exit() {
        // Start from a known state on this test thread.
        IN_PY_OBSERVER_CALLBACK.with(|c| c.set(false));

        let mut outer_ran = false;
        let mut nested_result: Option<()> = None;

        let outer = with_py_callback_reentrancy_guard(|| {
            outer_ran = true;
            // Simulate a callback re-entering dispatch on the same thread:
            nested_result = with_py_callback_reentrancy_guard(|| {
                panic!("nested dispatch must not run");
            });
            IN_PY_OBSERVER_CALLBACK.with(|c| {
                assert!(c.get(), "flag must remain true while outer callback runs");
            });
        });

        assert!(outer.is_some(), "outer (first) dispatch should run");
        assert!(outer_ran);
        assert_eq!(nested_result, None, "nested dispatch must be suppressed");
        assert!(
            !IN_PY_OBSERVER_CALLBACK.with(Cell::get),
            "flag must be cleared once the callback returns"
        );
    }

    #[test]
    fn native_renderer_keeps_unset_optional_as_none() {
        // An unset optional field keeps its key with EventField::None, which
        // event_to_dict renders as Python None rather than omitting it.
        let fields = event_fields(&TerminalEvent::HyperlinkAdded {
            url: "https://example.com".to_string(),
            row: 1,
            col: 2,
            id: None,
        });
        let id_field = fields
            .iter()
            .find(|(key, _)| key == "id")
            .map(|(_, value)| value);
        assert_eq!(id_field, Some(&EventField::None));
    }
}

#[cfg(test)]
mod python_surface_tests {
    use crate::python_bindings::terminal::PyTerminal;
    use pyo3::prelude::*;
    use pyo3::types::PyDict;

    /// Run `script` with `Terminal` bound to the real class.
    fn run(script: &std::ffi::CStr) {
        Python::attach(|py| {
            let globals = PyDict::new(py);
            globals
                .set_item("Terminal", py.get_type::<PyTerminal>())
                .expect("bind class");
            py.run(script, Some(&globals), None)
                .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    /// RC-094: an observer callback may call the terminal.
    #[test]
    fn callbacks_can_call_the_terminal() {
        run(cr#"
term = Terminal(80, 24)
seen = []
term.add_observer(lambda e: seen.append(term.title()), kinds=["title_changed"])
term.process(b"\x1b]0;hello\x07")
assert seen == ["hello"], seen
"#);
    }

    /// RC-095: exits reach the caller, other errors reach the unraisable hook.
    #[test]
    fn callback_exceptions_are_not_swallowed() {
        run(cr#"
import sys
def boom(exc):
    def cb(event):
        raise exc
    return cb
for exc in (KeyboardInterrupt, SystemExit):
    term = Terminal(80, 24)
    term.add_observer(boom(exc), kinds=["title_changed"])
    try:
        term.process(b"\x1b]0;x\x07")
    except exc:
        pass
    else:
        raise AssertionError(f"{exc.__name__} was swallowed")
caught = []
old, sys.unraisablehook = sys.unraisablehook, caught.append
try:
    term = Terminal(80, 24)
    term.add_observer(boom(ValueError("bad")), kinds=["title_changed"])
    term.process(b"\x1b]0;x\x07")
finally:
    sys.unraisablehook = old
assert [u.exc_type for u in caught] == [ValueError], caught
"#);
    }

    /// RC-096: a push from another thread wakes the consumer's loop.
    #[test]
    fn async_observer_wakes_the_loop_from_another_thread() {
        run(cr#"
import asyncio, threading, time
async def main():
    term = Terminal(80, 24)
    _, queue = term.add_async_observer(kinds=["title_changed"])
    data = b"\x1b]0;x\x07"
    threading.Timer(0.1, lambda: term.process(data)).start()
    start = time.monotonic()
    await asyncio.wait_for(queue.get(), 5)
    return time.monotonic() - start
assert asyncio.run(main()) < 2
"#);
    }

    /// RC-097: a terminal its own observer refers to is collected.
    #[test]
    fn observer_cycles_are_collected() {
        run(cr#"
import gc
class Probe:
    alive = 0
    def __init__(self):
        Probe.alive += 1
    def __del__(self):
        Probe.alive -= 1
def make():
    term = Terminal(80, 24)
    probe = Probe()
    term.add_observer(lambda e: (term.title(), probe))
for _ in range(5):
    make()
gc.collect()
assert Probe.alive == 0, Probe.alive
"#);
    }

    /// RC-160: unknown kinds and non-callables are rejected.
    #[test]
    fn add_observer_validates_its_arguments() {
        run(cr#"
term = Terminal(80, 24)
for args, exc in (((lambda e: None, ["Bell"]), ValueError), ((5,), TypeError)):
    try:
        term.add_observer(*args)
    except exc:
        pass
    else:
        raise AssertionError(args)
assert term.observer_count() == 0
"#);
    }

    /// RC-090 and RC-163: sizes are bounded and negative positions give None.
    #[test]
    fn sizes_are_bounded_and_negative_positions_are_out_of_range() {
        run(cr#"
for size in ((2**62, 24), (80, 2**63), (65535, 65535)):
    for call in (lambda: Terminal(*size), lambda: Terminal(80, 24).resize(*size)):
        try:
            call()
        except ValueError:
            pass
        else:
            raise AssertionError(size)
term = Terminal(80, 24)
assert term.get_char(-1, 0) is None
assert term.get_line(-1) is None
assert term.get_fg_color(0, 2**70) is None
assert term.scrollback_line(-1) is None
term.add_observer(lambda _e: term.size())
term.resize_pixels(90, 30, 900, 600)
assert term.size() == (90, 30)
term.resize_pixels(999, 999, 1, 1)
for name in ("get_char", "get_bg_color", "get_attributes", "get_hyperlink",
             "get_url_at", "get_word_at", "select_word", "find_matching_bracket"):
    assert getattr(term, name)(-1, 0) == getattr(term, name)(999, 999), name
for name in ("get_line", "get_line_cells", "get_paragraph_at",
             "join_wrapped_lines", "get_line_unwrapped"):
    a, b = getattr(term, name)(-1), getattr(term, name)(999)
    assert type(a) is type(b), (name, a, b)
"#);
    }

    /// RC-092: a rejected screenshot setting is a `ValueError` naming the field.
    #[test]
    fn invalid_screenshot_settings_are_value_errors() {
        Python::attach(|py| {
            let globals = PyDict::new(py);
            globals
                .set_item("Terminal", py.get_type::<PyTerminal>())
                .expect("bind class");
            globals
                .set_item(
                    "PtyTerminal",
                    py.get_type::<crate::python_bindings::pty::PyPtyTerminal>(),
                )
                .expect("bind class");
            globals
                .set_item(
                    "ScreenshotConfig",
                    py.get_type::<crate::python_bindings::screenshot_config::PyScreenshotConfig>(),
                )
                .expect("bind class");
            py.run(
                cr#"
import os, tempfile
path = os.path.join(tempfile.mkdtemp(), "shot.png")
for cls in (Terminal, PtyTerminal):
    term = cls(80, 24)
    for name, kwargs in (("font_size", {"font_size": 0.0}), ("padding_px", {"padding": 5000})):
        config = ScreenshotConfig(**kwargs)
        for call in (
            lambda: term.screenshot(**kwargs),
            lambda: term.screenshot_to_file(path, **kwargs),
            lambda: term.screenshot_config(config),
            lambda: term.screenshot_to_file_config(path, config),
        ):
            try:
                call()
            except ValueError as e:
                assert name in str(e), str(e)
            else:
                raise AssertionError((cls.__name__, name))
assert not os.path.exists(path)
"#,
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    /// RC-147: semantic items report the same position as `detect_file_paths`.
    #[test]
    fn semantic_file_paths_have_row_and_column_the_right_way_round() {
        run(cr#"
term = Terminal(80, 24)
term.process(b"see /usr/local/bin/tool.sh here")
(item,) = [i for i in term.detect_semantic_items() if i.item_type == "filepath"]
assert (item.row, item.col) == (0, 4), (item.row, item.col)
"#);
    }

    /// RC-161: a misspelled keyword is an error.
    #[cfg(feature = "streaming")]
    #[test]
    fn encode_rejects_dropped_keywords() {
        use crate::python_bindings::streaming::{encode_client_message, encode_server_message};
        Python::attach(|py| {
            let globals = PyDict::new(py);
            globals
                .set_item(
                    "client",
                    pyo3::wrap_pyfunction!(encode_client_message, py).expect("wrap"),
                )
                .expect("bind");
            globals
                .set_item(
                    "server",
                    pyo3::wrap_pyfunction!(encode_server_message, py).expect("wrap"),
                )
                .expect("bind");
            py.run(
                cr#"
client("input", data="ls")
client("resize", cols=100, rows=30)
client("mouse", col=1, row=2, event_type="press")
server("output", data="")
for args in (("input", {"dat": "ls"}), ("resize", {"colz": 100}),
             ("resize", {"cols": 70000})):
    try:
        client(args[0], **args[1])
    except ValueError as e:
        assert next(iter(args[1])) in str(e), e
    else:
        raise AssertionError(args)
try:
    server("output", data="x" * (10 * 1024 * 1024))
except ValueError:
    pass
else:
    raise AssertionError("oversize")
"#,
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        });
    }
}
