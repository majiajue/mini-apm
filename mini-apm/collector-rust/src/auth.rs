use anyhow::{Context, Result, ensure};
use axum::{
    body::{HttpBody, to_bytes},
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Version, header},
    middleware::Next,
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

use crate::{App, audit::Audit};

pub const DEFAULT_TENANT: &str = "default";
const SESSION_COOKIE: &str = "mini_apm_session";
const SESSION_SECONDS: u64 = 3600;
const MAX_SESSIONS: usize = 1024;
const LOGIN_HTML: &str = include_str!("login.html");
const MAX_TENANTS: usize = 16;
const MAX_CREDENTIALS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Ingest,
    Query,
    Admin,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ingest => "ingest",
            Self::Query => "query",
            Self::Admin => "admin",
        }
    }
}

#[derive(Clone)]
pub struct Principal {
    pub tenant: Arc<str>,
    pub id: Arc<str>,
    pub role: Role,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    tenants: Vec<Tenant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tenant {
    id: String,
    credentials: Vec<Credential>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Credential {
    id: String,
    role: Role,
    token_file: PathBuf,
}

type TokenHash = [u8; 32];
pub struct Auth {
    keys: Vec<(TokenHash, Principal)>,
    tenants: Vec<Arc<str>>,
    sessions: Mutex<HashMap<TokenHash, (Instant, Principal)>>,
    secure_cookie: bool,
}

pub struct Runtime {
    pub auth: Option<Auth>,
    pub collectors: HashMap<Arc<str>, App>,
    pub audit: Option<Audit>,
}

fn hash(token: &str) -> TokenHash {
    Sha256::digest(token.as_bytes()).into()
}

fn read_small(path: &Path, max: usize, private: bool) -> Result<String> {
    ensure!(
        fs::metadata(path)?.is_file(),
        "configuration file must be regular"
    );
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= max as u64,
        "invalid configuration file size"
    );
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o077 == 0,
            "configuration file must be owner-only"
        );
    }
    let mut data = String::new();
    file.take(max as u64 + 1).read_to_string(&mut data)?;
    ensure!(data.len() <= max, "configuration file is too large");
    Ok(data)
}

fn token_hash(path: &Path) -> Result<TokenHash> {
    let data = read_small(path, 256, true)?;
    let value = data.trim();
    ensure!(
        (32..=128).contains(&value.len())
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
        "token must contain 32 to 128 URL-safe characters"
    );
    Ok(hash(value))
}

fn safe_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 48
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

impl Auth {
    pub fn from_env(port: u16, tls: bool) -> Result<Option<Self>> {
        let names = [
            ("MINI_INGEST_TOKEN_FILE", Role::Ingest),
            ("MINI_QUERY_TOKEN_FILE", Role::Query),
            ("MINI_ADMIN_TOKEN_FILE", Role::Admin),
        ];
        let (config, directory) = if let Some(config_file) = env::var_os("MINI_TENANT_CONFIG") {
            ensure!(tls, "tenant configuration requires HTTPS");
            let file = PathBuf::from(config_file);
            let raw =
                read_small(&file, 128 * 1024, true).context("invalid tenant configuration file")?;
            let config = serde_json::from_str(&raw)
                .map_err(|_| anyhow::anyhow!("invalid tenant configuration JSON"))?;
            (
                config,
                file.parent()
                    .context("tenant configuration directory")?
                    .to_path_buf(),
            )
        } else {
            ensure!(port != 7072, "MINI_TENANT_CONFIG is required for 7072");
            if env::var("MINI_AUTH_REQUIRED").as_deref() != Ok("1")
                && names.iter().all(|(name, _)| env::var_os(name).is_none())
            {
                return Ok(None);
            }
            let credentials = names
                .into_iter()
                .map(|(name, role)| {
                    let token_file =
                        env::var_os(name).with_context(|| format!("{name} is required"))?;
                    Ok(Credential {
                        id: role.as_str().into(),
                        role,
                        token_file: token_file.into(),
                    })
                })
                .collect::<Result<_>>()?;
            (
                Config {
                    tenants: vec![Tenant {
                        id: DEFAULT_TENANT.into(),
                        credentials,
                    }],
                },
                PathBuf::new(),
            )
        };
        ensure!(
            (1..=MAX_TENANTS).contains(&config.tenants.len()),
            "invalid tenant count"
        );
        let mut keys = Vec::new();
        let mut unique = HashSet::new();
        let mut tenants: Vec<Arc<str>> = Vec::new();
        for tenant in config.tenants {
            ensure!(safe_label(&tenant.id), "invalid tenant ID");
            let id: Arc<str> = Arc::from(tenant.id);
            ensure!(!tenants.contains(&id), "duplicate tenant ID");
            let mut actors = HashSet::new();
            for role in [Role::Ingest, Role::Query, Role::Admin] {
                ensure!(
                    tenant.credentials.iter().any(|c| c.role == role),
                    "tenant requires all three roles"
                );
            }
            for credential in tenant.credentials {
                ensure!(keys.len() < MAX_CREDENTIALS, "too many credentials");
                ensure!(
                    safe_label(&credential.id) && actors.insert(credential.id.clone()),
                    "invalid or duplicate actor ID"
                );
                let token = token_hash(&directory.join(credential.token_file))
                    .context("invalid credential file")?;
                ensure!(
                    unique.insert(token),
                    "credential tokens must be globally distinct"
                );
                keys.push((
                    token,
                    Principal {
                        tenant: id.clone(),
                        id: Arc::from(credential.id),
                        role: credential.role,
                    },
                ));
            }
            tenants.push(id);
        }
        Ok(Some(Self {
            keys,
            tenants,
            sessions: Mutex::new(HashMap::new()),
            secure_cookie: tls || env::var("MINI_AUTH_SECURE_COOKIE").as_deref() == Ok("1"),
        }))
    }

    pub fn tenants(&self) -> &[Arc<str>] {
        &self.tenants
    }

    fn principal(&self, token: &str) -> Option<Principal> {
        if !(32..=128).contains(&token.len()) {
            return None;
        }
        let digest = hash(token);
        let mut actor = None;
        for (key, principal) in &self.keys {
            if bool::from(digest.ct_eq(key)) {
                actor = Some(principal.clone());
            }
        }
        actor
    }

    fn browser_principal(&self, headers: &HeaderMap) -> Option<Principal> {
        let token = cookie(headers)?;
        let sessions = self.sessions.lock().ok()?;
        let (until, principal) = sessions.get(&hash(token))?;
        (*until > Instant::now()).then(|| principal.clone())
    }

    fn cookie_header(&self, value: &str, age: u64) -> String {
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        format!(
            "{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}"
        )
    }

    fn browser_origin_ok(&self, request: &Request) -> bool {
        let headers = request.headers();
        if let Some(site) = headers.get("sec-fetch-site")
            && site != "same-origin"
            && site != "none"
        {
            return false;
        }
        let Some(origin) = headers.get(header::ORIGIN) else {
            return true;
        };
        let host = request
            .uri()
            .authority()
            .map(|v| v.as_str())
            .or_else(|| headers.get(header::HOST).and_then(|h| h.to_str().ok()));
        let scheme = if self.secure_cookie { "https" } else { "http" };
        host.is_some_and(|host| {
            origin
                .to_str()
                .is_ok_and(|v| v == format!("{scheme}://{host}"))
        })
    }

    async fn login(&self, request: Request) -> (Option<Principal>, Response) {
        if !self.browser_origin_ok(&request) {
            return (None, denied(StatusCode::FORBIDDEN));
        }
        let is_json = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"));
        if !is_json {
            return (None, denied(StatusCode::UNSUPPORTED_MEDIA_TYPE));
        }
        let previous = cookie(request.headers()).map(hash);
        let Ok(Ok(body)) =
            tokio::time::timeout(Duration::from_secs(5), to_bytes(request.into_body(), 4096)).await
        else {
            return (None, denied(StatusCode::BAD_REQUEST));
        };
        let Ok(data) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (None, denied(StatusCode::BAD_REQUEST));
        };
        let principal = data
            .get("token")
            .and_then(|v| v.as_str())
            .and_then(|token| self.principal(token));
        let Some(actor) = principal.as_ref().filter(|p| p.role != Role::Ingest) else {
            return (principal, denied(StatusCode::UNAUTHORIZED));
        };
        let mut bytes = [0u8; 32];
        if getrandom::fill(&mut bytes).is_err() {
            return (principal, denied(StatusCode::SERVICE_UNAVAILABLE));
        }
        let session = hex::encode(bytes);
        let now = Instant::now();
        let Ok(mut sessions) = self.sessions.lock() else {
            return (principal, denied(StatusCode::SERVICE_UNAVAILABLE));
        };
        sessions.retain(|_, (until, _)| *until > now);
        if let Some(previous) = previous {
            sessions.remove(&previous);
        }
        if sessions.len() >= MAX_SESSIONS {
            return (principal, denied(StatusCode::SERVICE_UNAVAILABLE));
        }
        sessions.insert(
            hash(&session),
            (now + Duration::from_secs(SESSION_SECONDS), actor.clone()),
        );
        let response = (
            StatusCode::NO_CONTENT,
            [(
                header::SET_COOKIE,
                self.cookie_header(&session, SESSION_SECONDS),
            )],
        )
            .into_response();
        (principal, response)
    }

    fn logout(&self, request: &Request) -> Response {
        if !self.browser_origin_ok(request) {
            return denied(StatusCode::FORBIDDEN);
        }
        if let Some(token) = cookie(request.headers())
            && let Ok(mut sessions) = self.sessions.lock()
        {
            sessions.remove(&hash(token));
        }
        (
            StatusCode::NO_CONTENT,
            [(header::SET_COOKIE, self.cookie_header("", 0))],
        )
            .into_response()
    }
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(key, value)| {
            (key == SESSION_COOKIE
                && value.len() == 64
                && value.bytes().all(|c| c.is_ascii_hexdigit()))
            .then_some(value)
        })
}

fn denied(code: StatusCode) -> Response {
    let mut response = (code, code.canonical_reason().unwrap_or("request denied")).into_response();
    if code == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// Request bodies are not read or decompressed before authorization. HTTP/1
// clients must not reuse a socket that may still contain the rejected body.
fn reject_unread(request: &Request, code: StatusCode) -> Response {
    let mut response = denied(code);
    if matches!(request.version(), Version::HTTP_10 | Version::HTTP_11)
        && !request.body().is_end_stream()
    {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

pub async fn enforce(
    State(runtime): State<Arc<Runtime>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(auth) = &runtime.auth else {
        request
            .extensions_mut()
            .insert(runtime.collectors[DEFAULT_TENANT].clone());
        return next.run(request).await;
    };
    let path = request.uri().path();
    let method = request.method().clone();
    // A read-only POST keeps search text out of URLs and audit route labels.
    let read = matches!(method, Method::GET | Method::HEAD)
        || (method == Method::POST && matches!(path, "/api/logs/search" | "/api/logs/context"));
    let ingest_path = path.starts_with("/v1/");
    let ingest = ingest_path && method == Method::POST;
    let login = path == "/auth/login" && method == Method::POST;
    let logout = path == "/auth/logout" && method == Method::POST;
    let root = path == "/" && read;
    let category = if login {
        Some("login")
    } else if logout {
        Some("logout")
    } else if path.starts_with("/api/") {
        Some(if read { "query" } else { "management" })
    } else {
        None
    };
    let route = request.extensions().get::<MatchedPath>().cloned();
    let record = runtime
        .audit
        .as_ref()
        .zip(category)
        .map(|(audit, category)| {
            audit.request(
                category,
                &method,
                route.as_ref().map_or("/api/*", MatchedPath::as_str),
            )
        });
    let _audit_permit = if let Some(audit) = runtime.audit.as_ref().filter(|_| record.is_some()) {
        let Ok(permit) = audit.slots.try_acquire() else {
            return reject_unread(&request, StatusCode::SERVICE_UNAVAILABLE);
        };
        if !audit.available() {
            return reject_unread(&request, StatusCode::SERVICE_UNAVAILABLE);
        }
        Some(permit)
    } else {
        None
    };

    let bearer = request.headers().get(header::AUTHORIZATION);
    let mut actor = if let Some(value) = bearer {
        value
            .to_str()
            .ok()
            .and_then(|v| v.split_once(' '))
            .filter(|(kind, _)| kind.eq_ignore_ascii_case("Bearer"))
            .and_then(|(_, token)| auth.principal(token))
    } else if ingest_path {
        None
    } else {
        auth.browser_principal(request.headers())
    };

    let audit_timing = |principal: Option<&Principal>| {
        principal
            .and_then(|p| runtime.collectors.get(&p.tenant))
            .map(|app| app.writer.stats.timing.clone())
    };
    let mut response = if login {
        let (authenticated, response) = auth.login(request).await;
        actor = authenticated;
        response
    } else if logout {
        auth.logout(&request)
    } else {
        let allowed = actor.as_ref().is_some_and(|p| match p.role {
            Role::Ingest => ingest,
            Role::Query => read && !ingest_path,
            Role::Admin => {
                !ingest_path && (read || bearer.is_some() || auth.browser_origin_ok(&request))
            }
        });
        if allowed {
            if !read
                && !ingest_path
                && let Some(record) = &record
                && record
                    .write(actor.as_ref(), None, audit_timing(actor.as_ref()))
                    .await
                    .is_err()
            {
                return reject_unread(&request, StatusCode::SERVICE_UNAVAILABLE);
            }
            let Some(app) = actor
                .as_ref()
                .and_then(|p| runtime.collectors.get(&p.tenant))
            else {
                return reject_unread(&request, StatusCode::SERVICE_UNAVAILABLE);
            };
            request.extensions_mut().insert(app.clone());
            next.run(request).await
        } else if root && bearer.is_none() && actor.is_none() {
            Html(LOGIN_HTML).into_response()
        } else {
            reject_unread(
                &request,
                if actor.is_none() {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::FORBIDDEN
                },
            )
        }
    };
    if let Some(record) = &record {
        if record
            .write(
                actor.as_ref(),
                Some(response.status()),
                audit_timing(actor.as_ref()),
            )
            .await
            .is_err()
        {
            return denied(StatusCode::SERVICE_UNAVAILABLE);
        }
        if let Ok(id) = HeaderValue::from_str(&record.id) {
            response.headers_mut().insert("x-apm-request-id", id);
        }
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[test]
    fn rejected_unread_body_closes_only_http1_connections() {
        for (version, body, close) in [
            (Version::HTTP_11, Body::from("payload"), true),
            (Version::HTTP_10, Body::from("payload"), true),
            (Version::HTTP_11, Body::empty(), false),
            (Version::HTTP_2, Body::from("payload"), false),
        ] {
            let request = Request::builder()
                .method(Method::POST)
                .version(version)
                .body(body)
                .unwrap();
            let response = reject_unread(&request, StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
            assert_eq!(response.headers().contains_key(header::CONNECTION), close);
        }
    }
}
