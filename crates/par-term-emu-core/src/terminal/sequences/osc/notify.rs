//! Notification and progress OSC sequence handling
//!
//! Capability boundary (ARC-002): OSC 9 / 777 / 99 notifications and OSC 9;4 /
//! 934 progress bars are free functions over the notification state, the
//! progress state, and the event broker, not `&mut Terminal`.

use super::join_params;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};

use crate::debug;
use crate::terminal::notification::Urgency;
use crate::terminal::progress::{ProgressBar, ProgressBarCommand, ProgressState};
use crate::terminal::{EventBroker, Notification, NotificationState, ProgressBellState};

/// cap: Unfinished OSC 99 notifications held at once; the oldest is dropped.
const MAX_PENDING_NOTIFICATIONS: usize = 32;

/// cap: Bytes of an OSC 99 id, or of one chunk's action list.
const MAX_NOTIFICATION_KEY_BYTES: usize = 1024;

/// cap: Title or body bytes collected for one unfinished OSC 99 notification.
const MAX_PENDING_NOTIFICATION_BYTES: usize = 64 * 1024;

pub(crate) fn handle_osc_notify(
    notifications: &mut NotificationState,
    progress: &mut ProgressBellState,
    events: &mut EventBroker,
    command: &str,
    params: &[&[u8]],
) {
    match command {
        "9" if params.len() >= 2 => {
            if let Ok(param1) = std::str::from_utf8(params[1]) {
                let param1 = param1.trim();
                if param1 == "4" {
                    handle_osc9_progress(progress, &params[2..]);
                } else {
                    // The parser split the text at every `;`.
                    if let Ok(text) = String::from_utf8(join_params(params, 1)) {
                        let notification =
                            Notification::new(String::new(), text.trim().to_string());
                        notifications.enqueue(notification);
                    }
                }
            }
        }
        "777" if params.len() >= 4 => {
            if let Ok(action) = std::str::from_utf8(params[1]) {
                if action == "notify" {
                    if let (Ok(title), Ok(message)) = (
                        std::str::from_utf8(params[2]),
                        String::from_utf8(join_params(params, 3)),
                    ) {
                        let notification = Notification::new(title.to_string(), message);
                        notifications.enqueue(notification);
                    }
                }
            }
        }
        "934" => {
            handle_osc934(progress, events, params);
        }
        "99" if params.len() > 2 => {
            let payload = join_params(params, 2);
            handle_osc99(notifications, &[params[1], &payload]);
        }
        "99" => {
            handle_osc99(notifications, &params[1..]);
        }
        _ => {}
    }
}

/// Handle OSC 99 (Kitty desktop notification protocol).
///
/// Format: `OSC 99 ; <metadata> ; <payload> ST` where `<metadata>` is zero
/// or more colon-separated `key=value` pairs. `params[0]` is the metadata
/// segment and `params[1..]` is the payload segment(s).
///
/// Supported metadata keys: `i` (id, for grouping/updating), `d` (done:
/// `0` = more chunks follow, `1` = last chunk, default `1`), `p` (payload
/// type: `title` default or `body`; `?`, `close` and `alive` are ignored
/// whole, and the payload of any other type is dropped), `e` (encoding: `0` raw default, `1`
/// base64), `u` (urgency: `0` low, `1` normal default, `2` critical), `a`
/// (comma-separated actions, e.g. `focus,report`). Unknown keys are
/// ignored for forward compatibility.
pub(crate) fn handle_osc99(notifications: &mut NotificationState, params: &[&[u8]]) {
    if params.is_empty() {
        return;
    }

    let metadata = match std::str::from_utf8(params[0]) {
        Ok(s) => s,
        Err(_) => return,
    };

    let mut id: Option<String> = None;
    let mut done = true;
    let mut payload_type = "title";
    let mut base64_encoded = false;
    let mut urgency: Option<Urgency> = None;
    let mut actions: Option<Vec<String>> = None;

    for pair in metadata.split(':') {
        if pair.is_empty() {
            continue;
        }
        let mut kv = pair.splitn(2, '=');
        let key = kv.next().unwrap_or("");
        let value = kv.next().unwrap_or("");
        match key {
            "i" => id = Some(value.to_string()),
            "d" => done = value != "0",
            "p" => payload_type = value,
            "e" => base64_encoded = value == "1",
            "u" => urgency = Some(Urgency::from_param(value)),
            "a" => {
                actions = Some(
                    value
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect(),
                );
            }
            _ => {
                // Unknown key: ignore for forward compatibility.
            }
        }
    }

    // A support query, a close and an alive poll say nothing about the text
    // of a notification, pending or new.
    if matches!(payload_type, "?" | "close" | "alive") {
        return;
    }
    // Icons, buttons and unknown types are dropped undecoded. The rest of the
    // message still applies, so its `d=1` finishes the notification.
    let is_body = payload_type == "body";
    let is_text = is_body || payload_type == "title";

    // Rejoin remaining params with ';' - a raw (non-base64) payload could
    // contain literal ';' bytes that VTE's OSC splitting breaks apart.
    let mut payload_bytes: Vec<u8> = Vec::new();
    for (idx, part) in params[1..].iter().enumerate() {
        if idx > 0 {
            payload_bytes.push(b';');
        }
        payload_bytes.extend_from_slice(part);
    }

    let payload_text = if !is_text {
        String::new()
    } else if base64_encoded {
        match BASE64.decode(&payload_bytes) {
            Ok(decoded) => String::from_utf8_lossy(&decoded).into_owned(),
            Err(_) => {
                debug::log(
                    debug::DebugLevel::Debug,
                    "OSC99",
                    "Failed to base64-decode notification payload",
                );
                return;
            }
        }
    } else {
        String::from_utf8_lossy(&payload_bytes).into_owned()
    };

    let id_bytes = id.as_ref().map_or(0, String::len);
    let action_bytes = actions
        .as_ref()
        .map_or(0, |list| list.iter().map(|a| a.len() + 1).sum());
    if id_bytes > MAX_NOTIFICATION_KEY_BYTES || action_bytes > MAX_NOTIFICATION_KEY_BYTES {
        return;
    }

    let key = id.clone().unwrap_or_default();
    // Chunks of a notification that never finishes must not accumulate.
    if !notifications.osc99_pending.contains_key(&key) {
        while notifications.osc99_order.len() >= MAX_PENDING_NOTIFICATIONS {
            if let Some(oldest) = notifications.osc99_order.pop_front() {
                notifications.osc99_pending.remove(&oldest);
            }
        }
        notifications.osc99_order.push_back(key.clone());
    }
    let entry = notifications.osc99_pending.entry(key.clone()).or_default();

    if id.is_some() {
        entry.id = id;
    }
    let text = if is_body {
        &mut entry.body
    } else {
        &mut entry.title
    };
    let room = MAX_PENDING_NOTIFICATION_BYTES.saturating_sub(text.len());
    text.push_str(&payload_text[..payload_text.floor_char_boundary(room)]);
    if let Some(u) = urgency {
        entry.urgency = u;
    }
    if let Some(a) = actions {
        entry.actions = a;
    }

    if !done {
        return;
    }

    notifications.osc99_order.retain(|k| *k != key);
    if let Some(partial) = notifications.osc99_pending.remove(&key) {
        if partial.title.is_empty() && partial.body.is_empty() {
            return;
        }
        // No explicit body chunk arrived: treat the accumulated title text
        // as the message, mirroring OSC 9/777's single-string semantics.
        let (title, message) = if partial.body.is_empty() {
            (String::new(), partial.title)
        } else {
            (partial.title, partial.body)
        };
        crate::debug_log!(
            "OSC99",
            "Notification: id={:?}, urgency={:?}, actions={:?}",
            partial.id,
            partial.urgency,
            partial.actions
        );
        let notification = Notification::with_metadata(
            title,
            message,
            partial.id,
            partial.urgency,
            partial.actions,
        );
        notifications.enqueue(notification);
    }
}

pub(crate) fn handle_osc9_progress(progress_state: &mut ProgressBellState, params: &[&[u8]]) {
    if params.is_empty() {
        return;
    }

    let state_param = match std::str::from_utf8(params[0]) {
        Ok(s) => s.trim(),
        Err(_) => return,
    };

    let state_num: u8 = match state_param.parse() {
        Ok(n) => n,
        Err(_) => return,
    };

    let state = ProgressState::from_param(state_num);

    let progress = if state.requires_progress() && params.len() >= 2 {
        match std::str::from_utf8(params[1]) {
            Ok(s) => s.trim().parse::<u8>().unwrap_or(0).min(100),
            Err(_) => 0,
        }
    } else {
        0
    };

    progress_state.progress_bar = ProgressBar::new(state, progress);

    crate::debug_log!(
        "OSC9",
        "Progress bar: state={}, progress={}",
        state.description(),
        progress
    );
}

pub(crate) fn handle_osc934(
    progress: &mut ProgressBellState,
    events: &mut EventBroker,
    params: &[&[u8]],
) {
    match ProgressBarCommand::parse(params) {
        Some(ProgressBarCommand::Set(bar)) => {
            crate::debug_log!(
                "OSC934",
                "Set progress bar: id={}, state={}, percent={}, label={:?}",
                bar.id,
                bar.state.description(),
                bar.percent,
                bar.label
            );
            progress.set_named(bar, events);
        }
        Some(ProgressBarCommand::Remove(id)) => {
            crate::debug_log!("OSC934", "Remove progress bar: id={}", id);
            progress.remove_named(&id, events);
        }
        Some(ProgressBarCommand::RemoveAll) => {
            debug::log(
                debug::DebugLevel::Debug,
                "OSC934",
                "Remove all progress bars",
            );
            progress.remove_all_named(events);
        }
        None => {
            debug::log(
                debug::DebugLevel::Debug,
                "OSC934",
                "Failed to parse OSC 934 sequence",
            );
        }
    }
}

#[cfg(test)]
mod osc99_tests {
    use super::*;
    use crate::terminal::Terminal;

    #[test]
    fn test_osc99_simple_single_chunk() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b]99;;Hello\x1b\\");
        let notifications = term.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].title, "");
        assert_eq!(notifications[0].message, "Hello");
        assert_eq!(notifications[0].id, None);
    }

    #[test]
    fn test_osc99_multi_chunk_title_then_body() {
        let mut term = Terminal::new(80, 24);
        // First chunk: title, not done yet.
        term.process(b"\x1b]99;i=x:d=0:p=title;Hi\x1b\\");
        assert_eq!(term.notifications().len(), 0);
        // Second chunk: body, marks the notification done.
        term.process(b"\x1b]99;i=x:d=1:p=body;There\x1b\\");
        let notifications = term.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].title, "Hi");
        assert_eq!(notifications[0].message, "There");
        assert_eq!(notifications[0].id.as_deref(), Some("x"));
    }

    #[test]
    fn test_osc99_base64_payload() {
        let mut term = Terminal::new(80, 24);
        let encoded = BASE64.encode(b"Hello");
        let seq = format!("\x1b]99;e=1;{}\x1b\\", encoded);
        term.process(seq.as_bytes());
        let notifications = term.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].message, "Hello");
    }

    #[test]
    fn test_osc99_urgency_and_actions() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b]99;u=2:a=focus,report;Alert\x1b\\");
        let notifications = term.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].urgency, Urgency::Critical);
        assert_eq!(
            notifications[0].actions,
            vec!["focus".to_string(), "report".to_string()]
        );
    }

    #[test]
    fn test_osc99_unknown_key_ignored() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b]99;x=weird:p=body;Body text\x1b\\");
        let notifications = term.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].title, "");
        assert_eq!(notifications[0].message, "Body text");
    }

    #[test]
    fn test_osc99_default_urgency_is_normal() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b]99;;Plain\x1b\\");
        assert_eq!(term.notifications()[0].urgency, Urgency::Normal);
        assert!(term.notifications()[0].actions.is_empty());
    }
}
