//! Pure request handler for a possible remote summary, with no socket or TLS.
//! Do not expose this without a verified HTTPS listener, bounded HTTP parser,
//! rate limits, credential delivery and appropriate response headers.
use crate::{remote_access::RemoteGrant, remote_http::RemoteRequest, remote_summary};
use dm_store::DownloadRow;
use std::time::Instant;

#[derive(Debug, PartialEq, Eq)]
pub struct RemoteResponse {
    pub status: u16,
    pub body: String,
}

/// Handle the only allowed operation. Header values and path must be supplied
/// verbatim by a trusted bounded HTTP parser; duplicate headers must be
/// rejected there. Never return internal errors, URLs or credential details.
#[allow(clippy::too_many_arguments)]
pub fn route_summary(
    grant: &RemoteGrant,
    method: &str,
    path: &str,
    host: &str,
    origin: &str,
    authorization: &str,
    body: &[u8],
    rows: &[DownloadRow],
    now: Instant,
) -> RemoteResponse {
    let forbidden = || RemoteResponse {
        status: 403,
        body: "{\"error\":\"access denied\"}".into(),
    };
    if !body.is_empty()
        || method.len() > 16
        || path.len() > 256
        || origin.len() > 2048
        || authorization.len() > 128
        || !grant.permits_host(host)
    {
        return forbidden();
    }
    let Some(token) = authorization.strip_prefix("Bearer ") else {
        return forbidden();
    };
    if !grant.permits(method, path, origin, token, now) {
        return forbidden();
    }
    let Ok(summary) = remote_summary::summarize(rows) else {
        return RemoteResponse {
            status: 503,
            body: "{\"error\":\"summary unavailable\"}".into(),
        };
    };
    match serde_json::to_string(&summary) {
        Ok(body) => RemoteResponse { status: 200, body },
        Err(_) => RemoteResponse {
            status: 503,
            body: "{\"error\":\"summary unavailable\"}".into(),
        },
    }
}

/// Connect a parsed request to a bounded source only after authorization.
/// The loader must return no more than 1000 rows and must not expose detailed
/// failures. This function does not write HTTP headers or open a socket.
pub fn handle_request(
    grant: &RemoteGrant,
    request: &RemoteRequest,
    now: Instant,
    load_rows: impl FnOnce() -> Result<Vec<DownloadRow>, ()>,
) -> RemoteResponse {
    let origin = request.origin.as_deref().unwrap_or("");
    let authorization = request.authorization.as_deref().unwrap_or("");
    let initial = route_summary(
        grant,
        &request.method,
        &request.path,
        &request.host,
        origin,
        authorization,
        &[],
        &[],
        now,
    );
    if initial.status != 200 {
        return initial;
    }
    match load_rows() {
        Ok(rows) => route_summary(
            grant,
            &request.method,
            &request.path,
            &request.host,
            origin,
            authorization,
            &[],
            &rows,
            now,
        ),
        Err(()) => RemoteResponse {
            status: 503,
            body: "{\"error\":\"summary unavailable\"}".into(),
        },
    }
}
