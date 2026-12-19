//! Search the tenant's application and access logs without copying them into a second index.
use crate::{
    db::{Db, int, text},
    ingest::{self, Kind},
    log_archive::Archive,
    queries::Query,
    redaction,
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use duckdb::types::Value as D;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

const DAY: i64 = 86_400_000;
const ORDER: &str = "timestamp_ms DESC,trace_id DESC,span_id DESC,source DESC,seq DESC";

// Per-tenant range summaries and a byte-capped cache of redacted application
// pages. Never use a partial page unless it proves at least limit+1 matches.
#[derive(Default)]
pub struct EmptyRanges(Mutex<RangeState>, RwLock<()>);

#[derive(Default)]
struct RangeState {
    archive: Arc<Archive>,
    hours: crate::log_hints::Hours,
    entries: VecDeque<Range>,
    pages: VecDeque<Page>,
    capacity: usize,
    page_hits: u64,
    page_misses: u64,
    direct_hits: u64,
    direct_empty: u64,
    rolling_hits: u64,
    // No forward reuse until the single writer has bounded existing data.
    newest: Option<[i64; 6]>,
    // Known empty intervals between consecutive committed timestamps.
    // Never infer a gap across bootstrap, late data or archive publication.
    gaps: [VecDeque<(i64, i64)>; 6],
    span_invalidations: u64,
    span_batches: u64,
    span_overflows: u64,
    no_legacy_errors: bool,
    serial: u64,
    hits: u64,
}

// A collision only invalidates an extra page. Never use this fingerprint
// to match a span or to look up a page.
fn trace_key(id: &str) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}
const MAX_CHANGES: usize = 256;

const LEVELS: [&str; 6] = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"];

fn level_mask(filter: Option<&String>) -> u8 {
    let Some(levels) = filter else { return u8::MAX };
    LEVELS.iter().enumerate().fold(0, |mask, (i, name)| {
        if levels.split(',').any(|v| v == *name) {
            mask | (1 << i)
        } else {
            mask
        }
    })
}

struct Page {
    levels: u8,
    // The last timestamp proven safe, potentially beyond the original query.
    through: i64,
    traces: Vec<u64>,
    scoped_legacy: bool,
    key: [u8; 32],
    start: i64,
    end: i64,
    saved: Instant,
    rows: Vec<u8>,
    // End of the first requested prefix, excluding the closing bracket.
    prefix: Option<(usize, usize, String)>,
    more: bool,
    // Descending timestamps make bounds a pair of binary searches.
    times: Vec<i64>,
}
impl Page {
    fn size(&self) -> usize {
        self.rows.capacity()
            + self.prefix.as_ref().map_or(0, |(_, _, s)| s.capacity())
            + (self.times.capacity() + self.traces.capacity()) * 8
            + std::mem::size_of::<Self>()
    }
    fn covers(&self, key: &[u8; 32], q: &Search) -> bool {
        if self.key != *key
            || self.start > q.start
            || self.through < q.end
            || self.saved.elapsed() >= Duration::from_secs(10)
        {
            return false;
        }
        if !self.more {
            return true;
        }
        let first = self.times.partition_point(|&v| v > q.end);
        let last = self.times.partition_point(|&v| v >= q.start);
        last - first > q.limit
    }
}

fn page_cursor(row: &Value) -> Result<String> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&(
        &row["timestamp"],
        &row["traceId"],
        &row["spanId"],
        &row["kind"],
        &row["eventId"],
    ))?))
}

fn trim_page(data: &mut Value, limit: usize) -> Result<()> {
    let rows = data["logs"].as_array_mut().context("missing rows")?;
    if rows.len() <= limit {
        return Ok(());
    }
    rows.truncate(limit);
    let row = &rows[limit - 1];
    let next = page_cursor(row)?;
    data["hasMore"] = json!(true);
    data["nextCursor"] = json!(next);
    Ok(())
}

impl RangeState {
    // A queued request can be older than the newest committed batch.
    // Reuse only up to the first possible change across every selected level.
    fn coverage(&self, levels: u8, end: i64) -> i64 {
        let Some(newest) = self.newest else {
            return end;
        };
        newest
            .iter()
            .enumerate()
            .filter(|(i, _)| levels & (1 << i) != 0)
            .map(|(i, &high)| {
                if high <= end {
                    i64::MAX
                } else {
                    self.gaps[i]
                        .iter()
                        .rev()
                        .find(|&&(a, b)| a <= end && end <= b)
                        .map_or(end, |&(_, b)| b)
                }
            })
            .min()
            .unwrap_or(end)
    }

    // A local move preserves membership but changes the archived flag.
    // Always cancel in-flight fills and negative ranges. A truncated page
    // sorted newest-first proves every returned row is newer than the move
    // if its oldest cached timestamp is above the affected hour.
    fn invalidate_through(&mut self, end_exclusive: i64) {
        self.entries.clear();
        self.pages.retain(|page| {
            page.start >= end_exclusive
                || (page.more && page.times.last().is_some_and(|t| *t >= end_exclusive))
        });
    }

    fn bytes(&self) -> usize {
        self.pages.iter().map(Page::size).sum()
    }
    fn insert(&mut self, page: Page) {
        if page.size() > self.capacity {
            return;
        }
        while !self.pages.is_empty()
            && (self.pages.len() >= 64 || self.bytes() + page.size() > self.capacity)
        {
            self.pages.pop_front();
        }
        self.pages.push_back(page);
    }
}

struct Range {
    levels: u8,
    through: i64,
    fingerprint: [u8; 32],
    start: i64,
    end: i64,
    serial: u64,
    empty: bool,
    scoped_legacy: bool,
    // Until the SELECT returns, its trace dependencies are unknown.
    changed: Vec<u64>,
}

fn archive_end(archive: &Archive) -> i64 {
    archive
        .manifest
        .iter()
        .map(|part| (part.hour + 1) * crate::log_archive::HOUR - 1)
        .max()
        .unwrap_or(0)
}

impl EmptyRanges {
    pub fn new(archive: Archive) -> Self {
        Self(
            Mutex::new(RangeState {
                archive: Arc::new(archive),
                ..RangeState::default()
            }),
            RwLock::default(),
        )
    }
    pub fn set_budget(&self, bytes: usize) {
        self.0.lock().unwrap().capacity = bytes;
    }
    pub fn moved_through(&self, end_exclusive: i64) {
        self.0.lock().unwrap().invalidate_through(end_exclusive);
    }

    pub fn clear_pages(&self) {
        let mut state = self.0.lock().unwrap();
        state.entries.clear();
        state.pages.clear();
    }
    pub fn spans_changed<'a>(&self, ids: impl Iterator<Item = &'a str>) {
        let mut changes: Vec<_> = ids.take(MAX_CHANGES + 1).map(trace_key).collect();
        let overflow = changes.len() > MAX_CHANGES;
        if changes.is_empty() {
            return;
        }
        changes.sort_unstable();
        changes.dedup();
        let mut state = self.0.lock().unwrap();
        state.span_batches += 1;
        let before = state.pages.len();
        if overflow {
            state.span_overflows += 1;
            state.pages.clear();
            state.entries.clear();
        } else {
            state.pages.retain(|page| {
                !page.scoped_legacy && !page.traces.iter().any(|k| changes.binary_search(k).is_ok())
            });
            state.entries.retain_mut(|entry| {
                // A previously hidden legacy error may become visible after
                // service/instance resolution, even for an empty result.
                if entry.scoped_legacy {
                    return false;
                }
                if !entry.empty {
                    if entry.changed.len() + changes.len() > MAX_CHANGES {
                        return false;
                    }
                    entry.changed.extend_from_slice(&changes);
                }
                true
            });
        }
        state.span_invalidations += (before - state.pages.len()) as u64;
    }
    pub fn storage(&self, db: Db<'_>) -> Result<Value> {
        let _snapshot = self.1.read().unwrap();
        let archive = self.snapshot();
        // Block estimate omits uncheckpointed rows, overflow blocks and indexes.
        // Keep this metadata request out of the light health probe.
        let hot: Option<i64>=db.conn.query_row(
            "SELECT count(DISTINCT block_id)*(SELECT block_size FROM pragma_database_size() WHERE database_name=current_database())
             FROM pragma_storage_info('application_logs') WHERE persistent AND block_id>=0",
             [],|r|r.get(0))?;
        Ok(
            json!({"hotBlockBytes":hot,"archive":archive.status(),"compression":archive.compression(db)?}),
        )
    }

    pub fn snapshot(&self) -> Arc<Archive> {
        self.0.lock().unwrap().archive.clone()
    }
    // Pin each entire HTTP lookup (including both halves of a context).
    // Publishing waits for old scans, never for a reader pool connection.
    pub fn publish(&self, archive: Archive, local_end: Option<i64>) {
        let _exclusive = self.1.write().unwrap();
        let mut state = self.0.lock().unwrap();
        if let Some(newest) = &mut state.newest {
            let bound = archive_end(&archive);
            for ts in newest {
                *ts = (*ts).max(bound);
            }
        }
        state.gaps = Default::default();
        state.archive = Arc::new(archive);
        if let Some(end) = local_end {
            state.invalidate_through(end);
        } else {
            // External imports may add unseen terms anywhere.
            state.pages.clear();
            state.entries.clear();
            state.hours.truncate(0);
        }
    }
    // Embedded databases have one writer. Only skip legacy resolution if
    // startup proved the table empty and no legacy batch has arrived since.
    pub fn initialize_bounds(&self, db: Db<'_>) -> Result<()> {
        let legacy: Option<i64> = db.conn.query_row(
            "SELECT max(timestamp_ms) FROM application_errors",
            [],
            |row| row.get(0),
        )?;
        let high: i64 = db.conn.query_row(
            "SELECT coalesce(max(timestamp_ms),0) FROM application_logs",
            [],
            |row| row.get(0),
        )?;
        let mut state = self.0.lock().unwrap();
        state.gaps = Default::default();
        state.newest = Some(
            [high.max(legacy.unwrap_or(0))
                .max(archive_end(&state.archive)); 6],
        );
        state.no_legacy_errors = legacy.is_none();
        Ok(())
    }
    pub fn legacy_arriving(&self) {
        let mut state = self.0.lock().unwrap();
        if state.no_legacy_errors {
            // A previously hidden legacy row can change a service-scoped
            // result even if the current batch contains no matching spans.
            state.pages.clear();
            state.entries.clear();
            state.no_legacy_errors = false;
        }
    }
    pub fn warm(&self, db: Db<'_>, hours: usize) -> Result<()> {
        let built = crate::log_hints::Hours::build(db, hours, &self.snapshot())?;
        self.0.lock().unwrap().hours = built;
        Ok(())
    }
    pub fn committed<'a>(&self, rows: impl Iterator<Item = (Kind, &'a Value)>) {
        let mut state = self.0.lock().unwrap();
        let mut earliest = [i64::MAX; 6];
        let mut timestamp = i64::MAX;
        for (kind, row) in rows {
            let ms = row["timestamp"].as_i64().unwrap();
            timestamp = timestamp.min(ms);
            let level = match kind {
                Kind::ApplicationErrors => "ERROR",
                Kind::ApplicationLogs => {
                    state.hours.append(ms, row["message"].as_str().unwrap());
                    row["level"].as_str().unwrap()
                }
                _ => continue,
            };
            let i = LEVELS
                .iter()
                .position(|&v| level == v)
                .expect("validated level");
            earliest[i] = earliest[i].min(ms);
            if let Some(newest) = &mut state.newest {
                let before = newest[i];
                newest[i] = before.max(ms);
                let gaps = &mut state.gaps[i];
                if ms < before {
                    gaps.clear();
                } else if ms > before.saturating_add(1) {
                    if gaps.len() == 16 {
                        gaps.pop_front();
                    }
                    gaps.push_back((before, ms - 1));
                }
            }
        }
        // Restrict future coverage before acknowledging a matching write.
        // Keep historical pages valid up to (but not including) its timestamp.
        // For mixed or request searches use the conservative batch minimum.
        let scoped = state.newest.is_some();
        let cutoff = |levels: u8| {
            if !scoped || levels == 0 {
                return timestamp;
            }
            earliest
                .iter()
                .enumerate()
                .filter(|(i, _)| levels & (1 << i) != 0)
                .map(|(_, &ts)| ts)
                .min()
                .unwrap_or(timestamp)
        };
        state.entries.retain_mut(|e| {
            let at = cutoff(e.levels);
            e.through = e.through.min(at - 1);
            e.end < at
        });
        state.pages.retain_mut(|p| {
            let at = cutoff(p.levels);
            p.through = p.through.min(at - 1);
            p.end < at
        });
    }
    #[cfg(test)]
    pub fn invalidate_from(&self, timestamp: i64) {
        let mut state = self.0.lock().unwrap();
        state.entries.retain(|e| e.end < timestamp);
        state.pages.retain(|e| e.end < timestamp);
        state.hours.truncate(timestamp);
    }

    pub fn status(&self) -> Value {
        let state = self.0.lock().unwrap();
        json!({"pageCache":{"budgetBytes":state.capacity,"bytes":state.bytes(),"entries":state.pages.len(),"hits":state.page_hits,"misses":state.page_misses,"directHits":state.direct_hits,"directEmpty":state.direct_empty,"rollingHits":state.rolling_hits,
            "spanInvalidations":state.span_invalidations,"spanBatches":state.span_batches,"spanOverflows":state.span_overflows},"archive":state.archive.status(),"summary":state.hours.status(),"hits":state.hits,"entries":state.entries.iter().filter(|r| r.empty).count()})
    }

    pub fn search(&self, db: Db<'_>, mut search: Search) -> Result<Value> {
        let mut state = self.0.lock().unwrap();
        search.archive = state.archive.clone();
        search.skip_legacy = state.no_legacy_errors;
        let cache = state.capacity > 0 && search.kind == "application" && search.limit <= 100;
        if db.remote
            || search.cursor.is_some()
            || search.anchor.is_some()
            || search.ascending
            || search.direct_context
            || (!cache
                && (!search.filters.contains_key("q")
                    || search.filters.contains_key("service")
                    || search.filters.contains_key("instance")))
        {
            search.prune(&mut state.hours);
            drop(state);
            return search.load(db);
        }
        let fingerprint = search.fingerprint()?;
        let start = search.start;
        let end = search.end;
        let limit = search.limit;
        if cache {
            if let Some(page) = state
                .pages
                .iter()
                .rev()
                .find(|p| p.covers(&fingerprint, &search))
            {
                let forward = page.end < end;
                let bytes = page.rows.clone();
                state.rolling_hits += u64::from(forward);
                state.page_hits += 1;
                drop(state);
                let mut logs: Vec<Value> = serde_json::from_slice(&bytes)?;
                logs.retain(|r| {
                    r["timestamp"]
                        .as_i64()
                        .is_some_and(|time| (start..=end).contains(&time))
                });
                let mut result =
                    json!({"fromMs":start,"toMs":end,"logs":[],"hasMore":false,"nextCursor":null});
                result["logs"] = Value::Array(logs);
                trim_page(&mut result, limit)?;
                return Ok(result);
            }
            state.page_misses += 1;
            search.limit = (limit * 2).min(100);
        }
        let scoped_legacy = (search.filters.contains_key("service")
            || search.filters.contains_key("instance"))
            && search.includes_legacy_errors();
        let levels = if cache {
            level_mask(search.filters.get("level"))
        } else {
            0
        };
        // This comparison and in-flight registration share the writer lock.
        // A future-dated event already in storage must never be skipped.
        let high = state.newest.as_ref().and_then(|latest| {
            latest
                .iter()
                .enumerate()
                .filter(|(i, _)| levels & (1 << i) != 0)
                .map(|(_, &ts)| ts)
                .max()
        });
        let through = state.coverage(levels, end);
        let serial = {
            if let Some(covered) = state
                .entries
                .iter()
                .filter(|r| {
                    r.empty && r.start <= start && r.end >= start && r.fingerprint == fingerprint
                })
                .map(|r| r.end)
                .max()
            {
                state.hits += 1;
                if covered >= search.end {
                    return Ok(
                        json!({"logs":[],"hasMore":false,"nextCursor":null,"fromMs":start,"toMs":search.end}),
                    );
                }
                search.start = covered + 1;
            }
            state.serial += 1;
            let serial = state.serial;
            if state.entries.len() >= 128 {
                state.entries.pop_front();
            }
            state.entries.push_back(Range {
                levels,
                through,
                fingerprint,
                start,
                end: search.end,
                serial,
                empty: false,
                scoped_legacy,
                changed: Vec::new(),
            });
            serial
        };
        // Anchor the first one-minute scan at the newest possible match.
        // Otherwise after one quiet minute the fallback may read the whole day.
        if let Some(ts) = high {
            search.end = end.min(ts.max(search.start));
        }
        search.prune(&mut state.hours);
        if cache
            && !search.includes_legacy_errors()
            && let Some(last) = search.minutes.as_deref().and_then(|runs| runs.last())
        {
            search.end = search.end.min(last.1.max(search.start));
        }
        drop(state);
        let mut result = search.load(db);
        let mut page = None;
        if let Ok(data) = &mut result {
            data["fromMs"] = json!(start);
            data["toMs"] = json!(end);
            if cache
                && let Some(rows) = data["logs"].as_array()
                && !rows.is_empty()
            {
                let mut traces: Vec<_> = rows
                    .iter()
                    .filter_map(|r| r["traceId"].as_str())
                    .filter(|id| !id.is_empty())
                    .map(trace_key)
                    .collect();
                traces.sort_unstable();
                traces.dedup();
                page = Some(Page {
                    levels,
                    through,
                    traces,
                    scoped_legacy,
                    key: fingerprint,
                    start,
                    end,
                    saved: Instant::now(),
                    times: rows
                        .iter()
                        .map(|r| r["timestamp"].as_i64().unwrap())
                        .collect(),
                    more: data["hasMore"] == true,
                    prefix: if rows.len() > limit {
                        let end = serde_json::to_vec(&rows[..limit])?.len() - 1;
                        Some((limit, end, page_cursor(&rows[limit - 1])?))
                    } else {
                        None
                    },
                    rows: serde_json::to_vec(rows)?,
                });
                trim_page(data, limit)?;
            }
        }
        let mut state = self.0.lock().unwrap();
        if let Some(i) = state.entries.iter().position(|r| r.serial == serial) {
            if result
                .as_ref()
                .is_ok_and(|v| v["logs"].as_array().is_some_and(Vec::is_empty))
            {
                state.entries[i].empty = true;
                state.entries[i].changed = Vec::new();
            } else {
                let pending = state.entries.remove(i).unwrap();
                if let Some(mut page) = page
                    && !pending
                        .changed
                        .iter()
                        .any(|k| page.traces.binary_search(k).is_ok())
                {
                    page.through = pending.through;
                    state.insert(page)
                }
            }
        }
        result
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Cursor(i64, String, String, String, String);

pub struct Search {
    archive: Arc<Archive>,
    ascending: bool,
    direct_context: bool,
    skip_legacy: bool,
    anchor: Option<(String, String)>,
    app_start: i64,
    minutes: Option<Vec<(i64, i64)>>,
    start: i64,
    end: i64,
    limit: usize,
    cursor: Option<Cursor>,
    kind: String,
    filters: Query,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Anchor {
    kind: String,
    event_id: String,
    timestamp: i64,
    limit: Option<usize>,
}

pub enum Lookup {
    Page(Box<Search>),
    Context(Anchor),
}

impl Lookup {
    pub fn context(bytes: &[u8]) -> Result<Self> {
        let a: Anchor = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("expected application log anchor"))?;
        ensure!(
            matches!(a.kind.as_str(), "application" | "error")
                && ingest::hex_id(&a.event_id, 64)
                && (1..=253402300799999).contains(&a.timestamp)
                && (1..=50).contains(&a.limit.unwrap_or(10)),
            "invalid context anchor or limit"
        );
        Ok(Self::Context(a))
    }

    // Only reuse the exact redacted prefix, including its original cursor.
    // Keep log admission but skip the database reader on hits. Recuts,
    // contention and larger bodies take the normal bounded path.
    // Publication and writer invalidations
    // synchronize on the same state as ordinary searches.
    pub fn cached_page(&self, ranges: &EmptyRanges) -> Result<Option<Vec<u8>>> {
        let Self::Page(q) = self else { return Ok(None) };
        if q.kind != "application" || q.cursor.is_some() || q.limit > 100 {
            return Ok(None);
        }
        let key = q.fingerprint()?;
        let Ok(_snapshot) = ranges.1.try_read() else {
            return Ok(None);
        };
        let Ok(mut state) = ranges.0.try_lock() else {
            return Ok(None);
        };
        let Some(page) = state.pages.iter().rev().find(|p| p.covers(&key, q)) else {
            // The same snapshot protects the committed high water mark and
            // hour summaries. An absent literal can be proved without taking
            // a database reader. Never infer absence in an unindexed prefix.
            if state.no_legacy_errors
                && !q.filters.contains_key("match")
                && let Some(text) = q.filters.get("q")
                && let Some(high) = state.newest.and_then(|times| times.into_iter().max())
            {
                let end = q.end.min(high);
                if q.start <= end && state.hours.lower_bound(q.start, end, text) > end {
                    state.direct_empty += 1;
                    if state.capacity > 0 {
                        state.page_misses += 1;
                    }
                    return Ok(Some(serde_json::to_vec(&json!({
                        "logs": [], "hasMore": false, "nextCursor": null,
                        "fromMs": q.start, "toMs": q.end
                    }))?));
                }
            }
            return Ok(None);
        };
        let Some((limit, end, next)) = &page.prefix else {
            return Ok(None);
        };
        if *limit != q.limit
            || *end > 64 * 1024
            || page.times[0] > q.end
            || page.times[*limit] < q.start
        {
            return Ok(None);
        }
        let mut header = json!({"fromMs":q.start,"toMs":q.end,"hasMore":true,"nextCursor":next});
        if q.filters.get("match").is_some_and(|v| v == "zh") {
            header["terms"] = json!(q.needles().collect::<Vec<_>>());
        }
        let mut bytes = serde_json::to_vec(&header)?;
        bytes.pop();
        bytes.extend_from_slice(b",\"logs\":");
        bytes.extend_from_slice(&page.rows[..*end]);
        bytes.extend_from_slice(b"]}");
        let forward = page.end < q.end;
        state.rolling_hits += u64::from(forward);
        state.page_hits += 1;
        state.direct_hits += 1;
        Ok(Some(bytes))
    }

    pub fn run(self, db: Db<'_>, ranges: &EmptyRanges) -> Result<Value> {
        let _snapshot = ranges.1.read().unwrap();
        match self {
            Self::Page(search) => {
                let split = search
                    .filters
                    .get("match")
                    .is_some_and(|s| s == "zh")
                    .then(|| json!(search.needles().collect::<Vec<_>>()));
                let mut result = ranges.search(db, *search)?;
                if let Some(terms) = split {
                    result["terms"] = terms;
                }
                Ok(result)
            }
            Self::Context(a) if db.remote => a.load(db, ranges),
            Self::Context(a) => db.transaction(|db| a.load(db, ranges)),
        }
    }
}

impl Anchor {
    fn load(self, db: Db<'_>, ranges: &EmptyRanges) -> Result<Value> {
        // Resolve tenant-local identity first. The client cannot supply or
        // broaden the source, and search text/level never hide neighbors.
        let ts = self.timestamp;
        let mut filters = Query::from([
            ("kind".into(), "application".into()),
            ("fromMs".into(), ts.to_string()),
            ("toMs".into(), ts.to_string()),
            ("limit".into(), self.limit.unwrap_or(10).to_string()),
        ]);
        let mut exact = Search::parse(filters.clone())?;
        exact.direct_context = self.kind == "application";
        exact.anchor = Some((self.kind.clone(), self.event_id.clone()));
        let mut found = ranges.search(db, exact)?;
        // Legacy event IDs are only unique within a trace/span pair. Never
        // pick an arbitrary instance when two pairs reuse the same ID and time.
        if found["hasMore"] == true || found["logs"].as_array().is_some_and(|v| v.len() > 1) {
            return Ok(json!({"logs":[],"anchorIndex":null}));
        }
        let Some(center) = found["logs"].as_array_mut().and_then(Vec::pop) else {
            return Ok(json!({"logs":[],"anchorIndex":null}));
        };
        for key in ["service", "instance"] {
            let Some(value) = center[key].as_str() else {
                return Ok(json!({"logs":[],"anchorIndex":null}));
            };
            filters.insert(key.into(), value.to_owned());
        }
        let key = Cursor(
            ts,
            center["traceId"].as_str().context("trace")?.into(),
            center["spanId"].as_str().context("span")?.into(),
            self.kind,
            self.event_id,
        );
        let start = (ts - 300_000).max(0);
        let end = (ts + 300_000).min(253402300799999);
        // Only legacy errors require the span table to resolve their instance.
        // Test presence once inside the same snapshot as both neighbor reads.
        let direct = db.strings(
            "SELECT 'legacy' FROM application_errors WHERE timestamp_ms BETWEEN ? AND ? LIMIT 1",
            &[int(start), int(end)],
        )?.is_empty();
        let neighbors = |ascending: bool| -> Result<Value> {
            let mut q = Search::parse(filters.clone())?;
            q.cursor = Some(key.clone());
            q.ascending = ascending;
            q.direct_context = direct;
            if ascending {
                q.end = end;
            } else {
                q.start = start;
                q.app_start = start;
            }
            ranges.search(db, q)
        };
        let mut before = neighbors(false)?;
        let mut after = neighbors(true)?;
        let mut logs = std::mem::take(before["logs"].as_array_mut().context("missing before")?);
        logs.reverse();
        let index = logs.len();
        logs.push(center);
        logs.append(after["logs"].as_array_mut().context("missing after")?);
        for row in &mut logs {
            let fields = row.as_object_mut().context("invalid context row")?;
            for key in [
                "spanService",
                "spanInstance",
                "link",
                "method",
                "path",
                "status",
            ] {
                fields.remove(key);
            }
        }
        Ok(
            json!({"logs":logs,"anchorIndex":index,"fromMs":start,"toMs":end,
          "hasEarlier":before["hasMore"],"hasLater":after["hasMore"]}),
        )
    }
}

pub fn filters(bytes: &[u8]) -> Result<Query> {
    let filters: std::collections::HashMap<String, Value> =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("expected JSON filters"))?;
    let mut q = Query::new();
    for (name, value) in filters {
        let value = match value {
            Value::String(text) => text,
            Value::Number(n) if matches!(name.as_str(), "limit" | "status" | "fromMs" | "toMs") => {
                n.to_string()
            }
            _ => anyhow::bail!("invalid log filter type"),
        };
        q.insert(name, value);
    }
    Ok(q)
}

impl Search {
    pub fn parse(mut q: Query) -> Result<Self> {
        q.retain(|_, v| !v.trim().is_empty());
        let (start, end) = crate::queries::time_window(&q)?;
        ensure!(
            start >= 0 && end <= 253402300799999 && end - start <= DAY,
            "invalid range (max 24h)"
        );
        let limit = crate::queries::number(&q, "limit")?.unwrap_or(50);
        ensure!((1..=100).contains(&limit), "limit must be 1..100");
        let cursor = q
            .remove("cursor")
            .map(|value| -> Result<Cursor> {
                let cur: Cursor = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(value)?)?;
                ensure!(
                    (start..=end).contains(&cur.0)
                        && ((cur.3 == "application" && cur.1.is_empty() && cur.2.is_empty())
                            || (ingest::hex_id(&cur.1, 32) && ingest::hex_id(&cur.2, 16)))
                        && matches!(cur.3.as_str(), "request" | "error" | "application")
                        && cur.4.len() <= 2100
                        && !cur.4.contains('\0'),
                    "invalid cursor"
                );
                Ok(cur)
            })
            .transpose()
            .map_err(|_| anyhow::anyhow!("invalid cursor"))?;
        let kind = q.remove("kind").unwrap_or_else(|| "all".into());
        ensure!(
            matches!(kind.as_str(), "all" | "request" | "error" | "application"),
            "invalid kind"
        );
        for (k, v) in &q {
            ensure!(
                v.len() <= 256 && !v.chars().any(char::is_control),
                "invalid filter"
            );
            match k.as_str() {
                "traceId" => ensure!(ingest::hex_id(v, 32), "invalid trace ID"),
                "spanId" => ensure!(ingest::hex_id(v, 16), "invalid span ID"),
                "status" => ensure!(
                    matches!(kind.as_str(), "all" | "request")
                        && matches!(v.parse::<u16>(), Ok(100..=599)),
                    "invalid status"
                ),
                "level" => ensure!(
                    v.split(',').count() <= 6
                        && v.split(',').all(|level| ingest::log_level(level)
                            && (kind != "error" || matches!(level, "ERROR" | "FATAL")))
                        && kind != "request"
                        && !q.contains_key("status"),
                    "invalid log level"
                ),
                "logger" => ensure!(
                    kind != "request" && !q.contains_key("status"),
                    "incompatible filters"
                ),
                "match" => ensure!(
                    matches!(v.as_str(), "terms" | "any" | "zh")
                        && q.get("q")
                            .is_some_and(|text| (1..=8).contains(&text.split_whitespace().count())),
                    "expected one to eight keywords"
                ),
                "q" | "exclude" | "service" | "instance" | "fromMs" | "toMs" | "limit" => {}
                _ => anyhow::bail!("unknown log filter"),
            }
        }
        if q.get("match").is_some_and(|v| v == "zh") {
            let terms = crate::log_terms::segment(&q["q"]);
            ensure!(
                (1..=8).contains(&terms.len()),
                "expected one to eight tokens"
            );
            q.insert("q".into(), terms.join(" "));
        }
        Ok(Self {
            archive: Arc::default(),
            ascending: false,
            direct_context: false,
            skip_legacy: false,
            anchor: None,
            app_start: start,
            minutes: None,
            start,
            end,
            limit: limit as usize,
            cursor,
            kind,
            filters: q,
        })
    }

    fn fingerprint(&self) -> Result<[u8; 32]> {
        let mut terms: Vec<_> = self
            .filters
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "fromMs" | "toMs" | "limit"))
            .collect();
        terms.sort_unstable();
        let fingerprint: [u8; 32] =
            Sha256::digest(serde_json::to_vec(&(&self.kind, terms))?).into();
        Ok(fingerprint)
    }

    fn prune(&mut self, hours: &mut crate::log_hints::Hours) {
        if let Some(q) = self.filters.get("q")
            && self.kind != "request"
        {
            let any = self.any_term();
            let bounds = self
                .needles()
                .map(|term| hours.lower_bound(self.start, self.end, term));
            self.app_start = if any { bounds.min() } else { bounds.max() }.unwrap_or(self.start);
            self.minutes = hours.windows(self.app_start, self.end, q, any);
        }
    }
    fn includes_legacy_errors(&self) -> bool {
        !self.skip_legacy
            && self
                .filters
                .get("level")
                .is_none_or(|v| v.split(',').any(|level| level == "ERROR"))
    }
    fn any_term(&self) -> bool {
        self.filters.get("match").is_some_and(|v| v == "any")
    }
    fn needles(&self) -> impl Iterator<Item = &str> {
        let terms = self.filters.contains_key("match");
        self.filters.get("q").into_iter().flat_map(move |q| {
            q.split(move |c: char| terms && c.is_whitespace())
                .filter(|part| !part.is_empty())
        })
    }

    fn order(&self) -> &'static str {
        if self.ascending {
            "timestamp_ms,trace_id,span_id,source,seq"
        } else {
            ORDER
        }
    }

    fn branch(&self, source: &str, cold: Option<&str>, params: &mut Vec<D>) -> String {
        let order = self.order();
        let archived = cold.is_some();
        let (table, columns) = match source {
            "application" => (
                cold.unwrap_or("application_logs"),
                "'application' AS source,event_id AS seq,logger,message,NULL AS method,NULL AS path,NULL AS status,level,service AS origin,instance AS host",
            ),
            "error" => (
                "application_errors",
                "'error' AS source,event_id AS seq,logger,message,NULL AS method,NULL AS path,NULL AS status,'ERROR' AS level,NULL AS origin,NULL AS host",
            ),
            "request" => (
                "request_logs",
                "'request' AS source,method||' '||status||' '||path AS seq,NULL AS logger,NULL AS message,method,path,status,NULL AS level,NULL AS origin,NULL AS host",
            ),
            _ => unreachable!(),
        };
        let mut sql = format!(
            "SELECT timestamp_ms,trace_id,span_id,{columns},{archived} AS archived FROM {table} l WHERE timestamp_ms BETWEEN ? AND ?"
        );
        params.extend([
            int(if source == "application" {
                self.start.max(self.app_start)
            } else {
                self.start
            }),
            int(self.end),
        ]);
        if source == "application"
            && let Some(minutes) = &self.minutes
        {
            let windows: Vec<_> = minutes
                .iter()
                .filter(|(a, b)| *b >= self.start && *a <= self.end)
                .map(|(a, b)| format!("timestamp_ms BETWEEN {a} AND {b}"))
                .collect();
            if windows.is_empty() {
                sql.push_str(" AND false");
            } else {
                // Also expose simple min/max predicates to storage zonemaps.
                // DuckDB may otherwise apply disjoint ORs after reading all rows.
                let lo = minutes.iter().find(|(_, b)| *b >= self.start).unwrap().0;
                let hi = minutes.iter().rfind(|(a, _)| *a <= self.end).unwrap().1;
                sql.push_str(&format!(" AND timestamp_ms BETWEEN {lo} AND {hi}"));
                sql.push_str(&format!(" AND ({})", windows.join(" OR ")));
            }
        }
        if let Some((kind, id)) = &self.anchor {
            if kind == source {
                sql.push_str(" AND event_id=?");
                params.push(text(id));
            } else {
                sql.push_str(" AND false");
            }
        }
        for (key, column) in [("traceId", "trace_id"), ("spanId", "span_id")] {
            if let Some(v) = self.filters.get(key) {
                sql.push_str(&format!(" AND {column}=?"));
                params.push(text(v));
            }
        }
        if let Some(status) = self.filters.get("status") {
            sql.push_str(" AND status=?");
            params.push(int(status.parse().expect("validated status")));
        }
        if let Some(logger) = self.filters.get("logger") {
            sql.push_str(" AND logger=?");
            params.push(text(logger));
        }
        let conditions: Vec<_> = self
            .needles()
            .map(|q| {
                params.push(text(q));
                if source != "request" && crate::log_hints::literal(q) {
                    "contains(message,?)"
                } else if source != "request" {
                    "contains(lower(message),lower(?))"
                } else {
                    "contains(lower(path),lower(?))"
                }
            })
            .collect();
        if !conditions.is_empty() {
            sql.push_str(&format!(
                " AND ({})",
                conditions.join(if self.any_term() { " OR " } else { " AND " })
            ));
        }
        // Apply exclusions on redacted text only. Legacy raw credentials
        // must not change the result of a negative search.
        if source == "request"
            && let Some(v) = self.filters.get("exclude")
        {
            sql.push_str(" AND NOT contains(lower(path),lower(?))");
            params.push(text(v));
        }
        if source == "application" {
            if self.kind == "error" {
                sql.push_str(" AND level IN ('ERROR','FATAL')");
            }
            if let Some(levels) = self.filters.get("level") {
                let marks: Vec<_> = levels
                    .split(',')
                    .map(|v| {
                        params.push(text(v));
                        "?"
                    })
                    .collect();
                sql.push_str(&format!(" AND level IN ({})", marks.join(",")));
            }
            for key in ["service", "instance"] {
                if let Some(v) = self.filters.get(key) {
                    sql.push_str(&format!(" AND {key}=?"));
                    params.push(text(v));
                }
            }
        } else if self.filters.contains_key("service") || self.filters.contains_key("instance") {
            sql.push_str(" AND EXISTS (SELECT 1 FROM spans s WHERE s.trace_id=l.trace_id AND s.span_id=l.span_id");
            for key in ["service", "instance"] {
                if let Some(value) = self.filters.get(key) {
                    sql.push_str(&format!(" AND s.{key}=?"));
                    params.push(text(value));
                }
            }
            sql.push(')');
        }
        if let Some(Cursor(ts, tid, sid, source, seq)) = &self.cursor {
            let op = if self.ascending { ">" } else { "<" };
            sql = format!(
                "SELECT * FROM ({sql}) WHERE (timestamp_ms,trace_id,span_id,source,seq){op}(?,?,?,?,?)"
            );
            params.extend([int(*ts), text(tid), text(sid), text(source), text(seq)]);
        }
        format!("({sql} ORDER BY {order} LIMIT {})", self.limit + 1)
    }

    fn candidates(&self, db: Db<'_>) -> Result<Vec<Value>> {
        let mut params = Vec::new();
        let mut parts = Vec::new();
        if self.kind != "request" && !self.filters.contains_key("status") {
            let hot = self.branch("application", None, &mut params);
            if let Some(scan) = self.archive.scan_minutes(
                self.start.max(self.app_start),
                self.end,
                self.minutes.as_deref(),
            ) {
                // Both sides are individually unique. Rank at most 2*(limit+1)
                // immutable events, even when the archive fully overlaps hot data.
                let cold = self.branch("application", Some(&scan), &mut params);
                parts.push(format!("(SELECT * FROM ({hot} UNION ALL {cold}) QUALIFY row_number() OVER (PARTITION BY seq ORDER BY archived)=1)"));
            } else {
                parts.push(hot);
            }
            if self.direct_context {
                let sql = format!("SELECT to_json(struct_pack(timestamp:=timestamp_ms,
                    traceId:=trace_id,spanId:=span_id,kind:=source,archived:=archived,seq:=seq,
                    logger:=logger,message:=message,level:=level,service:=origin,instance:=host))::VARCHAR
                    FROM {} ORDER BY {} LIMIT {}", parts[0],self.order(), self.limit+1);
                return db.json(&sql, &params);
            }
            if self.includes_legacy_errors() {
                parts.push(self.branch("error", None, &mut params));
            }
        }
        if matches!(self.kind.as_str(), "all" | "request")
            && !self.filters.contains_key("logger")
            && !self.filters.contains_key("level")
        {
            parts.push(self.branch("request", None, &mut params));
        }
        let order = self.order();
        // Filter on the indexed trace ID alone first. A two-column semi
        // join causes a full spans scan on DuckDB. The final join still
        // verifies both IDs and rejects ambiguous associations.
        // Resolve identity only for this page. A late or ambiguous Span must not
        // discard a log or silently send the user to an arbitrary service.
        let sql = format!(
            r#"WITH page AS MATERIALIZED (
              SELECT * FROM ({}) ORDER BY {order} LIMIT {}
            ), targets AS (
              SELECT trace_id, span_id, count(*) n, min(service) svc, min(instance) inst
              FROM spans WHERE trace_id IN (SELECT DISTINCT trace_id FROM page WHERE trace_id<>'')
              GROUP BY trace_id,span_id
            )
            SELECT to_json(struct_pack(timestamp:=timestamp_ms,traceId:=trace_id,spanId:=span_id,
                kind:=source,archived:=archived,seq:=seq,logger:=logger,message:=message,method:=method,path:=path,status:=status,
                level:=level, service:=coalesce(origin,if(n=1,svc,NULL)),instance:=coalesce(host,if(n=1,inst,NULL)),
                spanService:=if(n=1,svc,NULL),spanInstance:=if(n=1,inst,NULL),
                link:=CASE WHEN trace_id='' THEN 'unlinked' WHEN n=1 THEN 'matched' WHEN n>1 THEN 'ambiguous' ELSE 'missing' END))::VARCHAR
            FROM page LEFT JOIN targets USING(trace_id,span_id) ORDER BY {order}"#,
            parts.join(" UNION ALL "),
            self.limit + 1
        );
        db.json(&sql, &params)
    }

    pub fn load(mut self, db: Db<'_>) -> Result<Value> {
        // The summary proves the application branch is empty. Do not plan
        // a join with spans when no legacy or request branch can contribute.
        if self.kind == "application"
            && !self.includes_legacy_errors()
            && (self.app_start > self.end || self.minutes.as_ref().is_some_and(Vec::is_empty))
        {
            return Ok(json!({"logs":[],"hasMore":false,"nextCursor":null,
                "fromMs":self.start,"toMs":self.end}));
        }
        let started = Instant::now();
        let mut logs = Vec::new();
        // Ordered inserts let DuckDB skip row groups via timestamp min/max.
        // Try only the newest slice first. Sparse results fall back to a
        // single disjoint scan instead of a query per minute.
        let (start, end) = (self.start, self.end);
        if !self.ascending {
            self.end = self.cursor.as_ref().map_or(end, |c| c.0);
        }
        if !db.remote && self.end - start > 60_000 {
            if self.ascending {
                self.end = start + 60_000 - 1;
            } else {
                self.start = self.end - 60_000 + 1;
            }
        }
        let exclude = self.filters.get("exclude").map(|s| s.to_lowercase());
        let needles: Vec<_> = self.needles().map(str::to_lowercase).collect();
        let scoped = self.filters.contains_key("service") || self.filters.contains_key("instance");
        let mut next = None;
        'pages: loop {
            ensure!(
                started.elapsed() < Duration::from_secs(10),
                "log search timed out"
            );
            let rows = self.candidates(db)?;
            let full = rows.len() > self.limit;
            for mut row in rows {
                let seq = row
                    .as_object_mut()
                    .context("invalid log row")?
                    .remove("seq")
                    .context("missing log key")?;
                let key = Cursor(
                    row["timestamp"].as_i64().context("missing timestamp")?,
                    row["traceId"].as_str().context("missing trace")?.into(),
                    row["spanId"].as_str().context("missing span")?.into(),
                    row["kind"].as_str().context("missing kind")?.into(),
                    seq.as_str().context("missing log key")?.into(),
                );
                if row["kind"] != "request" {
                    row["eventId"] = seq;
                    // Older databases can contain pre-redaction messages. SQL only
                    // narrows candidates. Never return a hit or cursor for hidden text.
                    let msg =
                        redaction::message(row["message"].as_str().context("missing message")?);
                    let logger =
                        redaction::logger(row["logger"].as_str().context("missing logger")?);
                    row["message"] = json!(msg);
                    row["logger"] = json!(logger);
                    let lowered =
                        (!needles.is_empty() || exclude.is_some()).then(|| msg.to_lowercase());
                    if lowered.is_some_and(|text| {
                        let matches = if self.any_term() {
                            needles.iter().any(|q| text.contains(q))
                        } else {
                            needles.iter().all(|q| text.contains(q))
                        };
                        !matches || exclude.as_ref().is_some_and(|q| text.contains(q))
                    }) || self.filters.get("logger").is_some_and(|v| v != &logger)
                    {
                        self.cursor = Some(key);
                        continue;
                    }
                }
                if scoped && row["kind"] != "application" && row["link"] != "matched" {
                    self.cursor = Some(key);
                    continue;
                }
                if logs.len() == self.limit {
                    break 'pages;
                }
                logs.push(row);
                self.cursor = Some(key);
                if logs.len() == self.limit {
                    next = Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&self.cursor)?));
                }
            }
            if !full {
                if self.ascending && self.end < end {
                    self.start = self.end + 1;
                    self.end = end;
                    self.cursor = None;
                    continue;
                }
                if !self.ascending && self.start > start {
                    self.end = self.start - 1;
                    self.start = start;
                    self.cursor = None;
                    continue;
                }
                next = None;
                break;
            }
        }
        Ok(
            json!({"logs":logs,"hasMore":next.is_some(),"nextCursor":next,"fromMs":start,"toMs":end}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(extra: &[(&str, &str)]) -> Result<Search> {
        let mut q = Query::from([
            ("fromMs".into(), "1".into()),
            ("toMs".into(), "3000".into()),
        ]);
        for (k, v) in extra {
            q.insert(k.to_string(), v.to_string());
        }
        Search::parse(q)
    }

    #[test]
    fn rolling_high_water_respects_levels_and_late_or_future_events() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_logs SELECT sha256(i::VARCHAR),i,'WARN','svc','a','w','订单','','' FROM range(10,14) t(i)")?;
        let ranges = EmptyRanges::default();
        ranges.set_budget(65536);
        ranges.initialize_bounds(db)?;
        let check = |from: &str, end: &str| -> Result<()> {
            let args = [
                ("kind", "application"),
                ("level", "ERROR,WARN"),
                ("fromMs", from),
                ("toMs", end),
                ("limit", "2"),
            ];
            assert_eq!(ranges.search(db, query(&args)?)?, query(&args)?.load(db)?);
            Ok(())
        };
        let append = |ts: i64, level: &str, id: &str| -> Result<()> {
            db.conn.execute(
                "INSERT INTO application_logs VALUES(sha256(?),?,?,'svc','a','w','订单','','')",
                duckdb::params![id, ts, level],
            )?;
            ranges.committed(std::iter::once((
                Kind::ApplicationLogs,
                &json!({"timestamp":ts,"level":level,"message":"订单"}),
            )));
            Ok(())
        };
        check("1", "11")?;
        check("2", "13")?; // 12,13 were already present, never extend that first result.
        assert_eq!(ranges.status()["pageCache"]["hits"], 0);
        append(15, "INFO", "unrelated")?;
        check("3", "16")?;
        assert_eq!(ranges.status()["pageCache"]["rollingHits"], 1);
        append(21, "WARN", "future")?;
        check("4", "20")?;
        assert_eq!(ranges.status()["pageCache"]["rollingHits"], 2);
        check("4", "21")?;
        append(21, "ERROR", "tie")?;
        check("5", "24")?;
        append(20, "ERROR", "late")?;
        check("5", "20")?;
        check("22", "26")?;
        Ok(())
    }

    #[test]
    fn hot_boundary_and_negative_range_invalidation() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec(
            "INSERT INTO request_logs SELECT repeat('a',32), repeat('b',16), t,'GET','/x',500
            FROM (VALUES (1),(40000),(40001),(100000)) timestamps(t)",
        )?;
        let first = query(&[("toMs", "100000"), ("limit", "2")])?.load(db)?;
        assert_eq!(first["logs"][1]["timestamp"], 40001);
        assert_eq!(first["fromMs"], 1);
        let second = query(&[
            ("toMs", "100000"),
            ("limit", "2"),
            ("cursor", first["nextCursor"].as_str().unwrap()),
        ])?
        .load(db)?;
        assert_eq!(second["logs"][0]["timestamp"], 40000);
        assert_eq!(second["logs"][1]["timestamp"], 1);
        assert_eq!(second["hasMore"], false);
        let ranges = EmptyRanges::default();
        let find = |end: &str| ranges.search(db, query(&[("q", "/late"), ("toMs", end)])?);
        assert_eq!(find("100000")?["logs"], json!([]));
        ranges.invalidate_from(100001);
        assert_eq!(find("99999")?["toMs"], 99999);
        assert_eq!(ranges.status()["hits"], 1);
        assert_eq!(
            ranges.search(db, query(&[("q", "/x")])?)?["logs"][0]["timestamp"],
            1
        );
        db.exec("INSERT INTO request_logs VALUES (repeat('a',32),repeat('b',16),40000,'GET','/late',200)")?;
        ranges.invalidate_from(40000);
        assert_eq!(find("100000")?["logs"][0]["path"], "/late");
        Ok(())
    }

    #[test]
    fn negative_fast_path_follows_late_writes_and_legacy_arrivals() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_logs VALUES (sha256('x'),900,'INFO','svc','a','w','订单成功','','')")?;
        let ranges = EmptyRanges::default();
        ranges.initialize_bounds(db)?;
        let lookup = |text: &str| -> Result<Lookup> {
            Ok(Lookup::Page(Box::new(query(&[
                ("kind", "application"),
                ("q", text),
            ])?)))
        };
        let missing = lookup("订单失败")?;
        assert!(missing.cached_page(&ranges)?.is_none());
        ranges.warm(db, 1)?;
        let body = missing.cached_page(&ranges)?.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?,
            lookup("订单失败")?.run(db, &ranges)?
        );
        assert!(lookup("成功")?.cached_page(&ranges)?.is_none());
        ranges.committed(std::iter::once((
            Kind::ApplicationLogs,
            &json!({"timestamp":100,"level":"INFO","message":"订单失败"}),
        )));
        assert!(missing.cached_page(&ranges)?.is_none());
        assert_eq!(ranges.status()["pageCache"]["directEmpty"], 1);
        ranges.legacy_arriving();
        assert!(lookup("未知用户")?.cached_page(&ranges)?.is_none());
        Ok(())
    }

    #[test]
    fn chinese_terms_intersect_across_indexed_and_live_ranges() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_logs SELECT sha256(i::VARCHAR),i*60000,'INFO','svc','a','worker',CASE WHEN i=2 THEN '订单处理失败 ABC' ELSE '订单成功' END,'','' FROM range(1,4) t(i)")?;
        let ranges = EmptyRanges::default();
        ranges.warm(db, 1)?;
        let find = |q: &str| {
            ranges.search(
                db,
                query(&[
                    ("kind", "application"),
                    ("match", "terms"),
                    ("q", q),
                    ("toMs", "300000"),
                ])?,
            )
        };
        assert_eq!(find("失败  订单 abc")?["logs"].as_array().unwrap().len(), 1);
        assert_eq!(find("订单 成功")?["logs"].as_array().unwrap().len(), 2);
        assert_eq!(find("成功 失败")?["logs"], json!([]));
        assert_eq!(
            query(&[("q", "订单 失败"), ("toMs", "300000")])?.load(db)?["logs"],
            json!([])
        );
        assert!(find("1 2 3 4 5 6 7 8 9").is_err());
        ranges.invalidate_from(60000);
        db.exec("INSERT INTO application_logs VALUES (sha256('new'),60000,'INFO','svc','a','w','失败重试成功','','')")?;
        assert_eq!(find("成功 失败")?["logs"].as_array().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn scoped_legacy_misses_and_overflow_are_conservative() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_errors VALUES (repeat('a',32),repeat('b',16),repeat('c',64),1000,'orders','failed')")?;
        let ranges = EmptyRanges::default();
        ranges.set_budget(65536);
        let find = || {
            ranges.search(
                db,
                query(&[
                    ("kind", "application"),
                    ("service", "shop"),
                    ("q", "failed"),
                ])?,
            )
        };
        assert_eq!(find()?["logs"], json!([]));
        db.exec("INSERT INTO spans VALUES (repeat('a',32),'shop','a','r',repeat('b',16),NULL,'ENTRY','http','request',1000000,5,true,'{}')")?;
        ranges.spans_changed(std::iter::once("a".repeat(32).as_str()));
        assert_eq!(find()?["logs"][0]["link"], "matched");
        ranges.spans_changed(std::iter::repeat_n("unrelated", MAX_CHANGES + 1));
        assert_eq!(ranges.status()["pageCache"]["entries"], 0);
        assert_eq!(ranges.status()["pageCache"]["spanOverflows"], 1);
        Ok(())
    }
    #[test]
    fn queued_windows_stop_before_future_rows_and_forget_late_gaps() {
        let ranges = EmptyRanges::default();
        ranges.0.lock().unwrap().newest = Some([10; 6]);
        let add = |ts, level| {
            ranges.committed(std::iter::once((
                Kind::ApplicationLogs,
                &json!({"timestamp":ts,"level":level,"message":"test"}),
            )));
        };
        let limit = |end| ranges.0.lock().unwrap().coverage(u8::MAX, end);
        add(100, "INFO");
        add(200, "INFO");
        add(80, "ERROR");
        assert_eq!(limit(9), 9);
        assert_eq!(limit(10), 79);
        assert_eq!(limit(80), 99);
        assert_eq!(limit(100), 199);
        assert_eq!(limit(200), i64::MAX);
        add(130, "INFO");
        assert_eq!(limit(120), 120);
        for i in 1..=20 {
            add(200 + i * 10, "INFO");
        }
        assert_eq!(limit(201), 201);
        assert_eq!(limit(391), 399);
        ranges.publish(Archive::default(), None);
        assert_eq!(limit(391), 391);
    }

    #[test]
    fn page_cache_recuts_intervals_and_invalidates_late_writes() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_logs SELECT sha256(i::VARCHAR),i,'INFO','svc','a','worker','订单处理失败 token=secretvalue','','' FROM range(1,10) t(i)")?;
        let ranges = EmptyRanges::default();
        ranges.set_budget(65536);
        let make = |end: &str, level: &str| {
            query(&[
                ("kind", "application"),
                ("q", "订单失败"),
                ("match", "zh"),
                ("exclude", "secretvalue"),
                ("level", level),
                ("toMs", end),
                ("limit", "3"),
            ])
        };
        let both = "WARN,INFO";
        let first = ranges.search(db, make("10", both)?)?;
        assert_eq!(first["logs"][0]["timestamp"], 9);
        let cached = |end| Lookup::Page(Box::new(make(end, both)?)).cached_page(&ranges);
        // First six rows cover timestamps 9..4. Movement through 3
        // leaves the cached prefix intact even though the query starts at 0.
        ranges.publish(Archive::default(), Some(4));
        ranges.moved_through(4);
        assert!(cached("8")?.is_none()); // top row falls outside the window
        let direct: Value = serde_json::from_slice(&cached("9")?.unwrap())?;
        let mut expected = first.clone();
        expected["toMs"] = json!(9);
        expected["terms"] = json!(["订单", "失败"]);
        assert_eq!(direct, expected);
        assert!(!direct.to_string().contains("secretvalue"));
        assert_eq!(ranges.status()["pageCache"]["directHits"], 1);
        let next = ranges.search(db, make("8", both)?)?;
        assert_eq!(next, make("8", both)?.load(db)?);
        assert_eq!(ranges.status()["pageCache"]["hits"], 2);
        assert_eq!(
            ranges.search(db, make("6", both)?)?,
            make("6", both)?.load(db)?
        );
        assert_eq!(ranges.status()["pageCache"]["hits"], 2);
        ranges.moved_through(5);
        assert!(cached("9")?.is_none());
        ranges.search(db, make("10", both)?)?;
        ranges.publish(Archive::default(), None);
        assert!(cached("9")?.is_none());
        ranges.search(db, make("10", both)?)?;
        assert_eq!(ranges.search(db, make("10", "WARN")?)?["logs"], json!([]));
        ranges.committed(std::iter::once((
            Kind::ApplicationErrors,
            &json!({"timestamp":11}),
        )));
        assert_ne!(ranges.status()["pageCache"]["entries"], 0);
        ranges.committed(std::iter::once((
            Kind::ApplicationErrors,
            &json!({"timestamp":3}),
        )));
        assert_eq!(ranges.status()["pageCache"]["entries"], 0);
        assert_eq!(ranges.status()["entries"], 0);
        assert!(cached("9")?.is_none());
        assert!(make("9", "WARN,INVALID").is_err());
        Ok(())
    }
    #[test]
    fn standalone_messages_keep_their_origin_and_cursor() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_logs SELECT sha256(i::VARCHAR),1000,'INFO','cron','worker','Jobs','ordinary run','', '' FROM range(3) t(i)")?;
        let args = [
            ("kind", "application"),
            ("q", "ordinary"),
            ("level", "INFO"),
            ("service", "cron"),
            ("limit", "2"),
        ];
        let page = query(&args)?.load(db)?;
        assert_eq!(page["logs"][0]["link"], "unlinked");
        assert_eq!(page["logs"][0]["instance"], "worker");
        let mut next = args.to_vec();
        next.push(("cursor", page["nextCursor"].as_str().unwrap()));
        assert_eq!(query(&next)?.load(db)?["logs"].as_array().unwrap().len(), 1);
        for filter in [
            ("level", "WARN"),
            ("kind", "error"),
            ("service", "other"),
            ("kind", "request"),
        ] {
            assert_eq!(query(&[filter])?.load(db)?["logs"], json!([]));
        }
        Ok(())
    }

    #[test]
    fn validates_ranges_and_incompatible_log_filters() {
        for field in [
            ("limit", "101"),
            ("status", "99"),
            ("cursor", "bad"),
            ("traceId", "123"),
            ("toMs", "86400002"),
            ("unknown", "x"),
            ("q", &"a".repeat(257)),
        ] {
            assert!(query(&[field]).is_err());
        }
        assert!(query(&[("logger", "demo"), ("kind", "request")]).is_err());
        assert!(query(&[("status", "500"), ("kind", "error")]).is_err());
    }

    #[test]
    fn same_millisecond_logs_are_scoped_scrubbed_and_pageable() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO request_logs SELECT repeat('a',32),repeat('b',16),1000,'GET','/orders/'||i,500 FROM range(2) s(i);
            INSERT INTO application_errors SELECT repeat('a',32),repeat('b',16),repeat(i::VARCHAR,64),1000,'demo','Order failed token=hidden_123' FROM range(2) s(i)")?;
        let logs = |args: &[(&str, &str)]| query(args)?.load(db);
        let result = logs(&[("q", "ORDER FAILED")])?;
        assert_eq!(result["logs"].as_array().unwrap().len(), 2);
        assert_eq!(result["logs"][0]["link"], "missing");
        assert!(!result.to_string().contains("hidden_123"));
        assert_eq!(
            logs(&[("q", "hidden_123"), ("limit", "1")])?["logs"],
            json!([])
        );
        db.exec("INSERT INTO spans VALUES (repeat('a',32),'orders','one','r',repeat('b',16),NULL,'ENTRY','http-server','/orders',1000000,30,true,'{}')")?;
        let all = logs(&[("service", "orders"), ("instance", "one")])?;
        assert_eq!(all["logs"].as_array().unwrap().len(), 4);
        assert_eq!(all["logs"][0]["service"], "orders");
        assert_eq!(logs(&[("logger", "demo")])?["logs"][0]["kind"], "error");
        assert_eq!(
            logs(&[("status", "500"), ("q", "/orders/1")])?["logs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let mut rows = Vec::new();
        let mut cursor = String::new();
        loop {
            let page = logs(&[("limit", "1"), ("cursor", &cursor)])?;
            rows.push(page["logs"][0].clone());
            assert!(rows.len() <= 4);
            if page["hasMore"] == false {
                break;
            }
            cursor = page["nextCursor"].as_str().unwrap().to_string();
        }
        assert_eq!(json!(rows), all["logs"]);
        db.exec("INSERT INTO spans SELECT trace_id,'other',instance,root_span_id,span_id,parent_id,kind,component,name,start_micros,duration_micros,error,tags_json FROM spans")?;
        assert_eq!(logs(&[])?["logs"][0]["link"], "ambiguous");
        assert_eq!(
            logs(&[("service", "orders"), ("limit", "1")])?["logs"],
            json!([])
        );
        Ok(())
    }
    #[test]
    fn context_scopes_legacy_errors_and_crosses_both_minute_slices() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO application_errors VALUES(repeat('a',32),repeat('b',16),repeat('c',64),310000,'demo','failed');
          INSERT INTO application_logs SELECT sha256(t::VARCHAR),t,'INFO','orders','one','demo','ok','','' FROM (VALUES (9999),(10000),(249999),(370001),(610000),(610001)) times(t)")?;
        let ranges = EmptyRanges::default();
        let anchor = json!({"kind":"error","eventId":"c".repeat(64),"timestamp":310000});
        let fetch = || Lookup::context(&serde_json::to_vec(&anchor)?)?.run(db, &ranges);
        assert_eq!(fetch()?["logs"], json!([]));
        db.exec("INSERT INTO spans VALUES (repeat('a',32),'orders','one','r',repeat('b',16),NULL,'ENTRY','http-server','/orders',1000000,30,true,'{}')")?;
        let result = fetch()?;
        assert_eq!(result["anchorIndex"], 2);
        db.exec("INSERT INTO application_errors VALUES(repeat('d',32),repeat('e',16),repeat('c',64),310000,'demo','unrelated')")?;
        assert_eq!(fetch()?["logs"], json!([]));
        db.exec("DELETE FROM application_errors WHERE trace_id=repeat('d',32)")?;
        assert_eq!(
            result["logs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["timestamp"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [10000, 249999, 310000, 370001, 610000]
        );
        db.exec("INSERT INTO spans SELECT trace_id,'other',instance,root_span_id,span_id,parent_id,kind,component,name,start_micros,duration_micros,error,tags_json FROM spans")?;
        assert_eq!(fetch()?["logs"], json!([]));
        Ok(())
    }
}
