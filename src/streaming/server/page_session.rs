//! Session cookie for the web page's WebSocket under HTTP Basic Auth (RC-031).
//!
//! WebKit sends no `Authorization` header on a WebSocket, so a page load that
//! passed Basic Auth gets a cookie that opens the `/ws` upgrade, and nothing
//! else. Sessions live in this process only and end with the server.

use super::http::check_ws_origin;
use axum::http::{header, HeaderMap, Uri};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};
use subtle::ConstantTimeEq;

const TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Live sessions kept; the oldest goes first.
const MAX_SESSIONS: usize = 256;
/// Base64 of 32 bytes.
const TOKEN_LEN: usize = 43;
/// Same-named cookies tried per request; anyone can send this header. A
/// browser can hold several from stale paths and subdomains.
const MAX_CANDIDATES: usize = 64;

/// Response extension: the request passed HTTP Basic Auth.
#[derive(Clone, Copy)]
pub(super) struct BasicAuthPassed;

struct Session {
    token: String,
    // Both clocks: the monotonic one stops while the host sleeps, and the
    // wall clock can be set back.
    issued: Instant,
    issued_wall: SystemTime,
}

impl Session {
    fn live(&self) -> bool {
        self.issued.elapsed() < TTL && self.issued_wall.elapsed().is_ok_and(|age| age < TTL)
    }
}

#[derive(Default)]
pub(super) struct PageSessions(Mutex<VecDeque<Session>>);

impl PageSessions {
    /// A new token of 256 bits from the OS generator, or `None` if it fails.
    fn issue_at(&self, issued_wall: SystemTime) -> Option<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).ok()?;
        let token =
            base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes);
        let mut sessions = self.0.lock();
        sessions.retain(Session::live);
        while sessions.len() >= MAX_SESSIONS {
            sessions.pop_front();
        }
        sessions.push_back(Session {
            token: token.clone(),
            issued: Instant::now(),
            issued_wall,
        });
        Some(token)
    }

    /// Whether any candidate is a live token. Every candidate is compared
    /// with every session, so timing does not depend on which one matched;
    /// the clocks are read only for a match.
    fn any_live<'a>(&self, candidates: impl Iterator<Item = &'a str>) -> bool {
        let sessions = self.0.lock();
        let mut found = false;
        for token in candidates {
            for session in sessions.iter() {
                if bool::from(session.token.as_bytes().ct_eq(token.as_bytes())) {
                    found |= session.live();
                }
            }
        }
        found
    }

    #[cfg(test)]
    fn is_live(&self, token: &str) -> bool {
        self.any_live(std::iter::once(token))
    }

    /// The `Set-Cookie` value for a page response to a request for `authority`.
    pub(super) fn set_cookie(&self, authority: &str, tls: bool) -> Option<String> {
        let token = self.issue_at(SystemTime::now())?;
        let secure = if tls { "; Secure" } else { "" };
        Some(format!(
            "{}={token}; HttpOnly; SameSite=Strict; Path=/ws; Max-Age={}{secure}",
            cookie_name(authority, tls),
            TTL.as_secs()
        ))
    }

    /// Whether this request may open the WebSocket on its cookie alone.
    ///
    /// The `Origin` must be present, pass the usual policy, and name the very
    /// host and port the request was sent to: `SameSite` counts every port of
    /// a host as one site, and the default policy admits every loopback origin.
    pub(super) fn admits_upgrade(
        &self,
        headers: &HeaderMap,
        uri: &Uri,
        tls: bool,
        allowed_origins: Option<&[String]>,
    ) -> bool {
        let text = |name| headers.get(name).and_then(|v| v.to_str().ok());
        if !text(header::UPGRADE).is_some_and(|v| v.eq_ignore_ascii_case("websocket")) {
            return false;
        }
        let (Some(origin), Some(authority)) =
            (text(header::ORIGIN), request_authority(headers, uri))
        else {
            return false;
        };
        if !same_origin(origin, authority, tls) || !check_ws_origin(Some(origin), allowed_origins) {
            return false;
        }
        let name = cookie_name(authority, tls);
        let candidates = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .filter(|(key, token)| *key == name && token.len() == TOKEN_LEN)
            .map(|(_, token)| token)
            .take(MAX_CANDIDATES);
        self.any_live(candidates)
    }
}

/// Whether `origin` names the host and port in `authority`, an omitted port
/// being the origin scheme's default. A TLS listener takes only `https`; a
/// plain one also takes it, for a TLS-terminating proxy that keeps `Host`.
fn same_origin(origin: &str, authority: &str, tls: bool) -> bool {
    let Some((scheme, origin_authority)) = origin.split_once("://") else {
        return false;
    };
    let default = match scheme {
        "https" => 443,
        "http" if !tls => 80,
        _ => return false,
    };
    let parts = |authority| {
        let (host, port) = split_authority(authority)?;
        Some((host.to_ascii_lowercase(), port.unwrap_or(default)))
    };
    parts(origin_authority).is_some_and(|origin| parts(authority) == Some(origin))
}

/// `host[:port]`, an IPv6 literal in brackets. `None` if the port is not one.
fn split_authority(authority: &str) -> Option<(&str, Option<u16>)> {
    let host_end = match authority.find(']') {
        Some(bracket) => bracket + 1,
        None => authority.find(':').unwrap_or(authority.len()),
    };
    let (host, rest) = authority.split_at(host_end);
    match rest.strip_prefix(':') {
        Some(port) => Some((host, Some(port.parse().ok()?))),
        None => rest.is_empty().then_some((host, None)),
    }
}

/// The host and port the client addressed: `Host`, or the URI authority that
/// replaces it on HTTP/2.
pub(super) fn request_authority<'a>(headers: &'a HeaderMap, uri: &'a Uri) -> Option<&'a str> {
    match headers.get(header::HOST) {
        Some(host) => host.to_str().ok(),
        None => uri.authority().map(|a| a.as_str()),
    }
}

/// Cookies are shared between the ports of a host, so the name carries it.
fn cookie_name(authority: &str, tls: bool) -> String {
    let port = split_authority(authority)
        .and_then(|(_, port)| port)
        .unwrap_or(if tls { 443 } else { 80 });
    format!("par_term_ws_{port}")
}

#[cfg(test)]
#[path = "page_session_tests.rs"]
mod tests;
