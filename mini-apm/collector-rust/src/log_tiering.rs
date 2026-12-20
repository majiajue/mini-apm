//! Publish at most one UTC hour per tick. The manifest is durable before
//! any hot deletion commits. An interrupted move can leave
//! overlap, which search and the next merge both handle by event_id.
use crate::{
    db::{Db, Session},
    log_archive::{Archive, HOUR, Part, sql_path},
    log_search::EmptyRanges,
    now, setting,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs::{self, DirBuilder, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

static MAINTENANCE: Mutex<()> = Mutex::new(());

// Fixed-size timings for one maintenance attempt. Retain the last move
// across empty ticks so lightweight polling cannot lose the commit sample.
#[derive(Default, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct MoveTiming {
    export_us: u64,
    sync_yield_us: u64,
    copy_yield_us: u64,
    publish_start_ms: i64,
    publish_end_ms: i64,
    delete_us: u64,
    publish_us: u64,
    commit_yield_us: u64,
    commit_us: u64,
    max_commit_us: u64,
    delete_commits: u64,
    deferred_rows: u64,
    wal_before: u64,
    wal_after: u64,
    checkpoint_mib: u64,
    max_slice_us: u64,
    max_sync_us: u64,
    sync_us: u64,
}

impl MoveTiming {
    fn committed(&mut self, start: Instant) {
        let us = start.elapsed().as_micros() as u64;
        self.commit_us += us;
        self.max_commit_us = self.max_commit_us.max(us);
        self.delete_commits += 1;
    }
}

// All ranges refer to the same export snapshot. Do not carry DuckDB rowids
// across commits: a checkpoint can move rows. Bound the number of ranges
// even when an hour is very dense; equal timestamps stay together.
struct Cleanup {
    predicate: String,
    rows: i64,
}

fn row_count(db: Db<'_>, predicate: &str) -> Result<i64> {
    Ok(db.conn.query_row(
        &format!("SELECT count(*) FROM application_logs WHERE {predicate}"),
        [],
        |r| r.get(0),
    )?)
}

fn cleanup_plan(db: Db<'_>, predicate: String, rows: i64, split: bool) -> Result<Vec<Cleanup>> {
    // At ~8 WAL bytes per row this targets about 2.3 MiB per commit
    // for evenly distributed timestamps. It is not a hard size limit.
    if !split || rows < 524_288 {
        return Ok(vec![Cleanup { predicate, rows }]);
    }
    let (first, last): (i64, i64) = db.conn.query_row(
        &format!(
            "SELECT min(timestamp_ms),max(timestamp_ms) FROM application_logs WHERE {predicate}"
        ),
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let count = ((rows - 1) / 300_000 + 1).min(8);
    let edge = |i: i64| first + (last - first + 1) * i / count;
    let mut plan = Vec::new();
    let mut remaining = rows;
    for i in 0..count {
        let predicate = format!(
            "timestamp_ms >= {} AND timestamp_ms < {}",
            edge(i),
            edge(i + 1)
        );
        let rows = if i + 1 == count {
            remaining
        } else {
            row_count(db, &predicate)?
        };
        if rows > 0 {
            plan.push(Cleanup { predicate, rows });
            remaining -= rows;
        }
    }
    ensure!(
        remaining == 0 && !plan.is_empty(),
        "invalid archive cleanup plan"
    );
    Ok(plan)
}

impl Cleanup {
    fn delete(&self, db: Db<'_>, timing: &mut MoveTiming) -> Result<()> {
        let start = Instant::now();
        let deleted = db.update(
            &format!("DELETE FROM application_logs WHERE {}", self.predicate),
            &[],
        )?;
        timing.delete_us += start.elapsed().as_micros() as u64;
        ensure!(deleted as i64 == self.rows, "hot row count changed");
        Ok(())
    }

    // Managed logs are append-only outside this maintenance lock. Purge
    // skips the table. Recheck in the same transaction as DELETE: extra
    // rows mean late arrivals, so keep the entire range for the next merge.
    fn delete_if_unchanged(&self, db: Db<'_>, timing: &mut MoveTiming) -> Result<bool> {
        let current = row_count(db, &self.predicate)?;
        ensure!(current >= self.rows, "managed log rows disappeared");
        if current > self.rows {
            timing.deferred_rows += self.rows as u64;
            return Ok(false);
        }
        self.delete(db, timing)?;
        Ok(true)
    }
}

#[derive(Default)]
struct Stats {
    last_move: MoveTiming,
    running: bool,
    started: i64,
    finished: i64,
    last_ok: bool,
    failures: u64,
    refreshed: u64,
    moved: u64,
    expired: u64,
    last_hour: Option<i64>,
    active_hour: Option<i64>,
    done: usize,
    total: usize,
    paused: bool,
    yields: u64,
    delayed_ms: u64,
    last_slow_trace: Option<Instant>,
    checkpoint_failures: u64,
    last_wal: u64,
    last_batches: u64,
    last_ingest: Option<Instant>,
    last_checkpoint: Option<Instant>,
    checkpoint_wal: u64,
    checkpoint_elapsed: Duration,
    deferred_merges: u64,
    warmed: bool,
    trace_yields: u64,
    audit_yields: u64,
    write_yields: u64,
}

pub struct Tiering {
    folder: Option<PathBuf>,
    interval: usize,
    hot: i64,
    retention: i64,
    delay_ms: u64,
    session: Mutex<Option<Session>>,
    stats: Mutex<Stats>,
}

const MIB: u64 = 1024 * 1024;
// Leave room for a million-row delete plus telemetry during the export.
// Smaller budgets retain the original 4 MiB automatic checkpoint cycle.
// The first flush can still contain cold index pages. Limit the WAL
// contribution there without increasing steady-state checkpoint frequency.
const INITIAL_WAL: u64 = 6 * MIB;
const BACKGROUND_WAL: u64 = 12 * MIB;
const WARMED_WAL: u64 = 3 * MIB;
const SLOW_WAL: u64 = 9 * MIB;
const SLOW_CHECKPOINT: Duration = Duration::from_millis(350);
// A large archive delete can put two checkpoints almost back-to-back.
// Let a modest WAL grow for a minute, retaining the old trigger as a bypass.
const URGENT_WAL: u64 = 20 * MIB;
const CHECKPOINT_SPACING: Duration = Duration::from_secs(60);
const FALLBACK_MIB: u64 = 32;

pub fn background_enabled(app: &crate::Collector) -> bool {
    app.writer.small_managed
        && matches!(
            app.backend,
            crate::db::Backend::Embedded { memory: 192.., .. }
        )
}

fn use_fallback(db: Db<'_>) -> Result<()> {
    db.exec(&format!("SET checkpoint_threshold='{FALLBACK_MIB}MiB'"))
}

// A dense delete logs approximately one 64-bit row ID per record.
// Reserve one normal WAL cycle beyond it. This is a trigger, not a file
// size limit: larger moves still fall back to DuckDB auto-checkpointing.
fn checkpoint_mib(wal: u64, rows: u64) -> u64 {
    let bytes = wal.saturating_add(rows.saturating_mul(8));
    (bytes.div_ceil(MIB) + 4).min(24)
}

// SET applies across connections. Let DuckDB finish the enlarged WAL
// cycle first. Resetting immediately would charge the very next ingest.
// The writer never waits for maintenance and never retries a committed batch.
pub fn restore_checkpoint(session: &mut Session, stats: &crate::writer::Stats) {
    if !stats.checkpoint_raised.load(Ordering::Relaxed)
        || !crate::load(&stats.telemetry_batches).is_multiple_of(16)
        || !matches!(session.backend.wal_bytes(), Some(n) if n < 2 * MIB)
    {
        return;
    }
    let Ok(_guard) = MAINTENANCE.try_lock() else {
        return;
    };
    if matches!(session.backend.wal_bytes(), Some(n) if n < 2 * MIB)
        && session
            .run(|db| db.exec(crate::writer::NORMAL_CHECKPOINT))
            .is_ok()
    {
        stats.checkpoint_raised.store(false, Ordering::Relaxed);
    }
}

// Rewriting partial row groups can block all commits for seconds. A fixed
// checkpoint count cannot tell us when the writer has actually gone quiet.
const MERGE_IDLE: Duration = Duration::from_secs(5);

impl Stats {
    fn checkpoint_plan(&mut self, now: Instant, batches: u64, wal: u64) -> (bool, bool) {
        if self.last_batches != batches {
            self.last_batches = batches;
            self.last_ingest = Some(now);
        }
        let busy = self
            .last_ingest
            .is_some_and(|t| now.duration_since(t) < MERGE_IDLE);
        // Offer one ordinary checkpoint after a burst even for a short WAL.
        // A no-op with no WAL cannot do useful work. Wait for new changes.
        let catch_up = !busy && self.deferred_merges > 0 && wal > 0;
        let due = match self.last_checkpoint {
            // After a startup rollover a working set of dirty ART pages
            // can still be resident. Bound the first busy cycle separately.
            None if busy && self.warmed => wal >= WARMED_WAL,
            None => wal >= INITIAL_WAL,
            Some(t) => {
                let limit = if busy && self.checkpoint_elapsed >= SLOW_CHECKPOINT {
                    SLOW_WAL
                } else {
                    BACKGROUND_WAL
                };
                wal >= limit && now.duration_since(t) >= CHECKPOINT_SPACING
            }
        };
        (wal >= URGENT_WAL || due || catch_up, busy)
    }
}

// On a large, freshly opened file the first inserts can fault in most
// ART blocks. Flush smaller groups only during startup and never wait for
// the archive lock. The preceding commit is already durable.
pub fn warm_indexes(db: Db<'_>, stats: &crate::writer::Stats) -> Result<()> {
    let Ok(_slot) = MAINTENANCE.try_lock() else {
        return Ok(());
    };
    let bytes: i64 = db.conn.query_row(
        "SELECT coalesce(sum(memory_usage_bytes),0)::BIGINT FROM duckdb_memory() WHERE tag='ART_INDEX'",
        [], |row| row.get(0),
    )?;
    if bytes >= 24 * MIB as i64 && crate::load(&stats.depth) == 0 {
        stats.index_checkpoint.measure(|| db.exec("CHECKPOINT"))?;
    }
    Ok(())
}

fn checkpoint_db(db: Db<'_>, defer: bool) -> Result<()> {
    if !defer {
        return db.exec("CHECKPOINT");
    }
    db.exec("SET max_vacuum_tasks=0")?;
    let checkpoint = db.exec("CHECKPOINT");
    db.exec("SET max_vacuum_tasks=1")?;
    checkpoint
}

impl Tiering {
    pub fn open(tenant: &str, remote: bool) -> Result<(Self, Archive)> {
        let hot = setting("MINI_LOG_HOT_HOURS", 0, 0, 87600)? as i64;
        let retention = setting("MINI_LOG_RETENTION_HOURS", 0, 0, 87600)? as i64;
        let interval = setting("MINI_LOG_TIER_INTERVAL_SECONDS", 60, 1, 86400)?;
        ensure!(
            retention == 0 || (hot > 0 && retention > hot),
            "log retention must exceed a positive hot window"
        );
        let mut archive = Archive::default();
        let folder = if let Some(root) = std::env::var_os("MINI_LOG_ARCHIVE_ROOT") {
            ensure!(
                !remote && !root.is_empty(),
                "log archives require embedded DuckDB and a directory"
            );
            let path = PathBuf::from(root).canonicalize()?.join(tenant);
            if hot > 0 && !path.try_exists()? {
                let mut builder = DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
                builder.create(&path)?;
            }
            if tenant_folder(&path)? {
                let manifest = path.join("manifest.json");
                if hot > 0 && !manifest.try_exists()? {
                    ensure!(
                        fs::read_dir(&path)?.next().is_none(),
                        "missing managed archive manifest"
                    );
                    let mut file = File::create_new(manifest)?;
                    file.write_all(b"[]")?;
                    file.sync_all()?;
                }
                archive = Archive::open(&path)?;
                ensure!(
                    hot == 0 || archive.manifest.iter().all(|p| p.generation.is_some()),
                    "use a dedicated root for automatic log tiering"
                );
            }
            Some(path)
        } else {
            ensure!(
                hot == 0,
                "MINI_LOG_HOT_HOURS requires MINI_LOG_ARCHIVE_ROOT"
            );
            None
        };
        Ok((
            Self {
                folder,
                interval,
                hot,
                retention,
                delay_ms: setting("MINI_LOG_YIELD_MS", 60, 0, 500)? as u64,
                session: Mutex::default(),
                stats: Mutex::default(),
            },
            archive,
        ))
    }
    pub fn managed(&self) -> bool {
        self.hot > 0
    }
    pub fn managed_folder(&self) -> Option<&Path> {
        self.folder.as_deref().filter(|_| self.managed())
    }
    pub fn period(&self) -> Option<Duration> {
        self.folder
            .as_ref()
            .map(|_| Duration::from_secs(self.interval as u64))
    }
    pub fn attach(&self, reader: &Session) -> Result<()> {
        if self.folder.is_some() {
            *self.session.lock().unwrap() = Some(reader.reader()?);
        }
        Ok(())
    }
    pub fn trace_finished(&self, elapsed: Duration) {
        if self.managed()
            && self.delay_ms > 0
            && elapsed >= Duration::from_millis((self.delay_ms / 2).max(1))
        {
            self.stats.lock().unwrap().last_slow_trace = Some(Instant::now());
        }
    }
    pub fn status(&self) -> Value {
        let s = self.stats.lock().unwrap();
        json!({"mode":if self.managed(){"auto"}else if self.folder.is_some(){"readOnly"}else{"off"},
          "hotHours":self.hot,"retentionHours":self.retention,"intervalSeconds":self.interval,
          "lastMove":s.last_move,"running":s.running,"startedMs":s.started,"finishedMs":s.finished,"lastOk":s.last_ok,
          "failures":s.failures,"refreshes":s.refreshed,"movedRows":s.moved,
          "expiredRows":s.expired,"lastHour":s.last_hour,"activeHour":s.active_hour,
          "completedSlices":s.done,"totalSlices":s.total,"paused":s.paused,
          "deferredMergeCycles":s.deferred_merges,"checkpointFailures":s.checkpoint_failures,"checkpointInputWalBytes":s.checkpoint_wal,"lastWalBytes":s.last_wal,"checkpointWarmed":s.warmed,"traceYields":s.trace_yields,"auditYields":s.audit_yields,"writeYields":s.write_yields,"yieldMs":self.delay_ms,"yieldCount":s.yields,"delayedMs":s.delayed_ms})
    }
    // Never sleep inside a DuckDB worker. At a slice boundary prefer a
    // quiet gap in trace traffic, but bound the wait to avoid starvation.
    fn throttle(&self, app: &crate::Collector, previous: Duration) {
        if self.delay_ms == 0 {
            return;
        }
        let priority = || app.gate(true).active.available_permits() < app.gate(true).capacity;
        let writing = || {
            let stats = &app.writer.stats;
            stats.executing.load(std::sync::atomic::Ordering::Relaxed)
                || crate::load(&stats.depth) != 0
                || stats
                    .last_slow_batch
                    .lock()
                    .unwrap()
                    .is_some_and(|at| at.elapsed() < Duration::from_millis(self.delay_ms))
        };
        let busy = app.log_searches.waiting.available_permits() < app.log_searches.wait_capacity
            || app.reads.waiting.available_permits() < app.reads.wait_capacity;
        let quiet = Duration::from_millis(self.delay_ms * 2);
        let audit_stalled = || app.writer.stats.timing.audit_write.recently_stalled();
        let recent_slow_trace = || {
            self.stats
                .lock()
                .unwrap()
                .last_slow_trace
                .is_some_and(|at| at.elapsed() < quiet)
        };
        if !busy && !priority() && !audit_stalled() && !recent_slow_trace() && !writing() {
            return;
        }
        {
            let mut s = self.stats.lock().unwrap();
            s.paused = true;
            s.yields += 1;
        }
        let start = Instant::now();
        if busy {
            // Share storage bandwidth under continuous pressure. A slow
            // previous COPY earns the foreground up to three yield periods.
            let budget = Duration::from_millis(self.delay_ms);
            std::thread::sleep(previous.clamp(budget, budget * 3));
        }
        // An expensive read can finish between two pressure samples.
        // Give it a short recovery window but never starve maintenance.
        let mut delayed_for_trace = false;
        let mut delayed_for_audit = false;
        let mut delayed_for_write = false;
        while start.elapsed() < Duration::from_millis(self.delay_ms * 4) {
            let audit = audit_stalled();
            let slow = recent_slow_trace();
            let write = writing();
            if !audit && !slow && !priority() && !write {
                break;
            }
            delayed_for_trace |= slow;
            delayed_for_audit |= audit;
            delayed_for_write |= write;
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut s = self.stats.lock().unwrap();
        s.paused = false;
        s.write_yields += u64::from(delayed_for_write);
        s.audit_yields += u64::from(delayed_for_audit);
        s.trace_yields += u64::from(delayed_for_trace);
        s.delayed_ms += start.elapsed().as_millis() as u64;
    }

    // COPY and manifest sync can outlast the quiet gap observed before
    // DELETE. Under sustained ingestion, prefer the gap just after a writer
    // commit. No publication lock is held and a stalled writer cannot block
    // maintenance indefinitely.
    fn yield_before_commit(&self, stats: &crate::writer::Stats, before: u64) -> u64 {
        let current = crate::load(&stats.telemetry_batches);
        if self.delay_ms == 0 || current.saturating_sub(before) < 2 {
            return 0;
        }
        let start = Instant::now();
        let budget = Duration::from_millis((self.delay_ms * 2).min(120));
        while start.elapsed() < budget {
            if crate::load(&stats.telemetry_batches) != current
                && !stats.executing.load(Ordering::Relaxed)
                && crate::load(&stats.depth) == 0
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        start.elapsed().as_micros() as u64
    }

    // Use the existing archive connection. No extra writer, no FORCE, and no
    // overlap with a move or its temporary change to the automatic threshold.
    pub fn checkpoint(&self, app: &crate::Collector) -> Result<Value> {
        let Ok(_slot) = MAINTENANCE.try_lock() else {
            return Ok(Value::Null);
        };
        let Some(wal) = app.backend.wal_bytes() else {
            return Ok(Value::Null);
        };
        // Keep the first automatic cycle short after schema changes. Only
        // expand the budget once a WAL rollover has actually been observed.
        let stats = &app.writer.stats;
        let (warmup, due, defer, before) = {
            let mut s = self.stats.lock().unwrap();
            let previous = std::mem::replace(&mut s.last_wal, wal);
            let batches = crate::load(&stats.telemetry_batches);
            let before = s.last_batches;
            let (due, defer) = s.checkpoint_plan(Instant::now(), batches, wal);
            (!s.warmed && wal < previous, due, defer, before)
        };
        if !warmup && !due {
            return Ok(Value::Null);
        }
        let mut guard = self.session.lock().unwrap();
        let session = guard.as_mut().context("archive session unavailable")?;
        if warmup {
            session.run(use_fallback)?;
            self.stats.lock().unwrap().warmed = true;
        }
        // Prefer the gap immediately after a writer commit. Never delay an
        // urgent flush. Recheck queue state after yielding to the writer.
        if due && defer && wal < URGENT_WAL {
            self.yield_before_commit(stats, before);
        }
        if !due || stats.executing.load(Ordering::Relaxed) || crate::load(&stats.depth) > 0 {
            return Ok(Value::Null);
        }
        let input_wal = app.backend.wal_bytes().unwrap_or(wal);
        let started = Instant::now();
        let result = stats
            .timing
            .checkpoint
            .measure(|| session.run(|db| checkpoint_db(db, defer)));
        let elapsed = started.elapsed();
        let mut s = self.stats.lock().unwrap();
        s.checkpoint_wal = input_wal;
        if result.is_err() {
            s.checkpoint_failures += 1;
        } else {
            s.last_checkpoint = Some(Instant::now());
            s.checkpoint_elapsed = elapsed;
            s.deferred_merges = if defer {
                s.deferred_merges.saturating_add(1)
            } else {
                0
            };
        }
        result.map(|()| Value::Null)
    }

    pub fn tick(&self, app: &crate::Collector) -> Result<Value> {
        let folder = self.folder.as_ref().context("archive disabled")?;
        // Serialize maintenance across tenants, without occupying a reader
        // from the query pool or the application write queue.
        let _slot = MAINTENANCE.lock().unwrap();
        if self.managed() && (app.data_disk.blocked() || app.archive_disk.blocked()) {
            app.deferred_ticks.fetch_add(1, Ordering::Relaxed);
            return Ok(Value::Null);
        }
        let mut session = self.session.lock().unwrap();
        let session = session.as_mut().context("archive session unavailable")?;
        {
            let mut s = self.stats.lock().unwrap();
            s.running = true;
            s.active_hour = None;
            s.done = 0;
            s.total = 0;
            s.started = now();
        }
        let result = session.run(|db| self.step(db, folder, app, now() / HOUR));
        app.writer
            .stats
            .archive_active
            .store(false, Ordering::Relaxed);
        let mut s = self.stats.lock().unwrap();
        s.running = false;
        s.finished = now();
        s.last_ok = result.is_ok();
        if let Ok((hour, moved, expired, changed)) = &result {
            if hour.is_some() {
                s.last_hour = *hour;
            }
            s.moved += moved;
            s.expired += expired;
            s.refreshed += u64::from(*changed);
        } else {
            s.failures += 1;
            eprintln!(
                "[mini-apm-rust] log tier maintenance failed; check archive storage, manifest and DuckDB budget"
            );
        }
        result.map(|_| Value::Null)
    }

    fn step(
        &self,
        db: Db<'_>,
        folder: &Path,
        app: &crate::Collector,
        current: i64,
    ) -> Result<(Option<i64>, u64, u64, bool)> {
        let ranges = &app.writer.stats.empty_logs;
        let old = ranges.snapshot();
        let idle = (None, 0, 0, false);
        if !tenant_folder(folder)? {
            ensure!(
                !self.managed() && old.manifest.is_empty(),
                "archive folder missing"
            );
            return Ok(idle);
        }
        let disk = Archive::open(folder)?;
        if disk.manifest != old.manifest {
            ensure!(!self.managed(), "managed archive changed externally");
            for part in &disk.manifest {
                if let Some(prev) = old
                    .manifest
                    .iter()
                    .find(|p| p.hour == part.hour && p.generation == part.generation)
                {
                    ensure!(prev == part, "published files must be immutable");
                } else {
                    verify(db, folder, part)?;
                }
            }
            ranges.publish(disk, None);
            return Ok((None, 0, 0, true));
        }
        if !self.managed() {
            return Ok(idle);
        }
        let expire = if self.retention == 0 {
            0
        } else {
            current - self.retention
        };
        let cutoff = (current - self.hot) * HOUR;
        let mut parts = disk.manifest;
        let mut retired = Vec::new();
        let mut expired = 0;
        for part in &parts {
            if part.hour < expire {
                expired += part.rows as u64;
                retired.extend(part.paths(folder)?);
            }
        }
        parts.retain(|p| p.hour >= expire);
        let before = crate::load(&app.writer.stats.telemetry_batches);
        let mut timing = MoveTiming::default();
        let mut follow_up = Vec::new().into_iter();
        let mut committing = Instant::now();
        let (hour, moved, expired, changed) = db.transaction(|db| {
            let first: Option<i64> = db.conn.query_row(
                "SELECT min(timestamp_ms) FROM application_logs WHERE timestamp_ms < ?",
                [cutoff],
                |r| r.get(0),
            )?;
            let hour = first.map(|t| t / HOUR);
            let mut moved = 0;
            if let Some(h) = hour {
                let condition = predicate(h);
                let rows = row_count(db, &condition)?;
                // Give ongoing writes headroom for the COPY phase too.
                if app.writer.small_managed && rows >= 131_072 {
                    if background_enabled(app) {
                        use_fallback(db)?;
                        timing.checkpoint_mib = FALLBACK_MIB;
                        self.stats.lock().unwrap().warmed = true;
                    } else {
                        timing.checkpoint_mib =
                            checkpoint_mib(app.backend.wal_bytes().unwrap_or(0), rows as u64);
                        db.exec(&format!(
                            "SET checkpoint_threshold='{}MiB'",
                            timing.checkpoint_mib
                        ))?;
                        app.writer
                            .stats
                            .checkpoint_raised
                            .store(true, Ordering::Relaxed);
                    }
                }
                if h < expire {
                    expired += rows as u64;
                } else {
                    let previous = parts
                        .iter()
                        .position(|p| p.hour == h)
                        .map(|i| parts.remove(i));
                    let exporting = Instant::now();
                    let part = save_hour(db, folder, h, rows, previous.as_ref(), app, &mut timing)?;
                    timing.export_us = exporting.elapsed().as_micros() as u64;
                    if let Some(prev) = previous {
                        retired.extend(prev.paths(folder)?);
                    }
                    parts.push(part);
                    moved = rows as u64;
                }
                self.throttle(app, Duration::from_micros(timing.max_slice_us));
                timing.wal_before = app.backend.wal_bytes().unwrap_or(0);
                let split = moved > 0
                    && self.delay_ms > 0
                    && background_enabled(app)
                    && crate::load(&app.writer.stats.telemetry_batches).saturating_sub(before) >= 2;
                follow_up = cleanup_plan(db, condition, rows, split)?.into_iter();
                follow_up
                    .next()
                    .context("empty cleanup plan")?
                    .delete(db, &mut timing)?;
            }
            let changed = moved > 0 || !retired.is_empty();
            if changed {
                parts.sort_unstable_by_key(|p| p.hour);
                let publishing = Instant::now();
                timing.publish_start_ms = now();
                // Retention can also retire older hours in this transaction.
                let end = hour.map_or(expire, |h| (h + 1).max(expire)) * HOUR;
                publish(folder, &parts, ranges, end)?;
                timing.publish_end_ms = now();
                timing.publish_us = publishing.elapsed().as_micros() as u64;
            }
            if timing.checkpoint_mib > 0 && moved > 0 {
                timing.commit_yield_us = self.yield_before_commit(&app.writer.stats, before);
            }
            committing = Instant::now();
            Ok((hour, moved, expired, changed))
        })?;
        // An overlapping reader can still have seen the hot copy between
        // manifest publication and commit. Invalidate in-flight fills too.
        if let Some(hour) = hour {
            timing.committed(committing);
            ranges.moved_through((hour + 1) * HOUR);
            for chunk in follow_up {
                let deleted = db.transaction(|db| {
                    if !chunk.delete_if_unchanged(db, &mut timing)? {
                        return Ok(false);
                    }
                    timing.commit_yield_us += self.yield_before_commit(&app.writer.stats, before);
                    committing = Instant::now();
                    Ok(true)
                })?;
                if deleted {
                    timing.committed(committing);
                    ranges.moved_through((hour + 1) * HOUR);
                }
            }
            timing.wal_after = app.backend.wal_bytes().unwrap_or(0);
            self.stats.lock().unwrap().last_move = timing;
        }
        // All readers of the old generation drained at the publication barrier.
        for path in retired {
            fs::remove_file(path)?;
        }
        Ok((hour, moved - timing.deferred_rows, expired, changed))
    }
}

fn tenant_folder(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        other => {
            ensure!(other?.is_dir(), "invalid tenant archive directory");
            Ok(true)
        }
    }
}
fn predicate(hour: i64) -> String {
    format!(
        "timestamp_ms >= {} AND timestamp_ms < {}",
        hour * HOUR,
        (hour + 1) * HOUR
    )
}
fn nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("archive nonce unavailable"))?;
    Ok(hex::encode(bytes))
}
fn verify(db: Db<'_>, folder: &Path, part: &Part) -> Result<()> {
    let source = part.source(folder)?;
    crate::log_keys::check_columns(db, &source)?;
    let paths = part.paths(folder)?;
    let mut total = 0;
    for (i, path) in paths.iter().enumerate() {
        let edge = |k: usize| part.hour * HOUR + HOUR * k as i64 / paths.len() as i64;
        let (rows,valid):(i64,i64)=db.conn.query_row(
            &format!("SELECT count(*),countif(timestamp_ms >= {} AND timestamp_ms < {}) FROM read_parquet({},hive_partitioning=false)",
            edge(i),edge(i+1),sql_path(path)?),[],|r|Ok((r.get(0)?,r.get(1)?)))?;
        ensure!(rows == valid, "invalid slice time range");
        total += rows;
    }
    ensure!(total == part.rows, "archive verification failed");
    Ok(())
}

fn save_hour(
    db: Db<'_>,
    folder: &Path,
    hour: i64,
    rows: i64,
    previous: Option<&Part>,
    app: &crate::Collector,
    timing: &mut MoveTiming,
) -> Result<Part> {
    let tier = &app.tiering;
    let count = if tier.delay_ms == 0 {
        1
    } else {
        ((rows + previous.map_or(0, |p| p.rows) - 1) / 85_000 + 1).clamp(1, 12) as usize
    };
    let mut part = Part {
        hour,
        rows,
        bytes: 0,
        generation: Some(nonce()?),
        slices: if count > 1 { vec![0; count] } else { vec![] },
    };
    {
        let mut stats = tier.stats.lock().unwrap();
        stats.active_hour = Some(hour);
        stats.total = count;
    }
    let previous = previous.map(|p| p.source(folder)).transpose()?;
    let mut previous_cost = Duration::ZERO;
    let paced = count > 1 && background_enabled(app);
    if paced {
        app.writer
            .stats
            .archive_active
            .store(true, Ordering::Relaxed);
    }
    let before = crate::load(&app.writer.stats.telemetry_batches);
    for (i, path) in part.paths(folder)?.into_iter().enumerate() {
        ensure!(!path.try_exists()?, "duplicate generation");
        tier.throttle(app, previous_cost);
        // COPY itself writes to the device before the explicit sync.
        // Pace both separately; neither wait is part of the slice I/O cost.
        if paced {
            timing.copy_yield_us += tier.yield_before_commit(&app.writer.stats, before);
        }
        let copying = Instant::now();
        let edge = |k: usize| hour * HOUR + HOUR * k as i64 / count as i64;
        let condition = format!(
            "timestamp_ms >= {} AND timestamp_ms < {}",
            edge(i),
            edge(i + 1)
        );
        let mut select = format!("SELECT * FROM application_logs WHERE {condition}");
        if let Some(old) = &previous {
            // IDs are immutable including event time, so replay cannot
            // straddle two slices. Repartition legacy hours on late writes.
            let keep = format!(
                "FROM {old} WHERE {condition} AND event_id NOT IN (SELECT event_id FROM application_logs WHERE {condition})"
            );
            let retained: i64 = db
                .conn
                .query_row(&format!("SELECT count(*) {keep}"), [], |r| r.get(0))?;
            part.rows += retained;
            select.push_str(&format!(" UNION ALL SELECT * {keep}"));
        }
        db.exec(&format!(
            "COPY ({select}) TO {} (FORMAT PARQUET, COMPRESSION ZSTD, COMPRESSION_LEVEL 1, ROW_GROUP_SIZE 32768)",
            sql_path(&path)?
        ))?;
        let file = File::open(&path)?;
        // A durable Parquet sync can occupy the same device as a foreground
        // WAL commit. Prefer the gap just after the writer drains. Include
        // this wait in export time, but not in the next slice's I/O budget.
        let copy_cost = copying.elapsed();
        if paced {
            timing.sync_yield_us += tier.yield_before_commit(&app.writer.stats, before);
        }
        let syncing = Instant::now();
        file.sync_all()?;
        let sync_us = syncing.elapsed().as_micros() as u64;
        timing.max_sync_us = timing.max_sync_us.max(sync_us);
        timing.sync_us += sync_us;
        previous_cost = copy_cost + syncing.elapsed();
        let bytes = file.metadata()?.len();
        if count > 1 {
            part.slices[i] = bytes;
        }
        timing.max_slice_us = timing.max_slice_us.max(previous_cost.as_micros() as u64);
        part.bytes += bytes;
        tier.stats.lock().unwrap().done = i + 1;
    }
    verify(db, folder, &part)?;
    Ok(part)
}

fn publish(folder: &Path, parts: &[Part], ranges: &EmptyRanges, end: i64) -> Result<()> {
    let pending = folder.join(format!("manifest-{}.partial", nonce()?));
    let bytes = serde_json::to_vec(parts)?;
    ensure!(bytes.len() <= 4 * 1024 * 1024, "archive manifest too large");
    let mut file = File::create_new(&pending)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(pending, folder.join("manifest.json"))?;
    #[cfg(unix)]
    File::open(folder)?.sync_all()?;
    let archive = Archive::open(folder)?;
    ranges.publish(archive, Some(end));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Backend, writer};

    #[test]
    fn cleanup_limits_evenly_distributed_million_row_deletes() -> Result<()> {
        let mut session = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 1,
            memory: 128,
            temp: 0,
        });
        session.run(|db| {
            db.exec("CREATE TABLE application_logs AS SELECT i AS timestamp_ms FROM range(1000000) AS r(i)")?;
            let plan = cleanup_plan(db, predicate(0), 1_000_000, true)?;
            assert_eq!(plan.len(), 4);
            assert!(plan.iter().all(|part| part.rows == 250_000));
            Ok(())
        })
    }

    #[test]
    fn cleanup_rechecks_each_range_and_keeps_concurrent_inserts() -> Result<()> {
        let mut session = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 1,
            memory: 128,
            temp: 0,
        });
        session.connect()?;
        let mut writer = session.reader()?;
        session.run(|db| {
            db.exec("CREATE TABLE application_logs AS SELECT i AS timestamp_ms FROM range(900000) AS r(i)")?;
            let mut timing = MoveTiming::default();
            let plan = db.transaction(|db| {
                assert_eq!(cleanup_plan(db, predicate(0), 900000, false)?.len(), 1);
                let plan = cleanup_plan(db, predicate(0), 900000, true)?;
                assert_eq!(plan.len(), 3);
                plan[0].delete(db, &mut timing)?;
                Ok(plan)
            })?;
            // A late event at the boundary changes the next chunk. A row
            // arriving after the final snapshot must also survive DELETE.
            writer.run(|w| w.exec("INSERT INTO application_logs VALUES (300000)"))?;
            assert!(!db.transaction(|db| plan[1].delete_if_unchanged(db, &mut timing))?);
            assert_eq!(timing.deferred_rows, 300000);
            db.transaction(|db| {
                assert_eq!(row_count(db, &plan[2].predicate)?, 300000);
                writer.run(|w| w.exec("INSERT INTO application_logs VALUES (899999)"))?;
                assert!(plan[2].delete_if_unchanged(db, &mut timing)?);
                Ok(())
            })?;
            assert_eq!(row_count(db, &plan[1].predicate)?, 300001);
            assert_eq!(row_count(db, &plan[2].predicate)?, 1);
            assert_eq!(row_count(db, "TRUE")?, 300002);
            Ok(())
        })
    }

    #[test]
    fn slow_checkpoints_reduce_work_without_shortening_spacing() {
        let now = Instant::now();
        let mut s = Stats::default();
        assert!(!s.checkpoint_plan(now, 1, WARMED_WAL).0);
        s.warmed = true;
        assert!(!s.checkpoint_plan(now, 1, WARMED_WAL - 1).0);
        assert!(s.checkpoint_plan(now, 1, WARMED_WAL).0);
        s.last_checkpoint = Some(now);
        s.checkpoint_elapsed = SLOW_CHECKPOINT;
        let due = now + CHECKPOINT_SPACING;
        assert!(
            !s.checkpoint_plan(due - Duration::from_millis(1), 2, SLOW_WAL)
                .0
        );
        assert!(s.checkpoint_plan(due, 3, SLOW_WAL).0);
        assert!(!s.checkpoint_plan(due, 4, SLOW_WAL - 1).0);
        s.checkpoint_elapsed = Duration::from_millis(100);
        assert!(!s.checkpoint_plan(due, 5, SLOW_WAL).0);
        assert!(s.checkpoint_plan(due, 5, BACKGROUND_WAL).0);
    }

    #[test]
    fn busy_checkpoint_only_defers_merges_temporarily() -> Result<()> {
        let now = Instant::now();
        let mut s = Stats::default();
        assert_eq!(s.checkpoint_plan(now, 0, 100), (false, false));
        assert_eq!(s.checkpoint_plan(now, 0, INITIAL_WAL - 1), (false, false));
        assert_eq!(s.checkpoint_plan(now, 0, INITIAL_WAL), (true, false));
        for i in 1..=10 {
            assert_eq!(s.checkpoint_plan(now, i, BACKGROUND_WAL), (true, true));
            s.deferred_merges += 1;
        }
        s.last_checkpoint = Some(now);
        assert_eq!(s.checkpoint_plan(now, 10, BACKGROUND_WAL), (false, true));
        assert_eq!(s.checkpoint_plan(now, 10, URGENT_WAL), (true, true));
        assert_eq!(s.checkpoint_plan(now, 10, 100), (false, true));
        assert_eq!(s.checkpoint_plan(now + MERGE_IDLE, 10, 0), (false, false));
        assert_eq!(s.checkpoint_plan(now + MERGE_IDLE, 10, 100), (true, false));
        assert_eq!(s.checkpoint_plan(now + MERGE_IDLE, 11, 100), (false, true));
        s.deferred_merges = 0;
        assert_eq!(
            s.checkpoint_plan(now + CHECKPOINT_SPACING, 12, BACKGROUND_WAL),
            (true, true)
        );
        assert_eq!(
            s.checkpoint_plan(now + CHECKPOINT_SPACING + MERGE_IDLE, 12, 100),
            (false, false)
        );
        let mut session = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 1,
            memory: 256,
            temp: 0,
        });
        session.run(|db| {
            db.exec("SET max_vacuum_tasks=1")?;
            let limit = || db.strings("SELECT current_setting('max_vacuum_tasks')::VARCHAR", &[]);
            let initial = limit()?;
            checkpoint_db(db, true)?;
            assert_eq!(limit()?, initial);
            Ok(())
        })
    }

    #[test]
    fn restoring_checkpoint_skips_active_maintenance_and_respects_sampling() -> Result<()> {
        let mut session = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 1,
            memory: 256,
            temp: 0,
        });
        let stats = writer::Stats::default();
        let initial = session.run(|db| {
            db.exec(writer::NORMAL_CHECKPOINT)?;
            db.strings("SELECT current_setting('checkpoint_threshold')", &[])
        })?;
        let mut reader = session.reader()?;
        let threshold =
            |db: Db<'_>| db.strings("SELECT current_setting('checkpoint_threshold')", &[]);
        reader.run(|db| db.exec("SET checkpoint_threshold='14MiB'"))?;
        assert_ne!(session.run(threshold)?, initial);
        stats.checkpoint_raised.store(true, Ordering::Relaxed);
        stats.telemetry_batches.store(15, Ordering::Relaxed);
        restore_checkpoint(&mut session, &stats);
        assert!(stats.checkpoint_raised.load(Ordering::Relaxed));
        stats.telemetry_batches.store(16, Ordering::Relaxed);
        {
            let _slot = MAINTENANCE.lock().unwrap();
            restore_checkpoint(&mut session, &stats);
            assert!(stats.checkpoint_raised.load(Ordering::Relaxed));
        }
        restore_checkpoint(&mut session, &stats);
        assert!(!stats.checkpoint_raised.load(Ordering::Relaxed));
        assert_eq!(reader.run(threshold)?, initial);
        Ok(())
    }

    #[test]
    fn checkpoint_headroom_accounts_for_existing_wal_and_rounds_up() {
        assert_eq!(checkpoint_mib(0, 0), 4);
        assert_eq!(checkpoint_mib(0, 131_072), 5);
        assert_eq!(checkpoint_mib(1, 131_072), 6);
        assert_eq!(checkpoint_mib(MIB, 1_000_000), 13);
        assert_eq!(checkpoint_mib(16 * MIB, 1_000_000), 24);
        assert_eq!(checkpoint_mib(u64::MAX, u64::MAX), 24);
    }
}
