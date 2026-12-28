//! RTSP request dispatch — routes incoming requests to handlers.
//!
//! Uses a compile-time route table for clean, extensible routing.
//! Auth, Apple-Challenge, and logging are handled as middleware
//! before dispatch.

use crate::proto::digest;
use crate::proto::http::{HttpRequest, HttpResponse};
use crate::raop::handlers_ap1::{self as handlers, RaopConnection};

/// HTTP Digest authentication realm advertised and validated for RTSP auth.
const DIGEST_REALM: &str = "airplay";
/// Server identity advertised on every routed RTSP response.
const RTSP_SERVER_HEADER_VALUE: &str = "AirTunes/105.1";
use crate::raop::handlers_ap2;

/// Handler function signature — all RTSP handlers share this type.
type Handler = fn(&mut RaopConnection, &HttpRequest, &mut HttpResponse) -> Option<Vec<u8>>;

/// Result of route resolution.
enum RouteResolution {
    /// Request is handled inline and has no body.
    NoBody,
    /// Request should be passed to a handler function.
    Handler(Handler),
}

/// A single route entry: HTTP method, URL path, handler function.
struct Route {
    method: &'static str,
    path: &'static str,
    handler: Handler,
}

// The compatibility route requires an exact origin-form target, unlike legacy
// routes that deliberately ignore a query string. Both ingress and dispatch use it.

/// Static route table — checked in order, first match wins.
/// Feature-gated routes are included/excluded at compile time.
const ROUTES: &[Route] = &[
    // --- Authentication & DRM ---
    Route {
        method: "POST",
        path: "/pair-setup",
        handler: handlers_ap2::handle_pair_setup,
    },
    Route {
        method: "POST",
        path: "/pair-verify",
        handler: handlers_ap2::handle_pair_verify,
    },
    Route {
        method: "POST",
        path: "/pair-pin-start",
        handler: handlers_ap2::handle_pair_pin_start,
    },
    Route {
        method: "POST",
        path: "/auth-setup",
        handler: crate::raop::mfi_sap::handle_auth_setup,
    },
    #[cfg(feature = "fairplay")]
    Route {
        method: "POST",
        path: "/fp-setup",
        handler: handlers::handle_fp_setup,
    },
    // --- AP2 POST endpoints ---
    Route {
        method: "POST",
        path: "/feedback",
        handler: handlers_ap2::handle_feedback,
    },
    Route {
        method: "POST",
        path: "/command",
        handler: handlers_ap2::handle_command,
    },
    Route {
        method: "POST",
        path: "/audioMode",
        handler: handlers_ap2::handle_audio_mode,
    },
    // --- Standard RTSP methods ---
    Route {
        method: "OPTIONS",
        path: "*",
        handler: handlers::handle_options,
    },
    Route {
        method: "ANNOUNCE",
        path: "*",
        handler: handlers::handle_announce,
    },
    Route {
        method: "GET_PARAMETER",
        path: "*",
        handler: handlers::handle_get_parameter,
    },
    Route {
        method: "SET_PARAMETER",
        path: "*",
        handler: handlers::handle_set_parameter,
    },
    // --- AP2 RTSP methods ---
    Route {
        method: "SETRATEANCHORTIME",
        path: "*",
        handler: handlers_ap2::handle_set_rate_anchor_time,
    },
    Route {
        method: "SETPEERS",
        path: "*",
        handler: handlers_ap2::handle_set_peers,
    },
    Route {
        method: "SETPEERSX",
        path: "*",
        handler: handlers_ap2::handle_set_peers,
    },
    Route {
        method: "FLUSHBUFFERED",
        path: "*",
        handler: handlers_ap2::handle_flush_buffered,
    },
    // --- Info ---
    Route {
        method: "GET",
        path: "/info",
        handler: handlers_ap2::handle_info,
    },
    // --- HLS (HTTP Live Streaming) ---
];

/// Dispatch an RTSP request: authenticate, resolve route, call handler, build response.
pub(crate) fn dispatch(conn: &mut RaopConnection, request: &HttpRequest) -> HttpResponse {
    let method = request.method().unwrap_or("");
    let url = request.url().unwrap_or("");
    let cseq = request.header("CSeq").unwrap_or("0");

    let mut response = new_response(200, "OK", cseq);
    response.add_header("Apple-Jack-Status", "connected; type=analog");

    // --- Middleware: authentication ---
    if method != "OPTIONS" && !conn.shared.password.is_empty() {
        let authorization = request.header("Authorization");
        if !digest::is_valid(
            DIGEST_REALM,
            &conn.shared.password,
            &conn.nonce,
            method,
            url,
            authorization,
        ) {
            let auth_str = format!(
                "Digest realm=\"{}\", nonce=\"{}\"",
                DIGEST_REALM, conn.nonce
            );
            response = new_response(401, "Unauthorized", cseq);
            response.add_header("WWW-Authenticate", &auth_str);
            response.finish(None);
            return response;
        }
    }

    // --- Middleware: Apple-Challenge ---
    if let Some(challenge) = request.header("Apple-Challenge")
        && let Ok(sig) =
            conn.shared
                .rsakey
                .sign_challenge(challenge, &conn.local_addr, &conn.shared.hwaddr)
    {
        response.add_header("Apple-Response", &sig);
    }

    // --- Route resolution ---
    let response_data = match resolve_handler(conn, request, method, url) {
        Some(RouteResolution::Handler(handler)) => handler(conn, request, &mut response),
        Some(RouteResolution::NoBody) => None,
        None => {
            tracing::debug!(method, url, "Unhandled RTSP request");
            response = new_response(404, "Not Found", cseq);
            response.finish(None);
            return response;
        }
    };
    response.finish(response_data.as_deref());
    response
}

pub(super) fn new_response(status: u16, message: &str, cseq: &str) -> HttpResponse {
    let mut response = HttpResponse::new("RTSP/1.0", status, message);
    response.add_header("CSeq", cseq);
    response.add_header("Server", RTSP_SERVER_HEADER_VALUE);
    response
}

/// Resolve the handler for a request. Checks the route table first,
/// then falls back to special-case handlers for methods that need
/// custom routing logic (SETUP, RECORD, FLUSH, TEARDOWN).
fn resolve_handler(
    conn: &mut RaopConnection,
    request: &HttpRequest,
    method: &str,
    url: &str,
) -> Option<RouteResolution> {
    // 1. Check static route table (exact path or prefix match for query-string routes)
    for route in ROUTES {
        if route.method == method {
            let path = url.split('?').next().unwrap_or(url);
            if route.path == "*" || route.path == path {
                return Some(RouteResolution::Handler(route.handler));
            }
        }
    }

    // 2. Special-case methods with custom routing logic
    match method {
        "SETUP" => resolve_setup(conn, request).map(RouteResolution::Handler),
        "RECORD" => resolve_record(conn).map(RouteResolution::Handler),
        "FLUSH" => {
            handle_flush_inline(conn, request);
            Some(RouteResolution::NoBody)
        }
        "TEARDOWN" => Some(RouteResolution::Handler(handle_teardown as Handler)),
        _ => None,
    }
}

/// SETUP routing: AP1 (Transport header) vs AP2 (binary plist body).
fn resolve_setup(conn: &RaopConnection, request: &HttpRequest) -> Option<Handler> {
    {
        let is_plist = request
            .data()
            .map(|d| d.starts_with(b"bplist"))
            .unwrap_or(false);
        if conn.is_ap2 || is_plist {
            return Some(handlers_ap2::handle_setup);
        }
    }
    let _ = (conn, request); // suppress unused warnings without ap2
    Some(handlers::handle_setup)
}

/// RECORD routing: AP2 has its own handler.
fn resolve_record(conn: &RaopConnection) -> Option<Handler> {
    if conn.is_ap2 {
        return Some(handlers_ap2::handle_record);
    }
    let _ = conn;
    Some(handlers::handle_record)
}

/// FLUSH: parse RTP-Info header and flush the buffer inline.
fn handle_flush_inline(conn: &mut RaopConnection, request: &HttpRequest) {
    if let Some(cmd) = &conn.realtime_cmd {
        let range = request
            .header("RTP-Info")
            .map(parse_rtp_info)
            .unwrap_or_default();
        let _ = cmd.send(crate::raop::buffered_audio::PlayoutCommand::FlushRange(
            range,
        ));
        return;
    }
    if let Some(rtp_info) = request.header("RTP-Info")
        && let Some(seq_str) = rtp_info.strip_prefix("seq=")
        && let Ok(next_seq) = seq_str.parse::<i32>()
        && let Some(rtp) = &conn.raop_rtp
    {
        rtp.flush(next_seq);
    }
}

/// Parse an RTP-Info header (`seq=N;rtptime=M`) into the point playback resumes from.
fn parse_rtp_info(header: &str) -> crate::raop::FlushRange {
    let mut range = crate::raop::FlushRange::default();
    for part in header.split(';') {
        let part = part.trim();
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        match key {
            "seq" => range.until_sequence = value.parse().ok(),
            "rtptime" => range.until_rtp = value.parse().ok(),
            _ => {}
        }
    }
    range
}

/// A stream-scoped AirPlay 2 TEARDOWN can be followed by another SETUP
/// on the same connection. Closing it also drops the Mac's audio route.
fn handle_teardown(
    conn: &mut RaopConnection,
    request: &HttpRequest,
    response: &mut HttpResponse,
) -> Option<Vec<u8>> {
    if conn.is_ap2
        && !request
            .header("Connection")
            .is_some_and(|s| s.eq_ignore_ascii_case("close"))
        && let Some(dict) = request
            .data()
            .and_then(|b| plist::from_bytes::<plist::Dictionary>(b).ok())
        && let Some(streams) = dict.get("streams").and_then(plist::Value::as_array)
        && !streams.is_empty()
    {
        let Some(kinds) = streams
            .iter()
            .map(|s| s.as_dictionary()?.get("type")?.as_unsigned_integer())
            .collect::<Option<Vec<_>>>()
        else {
            *response = new_response(400, "Bad Request", request.header("CSeq").unwrap_or("0"));
            return None;
        };
        for kind in kinds {
            conn.shared.handler.on_teardown(Some(kind));
            let cmd = match kind {
                96 => conn.realtime_cmd.take(),
                103 => conn.playout_cmd.take(),
                _ => None,
            };
            if let Some(cmd) = cmd {
                let _ = cmd.send(crate::raop::buffered_audio::PlayoutCommand::Stop);
            }
        }
        return None;
    }
    conn.shared.handler.on_teardown(None);
    response.add_header("Connection", "close");
    response.set_disconnect(true);
    if let Some(mut rtp) = conn.raop_rtp.take() {
        rtp.stop();
    }
    for cmd in [conn.playout_cmd.take(), conn.realtime_cmd.take()]
        .into_iter()
        .flatten()
    {
        let _ = cmd.send(crate::raop::buffered_audio::PlayoutCommand::Stop);
    }
    None
}

#[cfg(test)]
mod rtp_info_tests {
    use super::parse_rtp_info;

    #[test]
    fn parses_seq_and_rtptime() {
        let r = parse_rtp_info("seq=1234;rtptime=567890");
        assert_eq!(r.until_sequence, Some(1234));
        assert_eq!(r.until_rtp, Some(567_890));
        assert_eq!(r.from_rtp, None);
    }

    #[test]
    fn tolerates_missing_or_odd_fields() {
        let r = parse_rtp_info("seq=7");
        assert_eq!(r.until_sequence, Some(7));
        assert_eq!(r.until_rtp, None);
        assert_eq!(
            parse_rtp_info("garbage"),
            crate::raop::FlushRange::default()
        );
    }
}
