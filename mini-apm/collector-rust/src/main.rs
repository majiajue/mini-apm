mod alerts;
mod analytics;
mod audit;
mod auth;
mod db;
mod ingest;
mod otlp;
mod otlp_metrics;
mod queries;
mod redaction;
mod transport;
mod writer;

use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    extract::{Path as ParamPath, Query, Request},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, post},
};
use db::{Backend, Db, Session, int};
use flate2::read::MultiGzDecoder;
use ingest::Kind;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    io::Read,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore, mpsc};
use writer::Writer;

type App = Arc<Collector>;
type Api = std::result::Result<Response, ApiError>;

#[derive(Debug)]
enum ApiError {
    Bad(String),
    Limit,
    Busy,
    Missing,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Bad(message) => (StatusCode::BAD_REQUEST, message).into_response(),
            Self::Limit => (StatusCode::PAYLOAD_TOO_LARGE, "payload too large").into_response(),
            Self::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
                "storage unavailable",
            )
                .into_response(),
            Self::Missing => (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    }
}

#[derive(Default)]
struct Intake {
    accepted: AtomicU64,
    invalid: AtomicU64,
    oversized: AtomicU64,
    unavailable: AtomicU64,
}

// Admission happens before body collection. Only active decoders can buffer a body.
struct DecodeGate {
    active: Arc<Semaphore>,
    waiting: Semaphore,
    capacity: usize,
    waited: AtomicU64,
    rejected: AtomicU64,
}

impl DecodeGate {
    fn new(capacity: usize) -> Self {
        Self {
            active: Arc::new(Semaphore::new(capacity)),
            waiting: Semaphore::new(capacity),
            capacity,
            waited: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
        }
    }

    async fn acquire(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        if let Ok(permit) = self.active.clone().try_acquire_owned() {
            return Ok(permit);
        }
        let busy = || {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            ApiError::Busy
        };
        let _waiting = self.waiting.try_acquire().map_err(|_| busy())?;
        self.waited.fetch_add(1, Ordering::Relaxed);
        tokio::time::timeout(
            Duration::from_millis(100),
            self.active.clone().acquire_owned(),
        )
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())
    }

    fn status(&self) -> Value {
        json!({"capacity":self.capacity, "active":self.capacity-self.active.available_permits(),
               "waiting":self.capacity-self.waiting.available_permits(),
               "waited":load(&self.waited), "rejected":load(&self.rejected)})
    }
}

// A borrowed connection returns to its tenant even when a client disconnects.
struct ReadLease {
    session: Option<Session>,
    idle: mpsc::Sender<Session>,
}
impl Drop for ReadLease {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            let _ = self.idle.try_send(session);
        }
    }
}

struct Collector {
    tenant: Arc<str>,
    backend: Backend,
    writer: Writer,
    reader_rx: Mutex<mpsc::Receiver<Session>>,
    reader_tx: mpsc::Sender<Session>,
    read_connections: Arc<AtomicU64>,
    decode: DecodeGate,
    reads: Arc<Semaphore>,
    max_body: usize,
    started: i64,
    intake: Intake,
}

impl Collector {
    fn new(
        tenant: Arc<str>,
        backend: Backend,
        max_body: usize,
        workers: usize,
        queue_bytes: usize,
        queue_items: usize,
    ) -> Result<Self> {
        let (writer, reader) = Writer::start(backend.clone(), queue_bytes, queue_items)?;
        let read_connections = reader.opened.clone();
        let connections = if backend.remote() {
            1
        } else {
            setting("MINI_QUERY_CONNECTIONS", 2, 1, 8)?.min(workers)
        };
        let (reader_tx, reader_rx) = mpsc::channel(connections);
        for _ in 1..connections {
            reader_tx
                .try_send(reader.reader()?)
                .map_err(|_| anyhow::anyhow!("reader pool initialization failed"))?;
        }
        reader_tx
            .try_send(reader)
            .map_err(|_| anyhow::anyhow!("reader pool initialization failed"))?;
        Ok(Self {
            tenant,
            backend,
            writer,
            reader_rx: Mutex::new(reader_rx),
            reader_tx,
            read_connections,
            decode: DecodeGate::new(workers),
            reads: Arc::new(Semaphore::new(workers)),
            max_body,
            started: now(),
            intake: Intake::default(),
        })
    }

    async fn read(
        &self,
        query: impl FnOnce(Db<'_>) -> Result<Option<Value>> + Send + 'static,
    ) -> Api {
        self.read_response(move |db| Ok(query(db)?.map(|value| Json(value).into_response())))
            .await
    }

    async fn read_response(
        &self,
        query: impl FnOnce(Db<'_>) -> Result<Option<Response>> + Send + 'static,
    ) -> Api {
        let permit = self
            .reads
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::Busy)?;
        let session = self
            .reader_rx
            .lock()
            .await
            .recv()
            .await
            .ok_or(ApiError::Busy)?;
        let mut lease = ReadLease {
            session: Some(session),
            idle: self.reader_tx.clone(),
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = lease
                .session
                .as_mut()
                .expect("active reader")
                .run(query)
                .map_err(storage)?;
            drop(lease);
            result.ok_or(ApiError::Missing)
        })
        .await
        .map_err(storage)?
    }
}

pub fn setting(key: &str, default: usize, min: usize, max: usize) -> Result<usize> {
    let Ok(value) = env::var(key) else {
        return Ok(default);
    };
    if value.trim().is_empty() {
        return Ok(default);
    }
    let value = value
        .parse::<usize>()
        .with_context(|| format!("invalid {key}"))?;
    ensure!(
        (min..=max).contains(&value),
        "{key} out of range ({min}–{max})"
    );
    Ok(value)
}
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn bad(e: anyhow::Error) -> ApiError {
    ApiError::Bad(e.to_string())
}
fn storage(e: impl std::fmt::Display) -> ApiError {
    if env::var("MINI_RUST_DEBUG_SQL").as_deref() == Ok("1") {
        eprintln!("storage debug: {e}");
    }
    ApiError::Busy
}
fn load(counter: &AtomicU64) -> u64 {
    counter.load(Ordering::Relaxed)
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<()> {
    let port = env::args()
        .nth(1)
        .unwrap_or_else(|| "7072".into())
        .parse::<u16>()?;
    let directory = PathBuf::from(
        env::args()
            .nth(2)
            .unwrap_or_else(|| "data/collector-rust".into()),
    );
    let otlp_port = setting("MINI_OTLP_PORT", 0, 0, u16::MAX as usize)? as u16;
    let tls = transport::load(port).await?;
    let auth = auth::Auth::from_env(port, tls.is_some())?;
    ensure!(
        otlp_port == 0 || (otlp_port != port && tls.is_some() && auth.is_some()),
        "OTLP requires a separate port, HTTPS and authentication"
    );
    let fallback = [Arc::<str>::from(auth::DEFAULT_TENANT)];
    let tenants = auth
        .as_ref()
        .map_or(fallback.as_slice(), auth::Auth::tenants);
    let tenant_count = tenants.len();
    let backend = Backend::from_env(directory.join("mini-apm.duckdb"))?;
    ensure!(
        tenant_count == 1 || !backend.remote(),
        "multiple tenants require separate embedded DuckDB files"
    );
    let (default, max) = if backend.remote() { (1, 1) } else { (8, 64) };
    let max_body = setting("MINI_INGEST_MAX_MIB", default, 1, max)? * 1024 * 1024;
    let queue_bytes = setting("MINI_WRITE_QUEUE_MIB", 32, 1, 1024)? * 1024 * 1024 / tenant_count;
    let queue_items = setting("MINI_WRITE_QUEUE_CAPACITY", 10_000, 1, 100_000)? / tenant_count;
    let workers = setting("MINI_HTTP_WORKERS", 8, 1, 256)? / tenant_count;
    ensure!(
        queue_bytes >= max_body && queue_items > 0 && workers > 0,
        "insufficient Collector budgets for tenant count"
    );
    let retention = setting("MINI_RETENTION_HOURS", 0, 0, 8760)?;

    let audit_path = env::var_os("MINI_AUDIT_LOG")
        .map(PathBuf::from)
        .or_else(|| {
            (port == 7072 || env::var_os("MINI_TENANT_CONFIG").is_some())
                .then(|| directory.join("audit.jsonl"))
        });
    let audit = audit_path
        .map(|path| {
            std::fs::create_dir_all(
                path.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(std::path::Path::new(".")),
            )?;
            audit::Audit::open(&path)
        })
        .transpose()?;
    ensure!(
        audit.is_none() || auth.is_some(),
        "audit requires authentication"
    );

    let listener = transport::listen(tls.is_some(), port)?;
    let otlp_listener = (otlp_port != 0)
        .then(|| transport::listen(true, otlp_port))
        .transpose()?;
    ensure!(
        listener.local_addr()?.ip().is_loopback() || (auth.is_some() && audit.is_some()),
        "non-loopback listeners require authentication and audit"
    );
    let mut collectors = HashMap::new();
    let mut jobs = Vec::new();
    let databases: Vec<_> = tenants
        .iter()
        .map(|tenant| {
            let folder = if tenant.as_ref() == auth::DEFAULT_TENANT {
                directory.clone()
            } else {
                directory.join("tenants").join(tenant.as_ref())
            };
            folder.join("mini-apm.duckdb")
        })
        .collect();
    if tenant_count > 1 {
        db::verify_distinct_files(&databases)?;
    }
    for (tenant, database) in tenants.iter().zip(databases) {
        let store = backend.partition(database, tenant_count)?;
        let app = Arc::new(Collector::new(
            tenant.clone(),
            store,
            max_body,
            workers,
            queue_bytes,
            queue_items,
        )?);
        jobs.push(schedule(
            &app,
            Duration::from_secs(30),
            Duration::from_secs(30),
            alerts::evaluate,
        ));
        if retention > 0 {
            jobs.push(schedule(
                &app,
                Duration::from_secs(60),
                Duration::from_secs(3600),
                move |db| purge(db, retention as i64),
            ));
        }
        collectors.insert(tenant.clone(), app);
    }
    let runtime = Arc::new(auth::Runtime {
        auth,
        audit,
        collectors,
    });
    let routes = Router::new()
        .route(
            "/",
            get(|| async {
                Html(include_str!(
                    "../../collector/src/main/resources/www/index.html"
                ))
            }),
        )
        .route("/auth/login", post(|| async { StatusCode::NOT_FOUND }))
        .route("/auth/logout", post(|| async { StatusCode::NOT_FOUND }))
        .route("/v1/{kind}", post(intake))
        .route("/api/traces", get(trace_list))
        .route("/api/traces/{id}", get(trace))
        .route(
            "/api/traces/{id}/spans/{span_id}/request-logs",
            get(request_logs),
        )
        .route(
            "/api/traces/{id}/spans/{span_id}/application-errors",
            get(application_errors),
        )
        .route("/api/metrics", get(metrics))
        .route("/api/events", get(events))
        .route("/api/processes", get(processes))
        .route("/api/overview", get(overview))
        .route("/api/topology", get(topology))
        .route("/api/alerts", get(alerts_list))
        .route("/api/alerts/rules", post(rule))
        .route("/api/alerts/rules/{id}", delete(delete_rule))
        .route("/api/alerts/ack/{id}", post(acknowledge))
        .route("/api/alerts/evaluate", post(evaluate))
        .route("/api/system/status", get(status))
        .route("/api/system/purge", post(purge_route))
        .layer(axum::middleware::from_fn_with_state(
            runtime.clone(),
            auth::enforce,
        ));
    println!(
        "[mini-apm-rust] listening on {} ({}, {}, {} tenant(s))",
        listener.local_addr()?,
        if tls.is_some() { "HTTPS" } else { "HTTP" },
        if backend.remote() {
            "Quack"
        } else {
            "embedded DuckDB"
        },
        tenant_count,
    );
    let result = if let Some(otlp_listener) = otlp_listener {
        let otlp_tls = tls.as_ref().map(transport::Tls::shared);
        println!(
            "[mini-apm-rust] OTLP/HTTP listening on {}",
            otlp_listener.local_addr()?
        );
        tokio::try_join!(
            transport::serve(listener, tls, routes),
            transport::serve(otlp_listener, otlp_tls, otlp::router(runtime.clone()))
        )
        .map(|_| ())
    } else {
        transport::serve(listener, tls, routes).await
    };
    for job in jobs {
        job.abort();
        let _ = job.await;
    }
    drop(runtime);
    result?;
    Ok(())
}

fn schedule(
    app: &App,
    initial: Duration,
    period: Duration,
    work: impl Fn(Db<'_>) -> Result<Value> + Copy + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let app = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(initial).await;
        loop {
            let Some(app) = app.upgrade() else { break };
            let _ = app.writer.action(work).await;
            drop(app);
            tokio::time::sleep(period).await;
        }
    })
}
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("signal registration");
        tokio::select! { _=terminate.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

async fn intake(
    Extension(app): Extension<App>,
    ParamPath(kind): ParamPath<String>,
    request: Request,
) -> Api {
    let kind = Kind::parse(&kind).ok_or(ApiError::Missing)?;
    let result = receive(&app, kind, request).await;
    observe_intake(&app, &result);
    result
}
fn observe_intake(app: &App, result: &Api) {
    let count = match result {
        Ok(_) => &app.intake.accepted,
        Err(ApiError::Bad(_)) => &app.intake.invalid,
        Err(ApiError::Limit) => &app.intake.oversized,
        Err(_) => &app.intake.unavailable,
    };
    count.fetch_add(1, Ordering::Relaxed);
}
async fn receive(app: &App, kind: Kind, request: Request) -> Api {
    let permit = app.decode.acquire().await?;
    let gzip = request
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("gzip"));
    let max = app.max_body;
    let bytes = wire_body(request, gzip, max).await?;
    let (node, size) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let invalid = || ApiError::Bad("bad telemetry payload".into());
        let body = decode_body(&bytes, gzip, max)?;
        let node = serde_json::from_slice(&body).map_err(|_| invalid())?;
        ingest::validate(kind, &node).map_err(|_| invalid())?;
        let node = if let Kind::ApplicationErrors = kind {
            redaction::application_batch(&node)
        } else {
            node
        };
        Ok((node, body.len()))
    })
    .await
    .map_err(storage)??;
    app.writer.submit(kind, node, size).await.map_err(storage)?;
    Ok("ok".into_response())
}
async fn wire_body(
    request: Request,
    gzip: bool,
    max: usize,
) -> std::result::Result<axum::body::Bytes, ApiError> {
    let wire_limit = if gzip { max + 131_072 } else { max };
    match tokio::time::timeout(
        Duration::from_secs(10),
        to_bytes(request.into_body(), wire_limit),
    )
    .await
    {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(e)) => {
            let mut cause = std::error::Error::source(&e);
            while let Some(err) = cause {
                if err.to_string() == "length limit exceeded" {
                    return Err(ApiError::Limit);
                }
                cause = err.source();
            }
            Err(ApiError::Bad("bad telemetry payload".into()))
        }
        Err(_) => Err(ApiError::Busy),
    }
}
fn decode_body(
    bytes: &[u8],
    gzip: bool,
    max: usize,
) -> std::result::Result<std::borrow::Cow<'_, [u8]>, ApiError> {
    let body = if gzip {
        let mut decoded = Vec::new();
        MultiGzDecoder::new(bytes)
            .take(max as u64 + 1)
            .read_to_end(&mut decoded)
            .map_err(|_| ApiError::Bad("bad telemetry payload".into()))?;
        decoded.into()
    } else {
        std::borrow::Cow::Borrowed(bytes)
    };
    if body.len() > max {
        return Err(ApiError::Limit);
    }
    Ok(body)
}
async fn trace_list(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let filter = queries::trace_filter(&q).map_err(bad)?;
    app.read(move |db| queries::traces(db, filter).map(Some))
        .await
}
async fn trace(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    app.read(move |db| queries::trace(db, &id)).await
}
async fn request_logs(
    Extension(app): Extension<App>,
    ParamPath((id, span_id)): ParamPath<(String, String)>,
) -> Api {
    if !ingest::hex_id(&id, 32) || !ingest::hex_id(&span_id, 16) {
        return Err(ApiError::Bad("invalid trace or span ID".into()));
    }
    app.read(move |db| queries::request_logs(db, &id, &span_id).map(Some))
        .await
}
async fn application_errors(
    Extension(app): Extension<App>,
    ParamPath((id, span_id)): ParamPath<(String, String)>,
) -> Api {
    if !ingest::hex_id(&id, 32) || !ingest::hex_id(&span_id, 16) {
        return Err(ApiError::Bad("invalid trace or span ID".into()));
    }
    app.read(move |db| queries::application_errors(db, &id, &span_id).map(Some))
        .await
}
async fn metrics(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let (service, filter) = queries::metrics_filter(&q).map_err(bad)?;
    app.read_response(move |db| {
        let body = queries::metrics(db, service, filter)?;
        Ok(Some(
            ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
        ))
    })
    .await
}
async fn events(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let limit = queries::number(&q, "limit").ok().flatten().unwrap_or(100);
    app.read(move |db| queries::events(db, limit).map(Some))
        .await
}
async fn processes(Extension(app): Extension<App>) -> Api {
    app.read(|db| queries::processes(db).map(Some)).await
}
async fn overview(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let (from, to) = queries::time_window(&q).map_err(bad)?;
    app.read(move |db| analytics::overview(db, from, to, queries::option(&q, "service")).map(Some))
        .await
}
async fn topology(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let (from, to) = queries::time_window(&q).map_err(bad)?;
    app.read(move |db| analytics::topology(db, from, to).map(Some))
        .await
}
async fn alerts_list(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let limit = queries::limit(&q, 100, 1, 500).map_err(bad)?;
    alerts::validate_status(queries::option(&q, "status")).map_err(bad)?;
    app.read(move |db| {
        alerts::list(
            db,
            limit,
            queries::option(&q, "status"),
            queries::option(&q, "before"),
        )
        .map(Some)
    })
    .await
}
async fn rule(Extension(app): Extension<App>, body: Body) -> Api {
    let bytes = to_bytes(body, 65_536).await.map_err(|_| ApiError::Limit)?;
    let body = serde_json::from_slice(&bytes).map_err(|_| ApiError::Bad("invalid rule".into()))?;
    let rule = alerts::Rule::parse(&body).map_err(bad)?;
    Ok(Json(
        app.writer
            .action(move |db| alerts::upsert(db, rule))
            .await
            .map_err(storage)?,
    )
    .into_response())
}
async fn delete_rule(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    let result = app
        .writer
        .action(move |db| alerts::delete(db, &id))
        .await
        .map_err(storage)?;
    Ok((
        if result["deleted"] == true {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        },
        Json(result),
    )
        .into_response())
}
async fn acknowledge(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    let result = app
        .writer
        .action(move |db| alerts::acknowledge(db, &id))
        .await
        .map_err(storage)?;
    Ok((
        if result["acknowledged"] == true {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        },
        Json(result),
    )
        .into_response())
}
async fn evaluate(Extension(app): Extension<App>) -> Api {
    Ok(Json(app.writer.action(alerts::evaluate).await.map_err(storage)?).into_response())
}
fn purge(db: Db<'_>, hours: i64) -> Result<Value> {
    let cutoff = now() - hours * 3_600_000;
    let mut deleted = 0;
    for (table, column, multiplier) in [
        ("spans", "start_micros", 1000),
        ("traces", "start_micros", 1000),
        ("metrics", "timestamp_ms", 1),
        ("otlp_metric_points", "timestamp_ms", 1),
        ("events", "timestamp_ms", 1),
        ("request_logs", "timestamp_ms", 1),
        ("application_errors", "timestamp_ms", 1),
    ] {
        deleted += db.update(
            &format!("DELETE FROM {table} WHERE {column}<?"),
            &[int(cutoff * multiplier)],
        )?;
    }
    Ok(json!({"deleted":deleted,"olderThanHours":hours}))
}
async fn purge_route(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let hours = queries::number(&q, "olderThanHours")
        .map_err(bad)?
        .unwrap_or(168)
        .clamp(1, 8760);
    Ok(Json(
        app.writer
            .action(move |db| purge(db, hours))
            .await
            .map_err(storage)?,
    )
    .into_response())
}
async fn status(Extension(app): Extension<App>) -> Api {
    let state = app.clone();
    app.read(move |db| {
        let stats=&state.writer.stats;
        let intake=&state.intake;
        let path=state.backend.path();
        let mut data=json!({
            "engine":"DuckDB","collector":"rust","tenant":state.tenant.as_ref(),"backend":if state.backend.remote() {"quack"} else {"embedded"},
            "file":path.and_then(|p|p.file_name()).map(|p|p.to_string_lossy()).unwrap_or("remote".into()),
            "fileSizeBytes":path.map(|p|std::fs::metadata(p).map(|m|m.len()).unwrap_or(0)),
            "decode":state.decode.status(),"counts":queries::counts(db)?,"queueDepth":load(&stats.depth),"totalWrites":load(&stats.writes),
            "queueDepthPeak":load(&stats.depth_peak),"queueBytesPeak":load(&stats.bytes_peak),
            "failedWrites":load(&stats.failed),"uptimeMs":now().saturating_sub(state.started),
            "queueCapacity":state.writer.limit,"writeBatchSize":state.writer.batch,"writeFlushMs":state.writer.flush,
            "queueBytes":state.writer.used_bytes(),"queueByteCapacity":state.writer.bytes,
            "committedBatches":load(&stats.success),"rolledBackBatches":load(&stats.rollback),"rejectedWrites":load(&stats.rejected),
            "ingest":{"accepted":load(&intake.accepted),"invalidPayload":load(&intake.invalid),
                      "payloadTooLarge":load(&intake.oversized),"storageUnavailable":load(&intake.unavailable)}
        });
        if let Some(path)=path {
            let mut wal=path.as_os_str().to_os_string();
            wal.push(".wal");
            data["walSizeBytes"]=json!(std::fs::metadata(wal).map(|m|m.len()).unwrap_or(0));
        } else {
            data["quackReadConnections"]=json!(load(&state.read_connections));
            data["quackWriteConnections"]=json!(load(&state.writer.connections));
            data["quackTelemetryBatches"]=json!(load(&stats.telemetry_batches));
        }
        Ok(Some(data))
    }).await
}

#[cfg(test)]
mod decode_tests {
    use super::*;

    #[tokio::test]
    async fn decode_wait_is_bounded_and_releases_capacity_on_cancel_and_timeout() {
        let gate = DecodeGate::new(1);
        let active = gate.acquire().await.unwrap();
        let mut waiter = Box::pin(gate.acquire());
        tokio::select! {
            biased;
            _ = &mut waiter => panic!("decoder should still be occupied"),
            _ = std::future::ready(()) => {},
        }
        assert_eq!(gate.status()["waiting"], 1);
        assert!(matches!(gate.acquire().await, Err(ApiError::Busy)));
        drop(waiter);
        assert_eq!(gate.status()["waiting"], 0);
        assert!(matches!(gate.acquire().await, Err(ApiError::Busy)));
        assert_eq!(gate.status()["rejected"], 2);
        drop(active);
        assert!(gate.acquire().await.is_ok());
    }
}
