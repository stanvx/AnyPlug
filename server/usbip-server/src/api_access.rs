//! Who may use the REST API.
//!
//! The API can connect and disconnect devices, so a web site that a user merely
//! visits must not reach it, and neither may other users of the computer. Every
//! request therefore needs a token. Three checks, in this order:
//!
//! 1. The `Host` header has to name this computer. A web site can point its own
//!    name at 127.0.0.1 (DNS rebinding), but the browser still sends that name.
//! 2. An `Origin` header has to be the API itself or an allowed web site. This
//!    also covers the WebSocket, to which CORS does not apply.
//! 3. The token, as `Authorization: Bearer TOKEN`, or for the WebSocket, where
//!    browsers cannot set headers, as the subprotocol `anyplug.token.TOKEN`.
//!    It is not accepted in the URL, which ends up in logs and histories.

use std::net::IpAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::Router;
use tower_http::cors::CorsLayer;
use tracing::warn;

use usbip_core::error::{ErrorKind, UsbIpResult};
use usbip_core::state::StateDir;

/// The only path that needs no token.
pub const HEALTH_PATH: &str = "/api/health";
/// The WebSocket subprotocol that carries events.
pub const EVENTS_PROTOCOL: &str = "anyplug.events";
const TOKEN_PROTOCOL_PREFIX: &str = "anyplug.token.";

const TOKEN_FILE: &str = "api-token";
/// Sets the token instead of the file, for containers.
pub const TOKEN_VARIABLE: &str = "ANYPLUG_API_TOKEN";
const MIN_TOKEN_LENGTH: usize = 16;

/// Command line settings of the API.
#[derive(Debug, Clone)]
pub struct ApiOptions {
    pub bind_address: String,
    pub port: u16,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
}

/// The token of this installation, created the first time.
pub fn token(state: &StateDir, renew: bool) -> UsbIpResult<String> {
    if let Some(token) = token_from_environment()? {
        if renew {
            return Err(ErrorKind::InvalidMessage(format!(
                "the token is set by {TOKEN_VARIABLE}; change it there and restart the server"
            ))
            .into());
        }
        return Ok(token);
    }
    let _lock = state.lock()?;
    if let (false, Some(token)) = (renew, read_token(state)?) {
        return Ok(token);
    }
    let token = usbip_core::state::random_token()?;
    state.write(TOKEN_FILE, &token)?;
    Ok(token)
}

fn token_from_environment() -> UsbIpResult<Option<String>> {
    let token = std::env::var(TOKEN_VARIABLE).ok().filter(|t| !t.is_empty());
    if let Some(token) = &token {
        let printable = token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
        if token.len() < MIN_TOKEN_LENGTH || !printable {
            return Err(ErrorKind::InvalidMessage(format!(
                "{TOKEN_VARIABLE} needs at least {MIN_TOKEN_LENGTH} letters, digits, - or _"
            ))
            .into());
        }
    }
    Ok(token)
}

fn read_token(state: &StateDir) -> UsbIpResult<Option<String>> {
    let token = state.read(TOKEN_FILE)?.map(|token| token.trim().to_string());
    Ok(token.filter(|token| token.len() >= MIN_TOKEN_LENGTH))
}

/// Where the token is looked up for each request.
#[derive(Debug, Clone)]
pub enum TokenSource {
    Fixed(String),
    /// Read every time, so that a renewed token replaces the old one at once.
    File(StateDir),
}

impl TokenSource {
    /// The token of this installation, created if there is none yet.
    pub fn open(state: StateDir) -> UsbIpResult<Self> {
        let token = token(&state, false)?;
        Ok(match token_from_environment()? {
            Some(_) => Self::Fixed(token),
            None => Self::File(state),
        })
    }

    fn matches(&self, given: &str) -> bool {
        let expected = match self {
            Self::Fixed(token) => Some(token.clone()),
            Self::File(state) => read_token(state).unwrap_or_else(|e| {
                warn!("cannot read the API token: {}", e.kind());
                None
            }),
        };
        expected.is_some_and(|expected| same(given.as_bytes(), expected.as_bytes()))
    }
}

/// The rules, fixed when the server starts, except for a renewed token.
#[derive(Debug)]
pub struct ApiAccess {
    token: TokenSource,
    hosts: Vec<String>,
    origins: Vec<String>,
}

impl ApiAccess {
    /// `allowed_origins` are like `http://localhost:3000`, without a path.
    pub fn new(
        token: TokenSource,
        allowed_hosts: &[String],
        allowed_origins: &[String],
    ) -> UsbIpResult<Self> {
        let own_name = gethostname::gethostname().to_string_lossy().to_lowercase();
        let mut hosts = vec!["localhost".to_string(), format!("{own_name}.local"), own_name];
        hosts.extend(allowed_hosts.iter().map(|host| host.to_lowercase()));
        let origins = allowed_origins.iter().map(|origin| {
            let normal = origin.trim_end_matches('/').to_lowercase();
            let valid = normal.parse::<Uri>().is_ok_and(|uri| {
                matches!(uri.scheme_str(), Some("http" | "https"))
                    && uri.path() == "/"
                    && uri.query().is_none()
            });
            valid.then_some(normal).ok_or_else(|| {
                let message = format!("{origin:?} is not an origin such as http://localhost:3000");
                ErrorKind::InvalidMessage(message).into()
            })
        });
        Ok(Self { token, hosts, origins: origins.collect::<UsbIpResult<_>>()? })
    }

    /// Put the checks in front of all routes of `router`.
    pub fn protect(self, router: Router) -> Router {
        let access = Arc::new(self);
        let mut router = router.layer(from_fn_with_state(access.clone(), check_token));
        if !access.origins.is_empty() {
            let origins = access.origins.iter().filter_map(|o| HeaderValue::from_str(o).ok());
            let cors = CorsLayer::new()
                .allow_origin(origins.collect::<Vec<_>>())
                .allow_methods([Method::GET, Method::POST, Method::PUT])
                .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE]);
            // Outside of the token check, since preflight requests have none.
            router = router.layer(cors);
        }
        router.layer(from_fn_with_state(access, check_source))
    }

    fn accepts_host(&self, host: &str) -> bool {
        let name = host_name(host).to_lowercase();
        // An address cannot be rebound: the browser was sent right here.
        let address = name.trim_start_matches('[').trim_end_matches(']');
        address.parse::<IpAddr>().is_ok() || self.hosts.contains(&name)
    }

    fn accepts_origin(&self, origin: &str, host: &str) -> bool {
        let origin = origin.to_lowercase();
        let own = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"));
        own == Some(host.to_lowercase().as_str()) || self.origins.contains(&origin)
    }

    fn source_problem(&self, request: &Request<Body>) -> Option<(StatusCode, &'static str)> {
        let text = |name| request.headers().get(name).map(|value| value.to_str());
        let host = match text(header::HOST) {
            Some(host) => host.unwrap_or_default(),
            // HTTP/2 has it in the URI.
            None => request.uri().authority().map_or("", |authority| authority.as_str()),
        };
        if !self.accepts_host(host) {
            let message = "this host name is not allowed; see --api-allow-host";
            return Some((StatusCode::MISDIRECTED_REQUEST, message));
        }
        let origin = text(header::ORIGIN)?;
        if origin.is_ok_and(|origin| self.accepts_origin(origin, host)) {
            return None;
        }
        Some((StatusCode::FORBIDDEN, "this web site is not allowed; see --api-allow-origin"))
    }

    fn accepts_token(&self, headers: &HeaderMap) -> bool {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim());
        let protocol = headers
            .get_all(header::SEC_WEBSOCKET_PROTOCOL)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .find_map(|protocol| protocol.trim().strip_prefix(TOKEN_PROTOCOL_PREFIX));
        bearer.or(protocol).is_some_and(|token| self.token.matches(token))
    }
}

/// The host without the port; an IPv6 address keeps its brackets.
fn host_name(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => name,
        _ => host,
    }
}

/// Compare without revealing, through the time it takes, how much is right.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (a, b)| acc | (a ^ b)) == 0
}

async fn check_source(
    State(access): State<Arc<ApiAccess>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    match access.source_problem(&request) {
        Some((status, message)) => refuse(status, message),
        None => next.run(request).await,
    }
}

async fn check_token(
    State(access): State<Arc<ApiAccess>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.uri().path() == HEALTH_PATH || access.accepts_token(request.headers()) {
        return next.run(request).await;
    }
    let mut response = refuse(
        StatusCode::UNAUTHORIZED,
        "missing or wrong token; \"usbip-server token\" prints the right one",
    );
    response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

fn refuse(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({
        "correlation_id": uuid::Uuid::now_v7().to_string(),
        "category": "permanent",
        "message": message,
    });
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> ApiAccess {
        let origins = ["http://console.example:3000/".to_string()];
        ApiAccess::new(TokenSource::Fixed("secret".into()), &["Pi.lan".to_string()], &origins)
            .unwrap()
    }

    #[test]
    fn hosts() {
        let access = access();
        for host in
            ["localhost", "LOCALHOST:3241", "127.0.0.1:3241", "[::1]:3241", "[::1]", "pi.lan:80"]
        {
            assert!(access.accepts_host(host), "{host}");
        }
        for host in
            ["", "evil.example", "evil.example:3241", "127.0.0.1.evil.example", "localhost.evil"]
        {
            assert!(!access.accepts_host(host), "{host}");
        }
    }

    #[test]
    fn origins() {
        let access = access();
        assert!(access.accepts_origin("http://localhost:3241", "localhost:3241"));
        assert!(access.accepts_origin("http://console.example:3000", "localhost:3241"));
        for origin in ["null", "http://localhost:3000", "http://console.example", "https://evil"] {
            assert!(!access.accepts_origin(origin, "localhost:3241"), "{origin}");
        }
        for bad in ["*", "localhost:3000", "http://a/b", "ftp://a"] {
            assert!(
                ApiAccess::new(TokenSource::Fixed(String::new()), &[], &[bad.to_string()]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_token_is_permanent_until_renewed() {
        let dir = tempfile::tempdir().unwrap();
        let state = StateDir::open(Some(dir.path())).unwrap();
        let first = token(&state, false).unwrap();
        assert_eq!(first.len(), 64);
        let running = TokenSource::open(state.clone()).unwrap();
        assert!(running.matches(&first));
        assert_eq!(token(&state, false).unwrap(), first);
        let second = token(&state, true).unwrap();
        assert_ne!(second, first);
        assert!(running.matches(&second) && !running.matches(&first));
        assert_eq!(token(&state, false).unwrap(), second);
    }
}
