use crate::{
    alert_queue::AlertQueue,
    db::{Backend, Db, Session},
    ingest::{self, Kind},
};
use anyhow::{Result, bail};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};

pub const NORMAL_CHECKPOINT: &str = "SET checkpoint_threshold='4MiB'";

type Reply = oneshot::Sender<Result<Value>>;
type Action = Box<dyn FnOnce(Db<'_>) -> Result<Value> + Send>;

enum Work {
    Telemetry {
        queued: Instant,
        items: Vec<(Kind, Value)>,
        budget: OwnedSemaphorePermit,
        reply: Reply,
    },
    Action(Action, Reply),
}

#[derive(Default)]
pub struct Stats {
    pub archive_active: std::sync::atomic::AtomicBool,
    pub index_checkpoint: crate::timing::Timing,
    pub index_probe_failures: AtomicU64,
    pub trace_cache: crate::trace_cache::TraceCache,
    pub empty_logs: crate::log_search::EmptyRanges,
    pub timing: Arc<crate::timing::Timings>,
    pub committed_without_receiver: AtomicU64,
    pub depth: AtomicU64,
    pub depth_peak: AtomicU64,
    pub bytes_peak: AtomicU64,
    pub writes: AtomicU64,
    pub success: AtomicU64,
    pub rollback: AtomicU64,
    pub failed: AtomicU64,
    pub rejected: AtomicU64,
    pub telemetry_batches: AtomicU64,
    pub checkpoint_raised: std::sync::atomic::AtomicBool,
    pub executing: std::sync::atomic::AtomicBool,
    pub last_slow_batch: std::sync::Mutex<Option<Instant>>,
    pub trace_appends: AtomicU64,
    pub trace_fallbacks: AtomicU64,
    pub last_batch_wait_us: AtomicU64,
    pub max_batch_wait_us: AtomicU64,
    pub last_batch_run_us: AtomicU64,
    pub max_batch_run_us: AtomicU64,
}

pub struct Writer {
    alerts: Option<AlertQueue>,
    send: Option<SyncSender<Work>>,
    worker: Option<std::thread::JoinHandle<()>>,
    budget: Arc<Semaphore>,
    pub stats: Arc<Stats>,
    pub connections: Arc<AtomicU64>,
    pub limit: usize,
    pub bytes: usize,
    pub batch: usize,
    pub flush: usize,
    pub small_managed: bool,
    pub parallel_warmup: bool,
    pub warmup_ms: u64,
    timeout: Duration,
}

impl Writer {
    pub fn start(
        backend: Backend,
        bytes: usize,
        limit: usize,
        archive: crate::log_archive::Archive,
        managed: bool,
    ) -> Result<(Self, Session)> {
        let batch = crate::setting("MINI_WRITE_BATCH_SIZE", 500, 1, 4000)?;
        let flush = crate::setting("MINI_WRITE_FLUSH_MS", 10, 0, 1000)?;
        let timeout =
            Duration::from_millis(
                crate::setting("MINI_WRITE_TIMEOUT_MS", 10_000, 100, 60_000)? as u64,
            );
        // Small managed databases share memory between ART indexes, log
        // scans and archival. Bound dirty pages sooner and let large hour
        // deletes use the WAL instead of blocking every concurrent commit.
        let small_managed = managed
            && matches!(
                &backend,
                Backend::Embedded {
                    memory: 1..=384,
                    ..
                }
            );
        let mut session = Session::new(backend);
        let parallel = managed
            && matches!(
                session.backend,
                Backend::Embedded {
                    memory: 192..,
                    threads: 2..,
                    ..
                }
            );
        let keys = session.run(|db| {
            db.initialize()?;
            if small_managed {
                db.exec(NORMAL_CHECKPOINT)?;
                db.exec(
                    "SET auto_checkpoint_skip_wal_threshold=67108864;
                         SET max_vacuum_tasks=1",
                )?;
            }
            let keys = crate::log_keys::Keys::prepare(db, managed)?;
            // Schema upgrades and log table conversion can leave a large
            // first checkpoint. Finish it before accepting telemetry, while
            // this tenant still has only one open connection.
            if small_managed {
                db.exec("CHECKPOINT")?;
            }
            Ok(keys)
        })?;
        let mut reader = session.reader()?;
        let capacity = crate::setting("MINI_ALERT_QUEUE_CAPACITY", 8, 0, 256)?;
        let alerts = if capacity > 0 && !session.backend.remote() {
            Some(AlertQueue::new(session.reader()?, capacity))
        } else {
            None
        };
        let connections = session.opened.clone();
        let (send, recv) = mpsc::sync_channel(limit);
        let stats = Arc::new(Stats {
            trace_cache: crate::trace_cache::TraceCache::new(if session.backend.remote() {
                0
            } else {
                crate::setting("MINI_TRACE_CACHE_KIB", 1024, 0, 4096)? * 1024
            }),
            empty_logs: crate::log_search::EmptyRanges::new(archive),
            ..Stats::default()
        });
        if !session.backend.remote() {
            session.run(|db| stats.empty_logs.initialize_bounds(db))?;
            stats
                .empty_logs
                .set_budget(crate::setting("MINI_LOG_PAGE_CACHE_KIB", 4096, 0, 16384)? * 1024);
        }
        let hours = crate::setting("MINI_LOG_HINT_HOURS", 0, 0, 24)?;
        // The table layout is now final and intake has not started. Overlap
        // independent event-ID and message scans using the existing reader.
        // Join before exposing the writer or publishing either index.
        let parallel_warmup = parallel && hours > 0 && !keys.indexed();
        let start = Instant::now();
        let direct = if parallel_warmup {
            std::thread::scope(|scope| -> Result<_> {
                let hints = std::thread::Builder::new()
                    .name("mini-apm-log-warm".into())
                    .spawn_scoped(scope, || reader.run(|db| stats.empty_logs.warm(db, hours)))?;
                let layout = session.run(|db| ingest::init_writer(db, keys));
                hints
                    .join()
                    .map_err(|_| anyhow::anyhow!("log summary worker failed"))??;
                layout
            })?
        } else {
            let layout = session.run(|db| ingest::init_writer(db, keys))?;
            if hours > 0 {
                session.run(|db| stats.empty_logs.warm(db, hours))?;
            }
            layout
        };
        let warmup_ms = start.elapsed().as_millis() as u64;
        let worker_stats = stats.clone();
        let worker = std::thread::Builder::new()
            .name("mini-apm-writer".into())
            .spawn(move || {
                run(
                    session,
                    recv,
                    &worker_stats,
                    batch,
                    direct,
                    Duration::from_millis(flush as u64),
                    small_managed,
                )
            })?;
        Ok((
            Self {
                alerts,
                send: Some(send),
                worker: Some(worker),
                budget: Arc::new(Semaphore::new(bytes)),
                stats,
                connections,
                limit,
                bytes,
                batch,
                flush,
                small_managed,
                parallel_warmup,
                warmup_ms,
                timeout,
            },
            reader,
        ))
    }

    pub fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }

    pub fn used_bytes(&self) -> usize {
        self.bytes - self.budget.available_permits()
    }

    pub async fn submit_batch(&self, items: Vec<(Kind, Value)>, bytes: usize) -> Result<Value> {
        let Ok(budget) = self.budget.clone().try_acquire_many_owned(bytes as u32) else {
            self.stats.rejected.fetch_add(1, Ordering::Relaxed);
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
            bail!("write byte budget");
        };
        let (reply, result) = oneshot::channel();
        self.stats
            .bytes_peak
            .fetch_max(self.used_bytes() as u64, Ordering::Relaxed);
        self.enqueue(
            Work::Telemetry {
                queued: Instant::now(),
                items,
                budget,
                reply,
            },
            result,
        )
        .await
    }

    pub fn alert_status(&self) -> Value {
        self.alerts
            .as_ref()
            .map(AlertQueue::status)
            .unwrap_or_else(|| serde_json::json!({"mode":"shared"}))
    }

    pub async fn alert(
        &self,
        work: impl FnOnce(Db<'_>) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        match &self.alerts {
            Some(queue) => queue.submit(self.timeout, work).await,
            None => self.action(work).await,
        }
    }

    pub async fn action(
        &self,
        work: impl FnOnce(Db<'_>) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let (reply, result) = oneshot::channel();
        self.enqueue(Work::Action(Box::new(work), reply), result)
            .await
    }

    async fn enqueue(&self, work: Work, rx: oneshot::Receiver<Result<Value>>) -> Result<Value> {
        let registered = self.stats.depth.fetch_add(1, Ordering::Relaxed) + 1;
        if self.send.as_ref().unwrap().try_send(work).is_err() {
            self.stats.depth.fetch_sub(1, Ordering::Relaxed);
            self.stats.rejected.fetch_add(1, Ordering::Relaxed);
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
            bail!("write queue unavailable");
        }
        self.stats
            .depth_peak
            .fetch_max(registered, Ordering::Relaxed);
        // The transaction may finish after the HTTP deadline. Retried reports use the same IDs.
        let result = match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(anyhow::anyhow!("writer stopped")),
            Err(_) => Err(anyhow::anyhow!("write timed out")),
        };
        if result.is_err() {
            self.stats.failed.fetch_add(1, Ordering::Relaxed);
        }
        result
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.send.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Cold ART loads arrive in bursts. Limit both the total probe count and
// the window in which even a slow live batch can trigger a probe.
struct IndexWarmup {
    opened: Instant,
    remaining: u8,
    slow: Duration,
    quick: u8,
}

impl IndexWarmup {
    fn new(backend: &Backend, managed: bool) -> Self {
        let large = managed
            && matches!(
                backend,
                Backend::Embedded {
                    memory: 192..=384,
                    ..
                }
            )
            && backend
                .path()
                .and_then(|p| p.metadata().ok())
                .is_some_and(|m| m.len() >= 512 * 1024 * 1024);
        Self {
            opened: Instant::now(),
            remaining: if large { 8 } else { 0 },
            slow: Duration::ZERO,
            quick: 0,
        }
    }

    fn due(&mut self, commit: Duration, batches: u64, depth: u64) -> bool {
        if self.remaining == 0 {
            return false;
        }
        if batches >= 128 || self.opened.elapsed() >= Duration::from_secs(45) {
            self.remaining = 0;
            return false;
        }
        if commit >= Duration::from_millis(50) {
            self.slow += commit;
            self.quick = 0;
        } else {
            self.quick = self.quick.saturating_add(1);
        }
        // A small remainder after the last burst can otherwise stall the
        // first steady-state checkpoint. Require a return to fast writes.
        let tail = self.remaining < 8 && self.quick >= 4 && self.slow >= Duration::from_millis(180);
        if depth != 0 || (!tail && self.slow < Duration::from_millis(750)) {
            return false;
        }
        self.slow = Duration::ZERO;
        self.remaining -= 1;
        true
    }
}

fn run(
    mut session: Session,
    recv: Receiver<Work>,
    stats: &Stats,
    max: usize,
    mut direct: ingest::Layout,
    flush: Duration,
    small_managed: bool,
) {
    let mut warmup = IndexWarmup::new(&session.backend, small_managed);
    let mut pending = None;
    while let Some(work) = pending.take().or_else(|| recv.recv().ok()) {
        match work {
            Work::Action(action, reply) => {
                stats.depth.fetch_sub(1, Ordering::Relaxed);
                let result = session.run(|db| db.transaction(action));
                stats.trace_cache.clear();
                stats.empty_logs.clear_pages();
                observe(stats, &result, 1, false);
                let _ = reply.send(result);
            }
            first @ Work::Telemetry { queued, .. } => {
                // Charge queue time to the flush budget. Already batched
                // HTTP bodies only need a short window to pair with peers.
                let bulk = matches!(&first, Work::Telemetry {items, ..}
                    if items.len() > 1 || items.iter().any(|(_, node)|
                        node.get("entries").and_then(Value::as_array).is_some_and(|v| v.len() >= 16)));
                let embedded_bulk = bulk && !session.backend.remote();
                let normal = if embedded_bulk {
                    flush.min(Duration::from_millis(if small_managed { 5 } else { 2 }))
                } else {
                    flush
                };
                // During a large move, give one neighboring request a little
                // longer to share the WAL sync. Retain the original budget for
                // all other peers and charge time already spent in the queue.
                let mut deadline = queued
                    + if embedded_bulk && stats.archive_active.load(Ordering::Relaxed) {
                        flush.min(Duration::from_millis(10))
                    } else {
                        normal
                    };
                let mut batch = vec![first];
                while batch.len() < max {
                    let result =
                        recv.recv_timeout(deadline.saturating_duration_since(Instant::now()));
                    match result {
                        Ok(work @ Work::Telemetry { .. }) => {
                            batch.push(work);
                            deadline = queued + normal;
                        }
                        Ok(action) => {
                            pending = Some(action);
                            break;
                        }
                        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                    }
                }
                stats.executing.store(true, Ordering::Relaxed);
                stats.depth.fetch_sub(batch.len() as u64, Ordering::Relaxed);
                // Time since the first request in this batch entered the queue,
                // including coalescing. Track execution separately through commit.
                let began = Instant::now();
                let wait = began.duration_since(queued).as_micros() as u64;
                stats.last_batch_wait_us.store(wait, Ordering::Relaxed);
                stats.max_batch_wait_us.fetch_max(wait, Ordering::Relaxed);
                let mut mode = ingest::TraceWrite::Staged;
                let result = session.run(|db| {
                    let items = batch.iter().flat_map(|item| match item {
                        Work::Telemetry { items, .. } => {
                            items.iter().map(|(kind, node)| (*kind, node))
                        }
                        _ => unreachable!(),
                    });
                    if items
                        .clone()
                        .any(|(kind, _)| matches!(kind, Kind::ApplicationErrors))
                    {
                        stats.empty_logs.legacy_arriving();
                    }
                    let links = items
                        .clone()
                        .filter(|(kind, _)| matches!(kind, Kind::Trace | Kind::OtlpSpan))
                        .filter_map(|(_, node)| node["traceId"].as_str());
                    let mut logs = items
                        .clone()
                        .filter(|(kind, _)| {
                            matches!(
                                kind,
                                Kind::ApplicationLogs | Kind::RequestLogs | Kind::ApplicationErrors
                            )
                        })
                        .flat_map(|(kind, node)| {
                            node["entries"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(move |row| (kind, row))
                        })
                        .peekable();
                    // Trace detail joins process language. Process registrations
                    // and OTLP metrics can introduce or change that metadata.
                    let refresh_languages = items
                        .clone()
                        .any(|(kind, _)| matches!(kind, Kind::Process | Kind::OtlpMetric));
                    let result = ingest::write(db, items, &mut direct, &mut mode, &stats.timing);
                    // Invalidate prior misses and overlapping in-flight scans
                    // before releasing the write acknowledgement.
                    if refresh_languages {
                        stats.trace_cache.clear();
                    } else {
                        stats.trace_cache.changed(links.clone());
                    }
                    let traces = links.clone().next().is_some();
                    stats.empty_logs.spans_changed(links);
                    if result.is_ok() && logs.peek().is_some() {
                        stats.empty_logs.committed(logs);
                    }
                    if traces
                        && result.is_ok()
                        // A slow row append, cache invalidation or mixed log
                        // batch is not evidence of an expensive ART commit.
                        && warmup.remaining > 0
                        && warmup.due(
                            stats.timing.commit.last_elapsed(),
                            crate::load(&stats.telemetry_batches),
                            crate::load(&stats.depth),
                        )
                        && crate::log_tiering::warm_indexes(db, stats).is_err()
                    {
                        // The batch committed. Disable optional maintenance on
                        // error but never make the client replay a durable write.
                        stats.index_probe_failures.fetch_add(1, Ordering::Relaxed);
                        warmup.remaining = 0;
                    }
                    result
                });
                if mode == ingest::TraceWrite::Fallback {
                    stats.trace_fallbacks.fetch_add(1, Ordering::Relaxed);
                } else if result.is_ok() && mode == ingest::TraceWrite::Appended {
                    stats.trace_appends.fetch_add(1, Ordering::Relaxed);
                }
                let elapsed = began.elapsed().as_micros() as u64;
                if elapsed + wait >= 30_000 {
                    *stats.last_slow_batch.lock().unwrap() = Some(Instant::now());
                }
                stats.executing.store(false, Ordering::Relaxed);
                stats.last_batch_run_us.store(elapsed, Ordering::Relaxed);
                stats.max_batch_run_us.fetch_max(elapsed, Ordering::Relaxed);
                observe(stats, &result, batch.len() as u64, true);
                for item in batch {
                    let Work::Telemetry { reply, budget, .. } = item else {
                        unreachable!()
                    };
                    drop(budget);
                    let reply_result = result
                        .as_ref()
                        .map(|_| Value::Null)
                        .map_err(|_| anyhow::anyhow!("write transaction failed"));
                    if reply.send(reply_result).is_err() && result.is_ok() {
                        stats
                            .committed_without_receiver
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                crate::log_tiering::restore_checkpoint(&mut session, stats);
            }
        }
    }
}

fn observe<T>(stats: &Stats, result: &Result<T>, writes: u64, telemetry: bool) {
    if result.is_ok() {
        stats.success.fetch_add(1, Ordering::Relaxed);
        stats.writes.fetch_add(writes, Ordering::Relaxed);
        if telemetry {
            stats.telemetry_batches.fetch_add(1, Ordering::Relaxed);
        }
    } else {
        stats.rollback.fetch_add(1, Ordering::Relaxed);
        // SQL error text can contain encoded telemetry. Report only a stable category by default.
        let count = stats.rollback.load(Ordering::Relaxed);
        if count == 1 || count.is_multiple_of(100) {
            eprintln!("storage_write_failed total={count}");
        }
        if std::env::var("MINI_RUST_DEBUG_SQL").as_deref() == Ok("1") {
            eprintln!("storage debug: {:#}", result.as_ref().err().unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn index_warmup_bounds_bursts_and_skips_backlogs() {
        let mut wave = IndexWarmup {
            opened: Instant::now(),
            remaining: 8,
            slow: Duration::ZERO,
            quick: 0,
        };
        let slow = Duration::from_millis(400);
        let quick = Duration::from_millis(5);
        assert!(!wave.due(slow, 0, 0));
        assert!(!wave.due(slow, 1, 2));
        assert!(wave.due(quick, 2, 0));
        assert!(!wave.due(slow, 3, 0));
        for i in 4..7 {
            assert!(!wave.due(quick, i, 0));
        }
        assert!(wave.due(quick, 7, 0));
        for i in 8..14 {
            assert!(wave.due(slow * 2, i, 0));
        }
        assert!(!wave.due(slow * 2, 14, 0));
        wave.remaining = 8;
        assert!(!wave.due(slow * 2, 128, 0));
        wave.remaining = 8;
        wave.opened -= Duration::from_secs(46);
        assert!(!wave.due(slow * 2, 0, 0));
    }

    #[test]
    fn index_warmup_handles_quiet_intervals_between_commit_bursts() {
        let mut wave = IndexWarmup {
            opened: Instant::now(),
            remaining: 8,
            slow: Duration::ZERO,
            quick: 0,
        };
        let fast = Duration::from_millis(3);
        for batch in 0..20 {
            assert!(!wave.due(fast, batch, 0));
        }
        // A fast startup before any cold commits must not disarm the probe.
        assert!(wave.due(Duration::from_millis(800), 20, 0));
        assert!(!wave.due(Duration::from_millis(150), 21, 0));
        for batch in 22..38 {
            assert!(!wave.due(fast, batch, 0));
        }
        // A quiet interval is not proof that all the cold pages are loaded.
        assert_eq!(wave.remaining, 7);
        assert!(wave.due(Duration::from_millis(900), 38, 0));
        assert_eq!(wave.remaining, 6);
    }

    #[test]
    fn lost_internal_receiver_counts_only_the_committed_request() -> Result<()> {
        let mut session = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 1,
            memory: 0,
            temp: 0,
        });
        let direct = session.run(|db| {
            db.initialize()?;
            ingest::init_writer(db, crate::log_keys::Keys::prepare(db, false)?)
        })?;
        let stats = Stats::default();
        let (send, recv) = mpsc::sync_channel(2);
        let budget = Arc::new(Semaphore::new(2));
        let (live, mut result) = oneshot::channel();
        let (lost, disconnected) = oneshot::channel();
        drop(disconnected);
        for (id, reply) in [("a", lost), ("b", live)] {
            let item = json!({"service":"demo","instance":"local","traceId":id,"rootSpanId":"s",
                "spans":[{"spanId":"s","kind":"ENTRY","name":"root","component":"http",
                          "startMicros":123,"durationMicros":3}]});
            send.try_send(Work::Telemetry {
                queued: Instant::now(),
                items: vec![(Kind::Trace, item)],
                budget: budget.clone().try_acquire_owned()?,
                reply,
            })
            .unwrap();
        }
        drop(send);
        stats.depth.store(2, Ordering::Relaxed);
        run(
            session,
            recv,
            &stats,
            2,
            direct,
            Duration::from_millis(1),
            false,
        );
        result.try_recv()??;
        assert_eq!(budget.available_permits(), 2);
        assert_eq!(stats.writes.load(Ordering::Relaxed), 2);
        assert_eq!(stats.telemetry_batches.load(Ordering::Relaxed), 1);
        assert_eq!(stats.committed_without_receiver.load(Ordering::Relaxed), 1);
        Ok(())
    }
}
