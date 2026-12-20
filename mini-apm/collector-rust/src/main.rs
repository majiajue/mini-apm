mod alert_queue;
mod alerts;
mod analytics;
mod anomalies;
mod audit;
mod auth;
mod database_alerts;
mod db;
mod disk;
mod host_io;
mod host_process;
mod host_sources;
mod ingest;
mod kafka;
mod log_archive;
mod log_hints;
mod log_keys;
mod log_search;
mod log_terms;
mod log_tiering;
mod otlp;
mod otlp_metrics;
mod pools;
mod queries;
mod read_queue;
mod redaction;
mod redis;
mod silences;
mod slow_sql;
mod timing;
mod trace_cache;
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
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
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
    disk_rejected: AtomicU64,
}

// Separate per-tenant gates bound decode and query work, including pending admissions.
struct AdmissionGate {
    active: Arc<Semaphore>,
    waiting: Semaphore,
    wait_capacity: usize,
    capacity: usize,
    waited: AtomicU64,
    rejected: AtomicU64,
}

impl AdmissionGate {
    fn new(capacity: usize, wait_capacity: usize) -> Self {
        Self {
            active: Arc::new(Semaphore::new(capacity)),
            waiting: Semaphore::new(wait_capacity),
            wait_capacity,
            capacity,
            waited: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
        }
    }

    async fn acquire(&self) -> Result<OwnedSemaphorePermit, ApiError> {
        self.acquire_for(Duration::from_millis(100)).await
    }

    async fn acquire_for(&self, max_wait: Duration) -> Result<OwnedSemaphorePermit, ApiError> {
        if let Ok(permit) = self.active.clone().try_acquire_owned() {
            return Ok(permit);
        }
        let busy = || {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            ApiError::Busy
        };
        let _waiting = self.waiting.try_acquire().map_err(|_| busy())?;
        self.waited.fetch_add(1, Ordering::Relaxed);
        tokio::time::timeout(max_wait, self.active.clone().acquire_owned())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())
    }

    fn status(&self) -> Value {
        json!({"capacity":self.capacity, "active":self.capacity-self.active.available_permits(),
               "waitCapacity":self.wait_capacity, "waiting":self.wait_capacity-self.waiting.available_permits(),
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
    decode: AdmissionGate,
    reads: AdmissionGate,
    trace_reads: AdmissionGate,
    bulk_slots: Option<Arc<Semaphore>>,
    log_searches: AdmissionGate,
    tiering: log_tiering::Tiering,
    trace_queue: Arc<read_queue::Pending>,
    metric_queue: Arc<read_queue::Pending>,
    large_responses: read_queue::LargeResponses,
    max_body: usize,
    started: i64,
    intake: Intake,
    data_disk: disk::Guard,
    archive_disk: disk::Guard,
    deferred_ticks: AtomicU64,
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
        let (tiering, archive) = log_tiering::Tiering::open(&tenant, backend.remote())?;
        let (writer, reader) = Writer::start(
            backend.clone(),
            queue_bytes,
            queue_items,
            archive,
            tiering.managed(),
        )?;
        tiering.attach(&reader)?;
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
            data_disk: disk::Guard::new(backend.path(), "MINI_DATA_MIN_FREE_MIB")?,
            archive_disk: disk::Guard::new(tiering.managed_folder(), "MINI_ARCHIVE_MIN_FREE_MIB")?,
            deferred_ticks: AtomicU64::default(),
            tenant,
            backend,
            writer,
            reader_rx: Mutex::new(reader_rx),
            reader_tx,
            read_connections,
            decode: AdmissionGate::new(workers, workers),
            reads: AdmissionGate::new(workers, (4 * workers).min(64)),
            trace_reads: AdmissionGate::new(workers, (4 * workers).min(64)),
            // Keep one physical reader available to traces. Traces can borrow the
            // whole pool while idle. Single-reader and remote stores stay shared.
            bulk_slots: (connections > 1).then(|| Arc::new(Semaphore::new(connections - 1))),
            // Keep bulk log scans out of the shared admission queue. Never
            // allocate more database readers to absorb a search burst.
            tiering,
            log_searches: AdmissionGate::new(
                connections
                    .saturating_sub(1)
                    .max(1)
                    .min(workers.div_ceil(2)),
                32,
            ),
            trace_queue: Arc::default(),
            metric_queue: Arc::default(),
            large_responses: read_queue::LargeResponses::new(),
            max_body,
            started: now(),
            intake: Intake::default(),
        })
    }

    fn check_disk(&self) -> Result<(), ApiError> {
        if self.data_disk.blocked() {
            self.intake.disk_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(ApiError::Busy);
        }
        Ok(())
    }

    async fn read(
        &self,
        query: impl FnOnce(Db<'_>) -> Result<Option<Value>> + Send + 'static,
    ) -> Api {
        self.read_class(false, query).await
    }

    async fn read_class(
        &self,
        trace: bool,
        query: impl FnOnce(Db<'_>) -> Result<Option<Value>> + Send + 'static,
    ) -> Api {
        let queued = Instant::now();
        let permit = self.gate(trace).acquire().await?;
        let result = self
            .read_admitted(trace, queued, Arc::new(permit), move |db| {
                Ok(query(db)?.map(|value| Json(value).into_response()))
            })
            .await;
        if trace {
            self.tiering.trace_finished(queued.elapsed());
        }
        result?.ok_or(ApiError::Missing)
    }

    fn gate(&self, trace: bool) -> &AdmissionGate {
        if trace && self.bulk_slots.is_some() {
            &self.trace_reads
        } else {
            &self.reads
        }
    }

    async fn read_admitted<T: Send + 'static>(
        &self,
        trace: bool,
        queued: Instant,
        permit: Arc<OwnedSemaphorePermit>,
        query: impl FnOnce(Db<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let bulk = match (&self.bulk_slots, trace) {
            (Some(slots), false) => Some(
                slots
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| ApiError::Busy)?,
            ),
            _ => None,
        };
        let timing = self.writer.stats.timing.clone();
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
            let _held = (permit, bulk);
            timing.query_wait.record(queued.elapsed());
            timing
                .query_run
                .measure(|| lease.session.as_mut().expect("active reader").run(query))
                .map_err(storage)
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
    if matches!(
        env::args().nth(1).as_deref(),
        Some("archive-logs" | "search-archive")
    ) {
        return log_archive::run(&env::args().skip(1).collect::<Vec<_>>());
    }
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
            |app| async move { app.writer.alert(alerts::evaluate).await },
        ));
        if log_tiering::background_enabled(&app) {
            // Avoid phase-locking to common 100 ms flush and export clocks.
            let interval = Duration::from_millis(997);
            jobs.push(schedule(&app, interval, interval, |app| async move {
                tokio::task::spawn_blocking(move || app.tiering.checkpoint(&app)).await?
            }));
        }
        if let Some(period) = app.tiering.period() {
            jobs.push(schedule(&app, period, period, |app| async move {
                tokio::task::spawn_blocking(move || app.tiering.tick(&app)).await?
            }));
        }
        if retention > 0 {
            jobs.push(schedule(
                &app,
                Duration::from_secs(60),
                Duration::from_secs(3600),
                move |app| async move {
                    let managed = app.tiering.managed();
                    app.writer
                        .action(move |db| purge(db, retention as i64, managed))
                        .await
                },
            ));
        }
        jobs.extend(app.data_disk.monitor());
        jobs.extend(app.archive_disk.monitor());
        collectors.insert(tenant.clone(), app);
    }
    let runtime = Arc::new(auth::Runtime {
        auth,
        audit,
        collectors,
    });
    static UI: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let ui = UI
        .get_or_init(|| {
            let attrs = if backend.remote() {
                "<html data-log-search "
            } else {
                "<html data-log-search data-adaptive "
            };
            include_str!("../../collector/src/main/resources/www/index.html")
                .replacen("<html ", attrs, 1)
        })
        .as_str();
    let routes = Router::new()
        .route("/", get(move || async move { Html(ui) }))
        .route("/api/anomalies", get(anomaly_report))
        .route("/auth/login", post(|| async { StatusCode::NOT_FOUND }))
        .route("/auth/logout", post(|| async { StatusCode::NOT_FOUND }))
        .route("/v1/{kind}", post(intake))
        .route("/api/logs/search", post(search_logs))
        .route("/api/logs/context", post(search_logs))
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
        .route("/api/traces/{id}/spans/{span_id}/pod", get(span_pod))
        .route("/api/pools/waits", get(pool_waits))
        .route("/api/sql/groups", get(sql_groups))
        .route("/api/sql/calls", get(sql_calls))
        .route("/api/redis/calls", get(redis_calls))
        .route("/api/metrics", get(metrics))
        .route("/api/events", get(events))
        .route("/api/processes", get(processes))
        .route("/api/overview", get(overview))
        .route("/api/topology", get(topology))
        .route("/api/alerts", get(alerts_list))
        .route(
            "/api/alerts/silences",
            get(silences_list).post(silence_create),
        )
        .route("/api/alerts/silences/{id}", delete(silence_cancel))
        .route("/api/alerts/rules", post(rule))
        .route("/api/alerts/rules/{id}", delete(delete_rule))
        .route("/api/alerts/ack/{id}", post(acknowledge))
        .route("/api/alerts/evaluate", post(evaluate))
        .route("/api/system/ready", get(ready))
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

fn schedule<F: Future<Output = Result<Value>> + Send>(
    app: &App,
    initial: Duration,
    period: Duration,
    work: impl Fn(App) -> F + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let app = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(initial).await;
        loop {
            let Some(app) = app.upgrade() else { break };
            let _ = work(app).await;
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
    app.check_disk()?;
    let permit = app.decode.acquire().await?;
    let gzip = request
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("gzip"));
    let batching = !app.backend.remote() && matches!(kind, Kind::Trace);
    let version = request.headers().get("x-mini-trace-batch");
    let batch = version.is_some();
    let unsupported = version.is_some_and(|v| !batching || v != "1");
    let max = if batch {
        app.max_body.min(256 * 1024)
    } else {
        app.max_body
    };
    // Consume the bounded body before rejecting the version so HTTP/1 clients
    // can reuse the connection for the single-payload fallback.
    let bytes = wire_body(request, gzip, max).await?;
    if unsupported {
        return Err(ApiError::Bad("unsupported trace batch".into()));
    }
    let (items, size) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let invalid = || ApiError::Bad("bad telemetry payload".into());
        let body = decode_body(&bytes, gzip, max)?;
        let mut node: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
        if batch {
            let nodes = node
                .as_array_mut()
                .filter(|items| (2..=64).contains(&items.len()))
                .ok_or_else(invalid)?;
            for trace in nodes {
                ingest::validate(Kind::Trace, trace).map_err(|_| invalid())?;
                slow_sql::prepare(trace);
            }
            let size = ingest::normalized_size(body.len(), [&node]).map_err(storage)?;
            let Value::Array(traces) = node else {
                unreachable!()
            };
            return Ok((
                traces
                    .into_iter()
                    .map(|trace| (Kind::Trace, trace))
                    .collect(),
                size,
            ));
        }
        ingest::validate(kind, &node).map_err(|_| invalid())?;
        let size = if matches!(kind, Kind::Trace) && slow_sql::prepare(&mut node) {
            ingest::normalized_size(body.len(), [&node]).map_err(storage)?
        } else {
            body.len()
        };
        let (node, size) = if matches!(kind, Kind::ApplicationErrors | Kind::ApplicationLogs) {
            let clean = redaction::application_batch(&node);
            let size = ingest::normalized_size(body.len(), [&clean]).map_err(storage)?;
            (clean, size)
        } else {
            (node, size)
        };
        Ok((vec![(kind, node)], size))
    })
    .await
    .map_err(storage)??;
    if size > app.writer.bytes {
        return Err(ApiError::Limit);
    }
    app.check_disk()?;
    app.writer
        .submit_batch(items, size)
        .await
        .map_err(storage)?;
    if batching {
        Ok(([("x-mini-trace-batch", "1")], "ok").into_response())
    } else {
        Ok("ok".into_response())
    }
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
async fn search_logs(Extension(app): Extension<App>, request: Request) -> Api {
    let context = request.uri().path() == "/api/logs/context";
    let bytes = to_bytes(request.into_body(), 16384)
        .await
        .map_err(|_| ApiError::Limit)?;
    let search = if context {
        log_search::Lookup::context(&bytes)
    } else {
        log_search::filters(&bytes)
            .and_then(log_search::Search::parse)
            .map(Box::new)
            .map(log_search::Lookup::Page)
    }
    .map_err(bad)?;
    // The blocking reader can outlive the request. Synchronize cancellation
    // with returning its connection so a later query can never be interrupted.
    let deadline = Instant::now() + Duration::from_secs(12);
    let permit = app.log_searches.acquire_for(Duration::from_secs(6)).await?;
    if !app.backend.remote()
        && let Some(body) = search
            .cached_page(&app.writer.stats.empty_logs)
            .map_err(storage)?
    {
        return Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response());
    }
    let running = Arc::new(std::sync::Mutex::new(None));
    let active = running.clone();
    let stats = app.writer.stats.clone();
    let read = app.read(move |db| {
        let _permit = permit;
        {
            let mut slot = active.lock().unwrap();
            ensure!(Instant::now() < deadline, "log query expired");
            *slot = Some(db.conn.interrupt_handle());
        }
        let result = search.run(db, &stats.empty_logs);
        active.lock().unwrap().take();
        result.map(Some)
    });
    match tokio::time::timeout_at(deadline.into(), read).await {
        Ok(result) => result,
        Err(_) => {
            if let Some(handle) = running.lock().unwrap().take() {
                handle.interrupt();
            }
            Err(ApiError::Busy)
        }
    }
}
async fn trace_list(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let filter = queries::trace_filter(&q).map_err(bad)?;
    app.trace_queue
        .execute(
            &app,
            q,
            move |db| queries::traces(db, filter),
            |page| Ok(serde_json::to_vec(&page)?),
        )
        .await
}
async fn trace(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    let stats = app.writer.stats.clone();
    if !stats.trace_cache.enabled() || !ingest::hex_id(&id, 32) {
        return app
            .read_class(true, move |db| queries::trace(db, &id))
            .await;
    }
    let queued = Instant::now();
    let permit = app.gate(true).acquire().await?;
    let body = match stats.trace_cache.lookup(&id) {
        Ok(body) => body,
        Err(revision) => {
            let result = app
                .read_admitted(true, queued, Arc::new(permit), move |db| {
                    let Some(detail) = queries::trace(db, &id)? else {
                        return Ok(None);
                    };
                    let bytes =
                        axum::body::Bytes::from(serde_json::to_vec(&detail)?.into_boxed_slice());
                    stats.trace_cache.store(id, revision, &bytes);
                    Ok(Some(bytes))
                })
                .await;
            app.tiering.trace_finished(queued.elapsed());
            result?.ok_or(ApiError::Missing)?
        }
    };
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}
async fn span_pod(
    Extension(app): Extension<App>,
    ParamPath((id, span)): ParamPath<(String, String)>,
    Query(q): Query<queries::Query>,
) -> Api {
    if !ingest::hex_id(&id, 32) || !ingest::hex_id(&span, 16) {
        return Err(ApiError::Bad("invalid trace or span ID".into()));
    }
    let service = queries::option(&q, "service")
        .ok_or_else(|| ApiError::Bad("service required".into()))?
        .to_owned();
    let instance = queries::option(&q, "instance")
        .ok_or_else(|| ApiError::Bad("instance required".into()))?
        .to_owned();
    app.read_class(true, move |db| {
        queries::span_pod(db, &id, &span, &service, &instance)
    })
    .await
}
async fn request_logs(
    Extension(app): Extension<App>,
    ParamPath((id, span_id)): ParamPath<(String, String)>,
) -> Api {
    if !ingest::hex_id(&id, 32) || !ingest::hex_id(&span_id, 16) {
        return Err(ApiError::Bad("invalid trace or span ID".into()));
    }
    app.read_class(true, move |db| {
        queries::request_logs(db, &id, &span_id).map(Some)
    })
    .await
}
async fn application_errors(
    Extension(app): Extension<App>,
    ParamPath((id, span_id)): ParamPath<(String, String)>,
) -> Api {
    if !ingest::hex_id(&id, 32) || !ingest::hex_id(&span_id, 16) {
        return Err(ApiError::Bad("invalid trace or span ID".into()));
    }
    app.read_class(true, move |db| {
        queries::application_errors(db, &id, &span_id).map(Some)
    })
    .await
}
async fn pool_waits(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let waits = pools::Waits::parse(&q).map_err(bad)?;
    app.read(move |db| waits.load(db).map(Some)).await
}
async fn sql_groups(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let groups = slow_sql::Groups::parse(&q).map_err(bad)?;
    app.read(move |db| groups.load(db).map(Some)).await
}
async fn sql_calls(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let calls = slow_sql::Calls::parse(&q).map_err(bad)?;
    app.read(move |db| calls.load(db).map(Some)).await
}
async fn redis_calls(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let (from, to) = queries::time_window(&q).map_err(bad)?;
    let instance = queries::option(&q, "instance")
        .ok_or_else(|| ApiError::Bad("instance required".into()))?
        .to_owned();
    app.read(move |db| redis::calls(db, &instance, from, to).map(Some))
        .await
}
async fn metrics(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    if matches!(
        queries::option(&q, "view"),
        Some("hostProcesses" | "processHost")
    ) {
        let window = host_process::Window::parse(&q).map_err(bad)?;
        return app.read(move |db| window.load(db).map(Some)).await;
    }
    if queries::option(&q, "view") == Some("hostSources") {
        let (from, to) = queries::time_window(&q).map_err(bad)?;
        if from < 0 || queries::option(&q, "service").is_some_and(|s| s != "infra.host") {
            return Err(ApiError::Bad(
                "hostSources requires infra.host and a non-negative window".into(),
            ));
        }
        let instance = queries::option(&q, "instance")
            .ok_or_else(|| ApiError::Bad("instance required".into()))?
            .to_owned();
        return app
            .read(move |db| host_sources::window(db, &instance, from, to, now()).map(Some))
            .await;
    }
    if queries::option(&q, "view") == Some("hostIO") {
        let window = host_io::Window::parse(&q).map_err(bad)?;
        return app.read(move |db| window.load(db).map(Some)).await;
    }
    if queries::option(&q, "view") == Some("kafka") {
        let window = kafka::Window::parse(&q).map_err(bad)?;
        return app.read(move |db| window.load(db).map(Some)).await;
    }
    if queries::option(&q, "view") == Some("redis") {
        let (from, to) = queries::time_window(&q).map_err(bad)?;
        let instance = queries::option(&q, "instance")
            .ok_or_else(|| ApiError::Bad("instance required".into()))?
            .to_owned();
        return app
            .read(move |db| redis::window(db, &instance, from, to).map(Some))
            .await;
    }
    let (service, filter) = queries::metrics_filter(&q).map_err(bad)?;
    app.metric_queue
        .execute(
            &app,
            q,
            move |db| db.strings(&filter.sql, &filter.params),
            move |rows| queries::encode_metrics(service, rows, filter.limit),
        )
        .await
}
async fn events(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let limit = queries::number(&q, "limit").ok().flatten().unwrap_or(100);
    app.read(move |db| queries::events(db, limit).map(Some))
        .await
}
async fn processes(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    match queries::option(&q, "view") {
        Some("services") => app.read(|db| queries::service_names(db).map(Some)).await,
        Some("detail") => {
            let service = queries::option(&q, "service")
                .ok_or_else(|| ApiError::Bad("service required".into()))?
                .to_owned();
            app.read(move |db| {
                queries::process_detail(db, &service, queries::option(&q, "instance")).map(Some)
            })
            .await
        }
        Some("infrastructure" | "directory" | "instances") => {
            let filter = queries::process_filter(&q).map_err(bad)?;
            app.read(move |db| queries::process_page(db, filter).map(Some))
                .await
        }
        _ => app.read(|db| queries::processes(db).map(Some)).await,
    }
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
async fn anomaly_report(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    if app.backend.remote() {
        return Err(ApiError::Bad("requires embedded DuckDB".into()));
    }
    let service = queries::option(&q, "service")
        .unwrap_or("")
        .trim()
        .to_owned();
    let end = anomalies::window(&service, queries::number(&q, "endMs").map_err(bad)?, now())
        .map_err(bad)?;
    if queries::option(&q, "view") == Some("evidence") {
        return app
            .read(move |db| anomalies::evidence(db, &service, end).map(Some))
            .await;
    }
    app.read(move |db| anomalies::report(db, &service, end).map(Some))
        .await
}
async fn alerts_list(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let limit = queries::limit(&q, 100, 1, 500).map_err(bad)?;
    if queries::option(&q, "view") == Some("badge") {
        return app.read(|db| alerts::badge(db).map(Some)).await;
    }
    if queries::option(&q, "view") == Some("escalations") {
        let request = silences::Escalations::parse(&q).map_err(bad)?;
        let tenant = app.tenant.clone();
        return app
            .read(move |db| request.load(db, &tenant, now()).map(Some))
            .await;
    }
    if queries::option(&q, "view") == Some("changes") {
        let (from, to) = queries::time_window(&q).map_err(bad)?;
        let tenant = app.tenant.clone();
        return app
            .read(move |db| {
                let feed = if queries::option(&q, "delivery") == Some("1") {
                    silences::notifications
                } else {
                    alerts::changes
                };
                feed(
                    db,
                    &tenant,
                    from,
                    to,
                    queries::option(&q, "after").unwrap_or(""),
                    limit,
                )
                .map(Some)
            })
            .await;
    }
    alerts::validate_status(queries::option(&q, "status")).map_err(bad)?;
    let page = alerts::RulePage::parse(&q).map_err(bad)?;
    app.read(move |db| {
        alerts::list_page(
            db,
            limit,
            queries::option(&q, "status"),
            queries::option(&q, "before"),
            page,
        )
        .map(Some)
    })
    .await
}
async fn silences_list(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let limit = queries::limit(&q, 25, 1, 100).map_err(bad)?;
    app.read(move |db| {
        silences::list(
            db,
            queries::option(&q, "history") == Some("1"),
            queries::option(&q, "after").unwrap_or(""),
            limit,
            now(),
        )
        .map(Some)
    })
    .await
}
async fn silence_create(Extension(app): Extension<App>, body: Body) -> Api {
    let bytes = to_bytes(body, 8192).await.map_err(|_| ApiError::Limit)?;
    let window: silences::Window = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::Bad("invalid maintenance window".into()))?;
    window.validate(now()).map_err(bad)?;
    let result = app
        .writer
        .alert(move |db| window.create(db, now()))
        .await
        .map_err(storage)?;
    let status = if result["conflict"] == true {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    Ok((status, Json(result)).into_response())
}
async fn silence_cancel(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    let result = app
        .writer
        .alert(move |db| silences::cancel(db, &id, now()))
        .await
        .map_err(storage)?;
    let status = if result["cancelled"] == true {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    };
    Ok((status, Json(result)).into_response())
}
async fn rule(Extension(app): Extension<App>, body: Body) -> Api {
    let bytes = to_bytes(body, 65_536).await.map_err(|_| ApiError::Limit)?;
    let body = serde_json::from_slice(&bytes).map_err(|_| ApiError::Bad("invalid rule".into()))?;
    let rule = alerts::Rule::parse(&body).map_err(bad)?;
    if app.backend.remote() && rule.adaptive() {
        return Err(ApiError::Bad("requires embedded DuckDB".into()));
    }
    Ok(Json(
        app.writer
            .alert(move |db| alerts::upsert(db, rule))
            .await
            .map_err(storage)?,
    )
    .into_response())
}
async fn delete_rule(Extension(app): Extension<App>, ParamPath(id): ParamPath<String>) -> Api {
    let result = app
        .writer
        .alert(move |db| alerts::delete(db, &id))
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
        .alert(move |db| alerts::acknowledge(db, &id))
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
    Ok(Json(app.writer.alert(alerts::evaluate).await.map_err(storage)?).into_response())
}
fn purge(db: Db<'_>, hours: i64, managed: bool) -> Result<Value> {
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
        ("application_logs", "timestamp_ms", 1),
    ] {
        if managed && table == "application_logs" {
            continue;
        }
        deleted += db.update(
            &format!("DELETE FROM {table} WHERE {column}<?"),
            &[int(cutoff * multiplier)],
        )?;
    }
    Ok(json!({"deleted":deleted,"olderThanHours":hours,"applicationLogsManaged":managed}))
}
async fn purge_route(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    let hours = queries::number(&q, "olderThanHours")
        .map_err(bad)?
        .unwrap_or(168)
        .clamp(1, 8760);
    let managed = app.tiering.managed();
    Ok(Json(
        app.writer
            .action(move |db| purge(db, hours, managed))
            .await
            .map_err(storage)?,
    )
    .into_response())
}
async fn ready(Extension(app): Extension<App>) -> Response {
    let writable = app.writer.running() && !app.data_disk.blocked();
    let status = if writable {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"ready":writable})),
    )
        .into_response()
}

async fn status(Extension(app): Extension<App>, Query(q): Query<queries::Query>) -> Api {
    // Avoid count(DISTINCT trace_id) and archive scans when sampling
    // physical allocation. No path or other tenant's catalog is returned.
    if queries::option(&q, "blocks") == Some("true") {
        if app.backend.remote() {
            return Err(ApiError::Bad(
                "block sampling requires embedded storage".into(),
            ));
        }
        let state = app.clone();
        return app
            .read(move |db| {
                let mut blocks = queries::database_blocks(db)?;
                blocks["walBytes"] = json!(state.backend.wal_bytes());
                blocks["fileBytes"] = json!(
                    state
                        .backend
                        .path()
                        .and_then(|p| p.metadata().ok())
                        .map(|m| m.len())
                );
                Ok(Some(blocks))
            })
            .await;
    }
    match queries::option(&q, "light") {
        Some("true") => Ok(Json(runtime_status(&app, true)).into_response()),
        None | Some("false") => {
            let state = app.clone();
            let storage = queries::option(&q, "storage") == Some("true");
            app.read(move |db| {
                let mut data = runtime_status(&state, false);
                data["counts"] = queries::counts(db)?;
                if storage && !db.remote {
                    data["logStorage"] = state
                        .writer
                        .stats
                        .empty_logs
                        .storage(db)
                        .unwrap_or(Value::Null);
                }
                Ok(Some(data))
            })
            .await
        }
        _ => Err(ApiError::Bad("invalid light".into())),
    }
}

// Queue monitoring must still work when all DuckDB readers are occupied.
fn runtime_status(state: &Collector, light: bool) -> Value {
    let stats = &state.writer.stats;
    let intake = &state.intake;
    let path = state.backend.path();
    let mut data = json!({
        "logTiering":state.tiering.status(),
        "traceAdmission":state.gate(true).status(),"traceReservedReaders":usize::from(state.bulk_slots.is_some()),
        "engine":"DuckDB","collector":"rust","tenant":state.tenant.as_ref(),"backend":if state.backend.remote() {"quack"} else {"embedded"},
        "file":path.and_then(|p|p.file_name()).map(|p|p.to_string_lossy()).unwrap_or("remote".into()),
        "decode":state.decode.status(),"queryAdmission":state.reads.status(),"logSearchAdmission":state.log_searches.status(),"emptyLogRanges":stats.empty_logs.status(),"queueDepth":load(&stats.depth),"totalWrites":load(&stats.writes),
        "alertExecution":state.writer.alert_status(),"telemetryBatches":load(&stats.telemetry_batches),
        "traceAppendBatches":load(&stats.trace_appends),"traceFallbackBatches":load(&stats.trace_fallbacks),
        "telemetryTiming":{"lastWaitUs":load(&stats.last_batch_wait_us),"maxWaitUs":load(&stats.max_batch_wait_us),
                           "lastRunUs":load(&stats.last_batch_run_us),"maxRunUs":load(&stats.max_batch_run_us)},
        "committedWithoutReceiver":load(&stats.committed_without_receiver),
        "storageTiming":stats.timing.status(),"traceDetailCache":stats.trace_cache.status(),
        "largeResponses":state.large_responses.status(),
        "queryCoalescing":{"traceLists":state.trace_queue.status(),"metrics":state.metric_queue.status()},
        "queueDepthPeak":load(&stats.depth_peak),"queueBytesPeak":load(&stats.bytes_peak),
        "failedWrites":load(&stats.failed),"uptimeMs":now().saturating_sub(state.started),
        "queueCapacity":state.writer.limit,"writeBatchSize":state.writer.batch,"writeFlushMs":state.writer.flush,
        "queueBytes":state.writer.used_bytes(),"queueByteCapacity":state.writer.bytes,
        "committedBatches":load(&stats.success),"rolledBackBatches":load(&stats.rollback),"rejectedWrites":load(&stats.rejected),
        "ingest":{"accepted":load(&intake.accepted),"invalidPayload":load(&intake.invalid),
                  "payloadTooLarge":load(&intake.oversized),"storageUnavailable":load(&intake.unavailable)}
    });
    data["diskGuard"] = json!({
        "data":state.data_disk.status(),"archive":state.archive_disk.status(),
        "rejectedRequests":load(&intake.disk_rejected),"deferredTierTicks":load(&state.deferred_ticks),
        "writerRunning":state.writer.running()
    });
    if let Some(path) = path {
        data["writerWarmup"] =
            json!({"parallel":state.writer.parallel_warmup,"elapsedMs":state.writer.warmup_ms});
        data["writerWarmup"]["indexCheckpoint"] = stats.index_checkpoint.status();
        data["writerWarmup"]["indexProbeFailures"] = json!(load(&stats.index_probe_failures));
        if light {
            return data;
        }
        data["writeStalls"] = stats.timing.write_stalls();
        data["fileSizeBytes"] = json!(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0));
        data["walSizeBytes"] = json!(state.backend.wal_bytes().unwrap_or(0));
    } else {
        if !light {
            data["fileSizeBytes"] = Value::Null;
        }
        data["quackReadConnections"] = json!(load(&state.read_connections));
        data["quackWriteConnections"] = json!(load(&state.writer.connections));
        data["quackTelemetryBatches"] = json!(load(&stats.telemetry_batches));
    }
    data
}

#[cfg(test)]
mod decode_tests {
    use super::*;

    #[tokio::test]
    async fn query_admission_drains_queued_requests_without_more_active_readers() {
        let gate = AdmissionGate::new(1, 2);
        let mut active = Some(gate.acquire().await.unwrap());
        let wait = || async {
            let permit = gate.acquire().await.unwrap();
            assert_eq!(gate.status()["active"], 1);
            drop(permit);
        };
        tokio::join!(biased; wait(), wait(), async {
            assert_eq!(gate.status()["waiting"],2);
            assert!(matches!(gate.acquire().await,Err(ApiError::Busy)));
            drop(active.take());
        });
        assert_eq!(gate.status()["waiting"], 0);
        assert_eq!(gate.status()["waited"], 2);
        assert_eq!(gate.status()["active"], 0);
    }

    #[tokio::test]
    async fn decode_wait_is_bounded_and_releases_capacity_on_cancel_and_timeout() {
        let gate = AdmissionGate::new(1, 1);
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
