//! Optional rolling summary of committed application messages. A missing bit
//! proves absence. A present bit never counts as a match.
use crate::db::Db;
use anyhow::{Context, Result};
use duckdb::arrow::array::{Int64Array, StringArray};
use std::{collections::HashMap, time::Instant};
const TERMS: usize = 8192;
// Two independent banks of hashed postings, allocated only after the
// exact dictionary fills. Each collision can add, never remove, minutes.
const SLOTS: usize = 4096;
fn slots((a, b): (u32, u32)) -> [usize; 2] {
    let mut x = ((a as u64) << 32) | b as u64;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^= x >> 31;
    [
        x as usize & (SLOTS - 1),
        SLOTS + ((x >> 32) as usize & (SLOTS - 1)),
    ]
}
const MINUTE: i64 = 60_000;

const HOUR: i64 = 3_600_000;
const WORDS: usize = 16384; // 128 KiB / UTC hour, up to 24 hours per tenant.

#[derive(Default)]
pub struct Hours {
    first: i64,
    through: i64,
    postings: HashMap<(u32, u32), Box<[u64]>>,
    overflow: Vec<u64>,
    pruned: u64,
    bits: Vec<Vec<u64>>,
    build_ms: u64,
    skipped: u64,
    incremental: u64,
    paused: bool,
}

fn grams(bytes: &[u8]) -> impl Iterator<Item = (usize, u64)> + '_ {
    bytes.windows(3).map(|s| {
        let v = u32::from_le_bytes([s[0], s[1], s[2], 0]);
        let index = (v.wrapping_mul(0x9e3779b1) >> 12) as usize;
        (index / 64, 1u64 << (index % 64))
    })
}

// Han ideographs are case invariant. For all other non-ASCII text
// let DuckDB handle its own case mapping without pruning.
pub(super) fn han(c: char) -> bool {
    matches!(c,'\u{3400}'..='\u{4dbf}'|'\u{4e00}'..='\u{9fff}'|'\u{20000}'..='\u{2fa1f}')
}

pub fn literal(q: &str) -> bool {
    !q.is_ascii()
        && q.chars()
            .all(|c| han(c) || (c.is_ascii() && !c.is_ascii_alphabetic()))
}

// UTF-8 byte trigrams alone become common on Chinese prose. Add the
// ordered ideograph pairs in the same bounded bitmap, with no dictionary.
fn terms(s: &str) -> impl Iterator<Item = (u32, u32)> + '_ {
    let mut previous: Option<u32> = None;
    s.chars().filter_map(move |c| {
        let before = previous;
        previous = han(c).then_some(c as u32);
        Some((before?, previous?))
    })
}
fn pair_bit((a, b): (u32, u32)) -> (usize, u64) {
    let hash = a.wrapping_mul(0x9e3779b1) ^ b.wrapping_mul(0x85ebca6b);
    let index = (hash >> 12) as usize;
    (index / 64, 1u64 << (index % 64))
}

impl Hours {
    // Called before the writer starts. Never publish a partial scan.
    pub fn build(db: Db<'_>, hours: usize, archive: &crate::log_archive::Archive) -> Result<Self> {
        if hours == 0 || db.remote {
            return Ok(Self::default());
        }
        let started = Instant::now();
        let latest: Option<i64> =
            db.conn
                .query_row("SELECT max(timestamp_ms) FROM application_logs", [], |r| {
                    r.get(0)
                })?;
        let last = archive.last_hour().map(|h| (h + 1) * HOUR - 1);
        let through = latest.max(last).unwrap_or(0);
        let first = (through / HOUR + 1 - hours as i64).max(0);
        let mut index = Self {
            first,
            through,
            bits: vec![vec![0; WORDS]; hours],
            ..Self::default()
        };
        let mut sql =
            "SELECT timestamp_ms,lower(message) FROM application_logs WHERE timestamp_ms>=?"
                .to_owned();
        if let Some(scan) = archive.scan(first * HOUR, through) {
            sql.push_str(&format!(" UNION ALL SELECT timestamp_ms,lower(message) FROM {scan} WHERE timestamp_ms BETWEEN {} AND {through}",first * HOUR));
        }
        let mut stmt = db.conn.prepare(&sql)?;
        for batch in stmt.stream_arrow([first * HOUR])? {
            let batch = batch?;
            let ts = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .context("expected timestamp")?;
            let messages = batch
                .column(1)
                .as_any()
                .downcast_ref::<StringArray>()
                .context("expected messages")?;
            for i in 0..batch.num_rows() {
                index.record(ts.value(i), messages.value(i));
            }
        }
        index.build_ms = started.elapsed().as_millis() as u64;
        Ok(index)
    }

    fn record(&mut self, ts: i64, message: &str) {
        let hours = self.bits.len();
        let bucket = (ts / HOUR - self.first) as usize;
        let mask = &mut self.bits[bucket];
        for (word, bit) in grams(message.as_bytes()) {
            mask[word] |= bit;
        }
        if message.is_ascii() {
            return;
        }
        let minute = (ts % HOUR) / MINUTE;
        for term in terms(message) {
            let (word, bit) = pair_bit(term);
            mask[word] |= bit;
            // Never start tracking a key halfway through the coverage window.
            if self.postings.len() < TERMS {
                self.postings
                    .entry(term)
                    .or_insert_with(|| vec![0; hours].into_boxed_slice())[bucket] |= 1 << minute;
            } else if let Some(bitmap) = self.postings.get_mut(&term) {
                bitmap[bucket] |= 1 << minute;
            } else {
                if self.overflow.is_empty() {
                    self.overflow.resize(2 * SLOTS * hours, 0);
                }
                for slot in slots(term) {
                    self.overflow[slot * hours + bucket] |= 1 << minute;
                }
            }
        }
    }

    pub fn append(&mut self, ts: i64, message: &str) {
        let n = self.bits.len();
        if n == 0 || self.paused || ts / HOUR < self.first {
            return;
        }
        let first = (ts / HOUR + 1 - n as i64).max(0);
        if first > self.first {
            let shift = ((first - self.first) as usize).min(n);
            self.bits.rotate_left(shift);
            for hour in &mut self.bits[n - shift..] {
                hour.fill(0)
            }
            if shift == n {
                self.overflow = Vec::new();
                self.postings.clear()
            } else {
                for row in self
                    .postings
                    .values_mut()
                    .map(|r| r.as_mut())
                    .chain(self.overflow.chunks_exact_mut(n))
                {
                    row.rotate_left(shift);
                    row[n - shift..].fill(0);
                }
            }
            self.first = first;
        }
        self.record(ts, &message.to_ascii_lowercase());
        // SQL lower() can differ from Rust for non-ASCII case mappings.
        // Keep the Han postings but disable byte-level pruning for this bucket.
        if message.chars().any(|c| !c.is_ascii() && c.is_uppercase()) {
            self.bits[(ts / HOUR - self.first) as usize].fill(u64::MAX);
        }
        self.through = self.through.max(ts);
        self.incremental += 1;
    }
    pub fn status(&self) -> serde_json::Value {
        serde_json::json!({"hours":self.bits.len(),"bytes":self.bits.len()*WORDS*8,"throughMs":self.through,"buildMs":self.build_ms,"skippedHours":self.skipped,"hanTerms":self.postings.len(),
            "overflowBytes":self.overflow.len()*8,"postingBytes":(self.postings.len()*self.bits.len()+self.overflow.len())*8,"prunedMinutes":self.pruned,"incrementalRows":self.incremental,"paused":self.paused,"fromMs":self.first*HOUR})
    }
    // A term maps to minute positions, one 60-bit word per hour. Intersect
    // postings, retain the uncovered prefix/tail and always verify the text.
    #[cfg(test)]
    fn candidates(&mut self, start: i64, end: i64, q: &str) -> Option<Vec<(i64, i64)>> {
        self.windows(start, end, q, false)
    }
    pub fn windows(&mut self, start: i64, end: i64, q: &str, any: bool) -> Option<Vec<(i64, i64)>> {
        let lo = start.max(self.first * HOUR);
        let hi = end.min(self.through);
        if self.postings.is_empty() || lo > hi || !q.chars().all(|c| c.is_ascii() || han(c)) {
            return None;
        }
        let intersect = |text: &str| {
            let mut mask = None;
            let n = self.bits.len();
            let mut add = |list: &[u64]| {
                let bits = mask.get_or_insert_with(|| vec![u64::MAX; n]);
                for (v, b) in bits.iter_mut().zip(list) {
                    *v &= b;
                }
            };
            for term in terms(text) {
                if let Some(bits) = self.postings.get(&term) {
                    add(bits);
                } else if !self.overflow.is_empty() {
                    for slot in slots(term) {
                        add(&self.overflow[slot * n..(slot + 1) * n]);
                    }
                }
            }
            mask
        };
        // OR is safe only when every alternative has coverage. An unknown
        // term or an ASCII alternative must fall back to a full scan.
        let mask = if any {
            let mut union = vec![0u64; self.bits.len()];
            for word in q.split_whitespace() {
                for (v, b) in union.iter_mut().zip(intersect(word)?) {
                    *v |= b;
                }
            }
            union
        } else {
            intersect(q)?
        };
        let mut runs: Vec<(i64, i64)> = Vec::new();
        if start < lo {
            runs.push((start, lo - 1));
        }
        let mut skipped = 0;
        for m in lo / MINUTE..=hi / MINUTE {
            if mask[(m / 60 - self.first) as usize] & (1 << (m % 60)) == 0 {
                skipped += 1;
                continue;
            }
            let a = lo.max(m * MINUTE);
            let b = hi.min((m + 1) * MINUTE - 1);
            if let Some(last) = runs.last_mut()
                && last.1 + 1 == a
            {
                last.1 = b;
            } else {
                runs.push((a, b));
            }
            // Avoid an unbounded SQL expression on scattered hits.
            if runs.len() > 32 {
                return None;
            }
        }
        if skipped == 0 {
            return None;
        }
        if hi < end {
            runs.push((hi + 1, end));
        }
        self.pruned += skipped;
        Some(runs)
    }

    pub fn truncate(&mut self, timestamp: i64) {
        self.through = self.through.min(timestamp.saturating_sub(1));
        // A refreshed external manifest may introduce unindexed history.
        self.paused = true;
    }
    pub fn lower_bound(&mut self, start: i64, end: i64, q: &str) -> i64 {
        if self.bits.is_empty()
            || start / HOUR < self.first
            || q.len() < 3
            || !q.chars().all(|c| c.is_ascii() || han(c))
        {
            return start;
        }
        let q = q.to_ascii_lowercase();
        let mut from = start;
        while from <= end && from <= self.through {
            let hour = from / HOUR;
            let mask = &self.bits[(hour - self.first) as usize];
            if grams(q.as_bytes())
                .chain(terms(&q).map(pair_bit))
                .all(|(word, bit)| mask[word] & bit != 0)
            {
                break;
            }
            self.skipped += 1;
            from = ((hour + 1) * HOUR).min(self.through + 1);
        }
        from
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overflow_intersections_survive_rollover_and_late_writes() {
        let mut h = Hours {
            bits: vec![vec![0; WORDS]; 2],
            ..Hours::default()
        };
        for i in 0..TERMS {
            let ch = char::from_u32(0x4e00 + i as u32).unwrap();
            h.append(HOUR, &format!("甲{ch}"));
        }
        assert!(h.overflow.is_empty());
        h.append(HOUR + MINUTE, "超时");
        h.append(2 * HOUR, "失败");
        h.append(HOUR + 2 * MINUTE, "超时失败");
        assert_eq!(h.postings.len(), TERMS);
        assert_eq!(h.overflow.len(), 4 * SLOTS);
        assert_eq!(
            h.windows(HOUR, 2 * HOUR, "超时 失败", false),
            Some(vec![(HOUR + 2 * MINUTE, HOUR + 3 * MINUTE - 1)])
        );
        assert_eq!(
            h.windows(HOUR, 2 * HOUR, "超时 失败", true),
            Some(vec![
                (HOUR + MINUTE, HOUR + 3 * MINUTE - 1),
                (2 * HOUR, 2 * HOUR)
            ])
        );
        h.append(3 * HOUR, "订单");
        assert_eq!(
            h.windows(2 * HOUR, 3 * HOUR, "失败", false),
            Some(vec![(2 * HOUR, 2 * HOUR + MINUTE - 1)])
        );
        h.append(8 * HOUR, "订单");
        assert!(h.overflow.is_empty());
        assert_eq!(h.postings.len(), 1);
    }
    #[test]
    fn rolling_minutes_include_late_arrivals_and_forget_expired_hours() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec("CREATE TABLE application_logs(timestamp_ms BIGINT,message VARCHAR)")?;
        let mut h = Hours::build(db, 2, &Default::default())?;
        h.append(HOUR, "订单");
        h.append(2 * HOUR, "失败");
        h.append(HOUR + MINUTE, "失败订单");
        h.append(HOUR + MINUTE, "失败订单");
        assert_eq!(
            h.candidates(HOUR, 2 * HOUR, "订单 失败"),
            Some(vec![(HOUR + MINUTE, HOUR + 2 * MINUTE - 1)])
        );
        assert_eq!(
            h.windows(HOUR, 2 * HOUR, "订单 失败", true),
            Some(vec![(HOUR, HOUR + 2 * MINUTE - 1), (2 * HOUR, 2 * HOUR)])
        );
        assert_eq!(h.windows(HOUR, 2 * HOUR, "订单 ABC", true), None);
        h.append(3 * HOUR, "支付");
        assert_eq!(h.candidates(2 * HOUR, 3 * HOUR, "订单"), Some(vec![]));
        assert_eq!(
            h.candidates(2 * HOUR, 3 * HOUR, "失败"),
            Some(vec![(2 * HOUR, 2 * HOUR + MINUTE - 1)])
        );
        h.append(10 * HOUR, "订单");
        h.append(HOUR, "超时");
        assert_eq!(h.lower_bound(HOUR, 10 * HOUR, "超时"), HOUR);
        assert_eq!(h.lower_bound(9 * HOUR, 10 * HOUR, "订单"), 10 * HOUR);
        h.truncate(0);
        h.append(11 * HOUR, "失败");
        assert_eq!(h.candidates(9 * HOUR, 12 * HOUR, "订单"), None);
        Ok(())
    }
    #[test]
    fn coverage_stops_at_matches_and_late_writes() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec("CREATE TABLE application_logs AS SELECT * FROM (VALUES (1::BIGINT, 'Hello'),(3600005,'world订单支付订单')) x(timestamp_ms,message)")?;
        let mut h = Hours::build(db, 2, &Default::default())?;
        assert_eq!(h.lower_bound(0, 5000000, "HELLO"), 0);
        assert_eq!(h.lower_bound(0, 5000000, "World"), HOUR);
        assert_eq!(h.lower_bound(0, 5000000, "missing"), HOUR + 6);
        assert_eq!(h.lower_bound(0, 5000000, "订单"), HOUR);
        assert_eq!(h.lower_bound(0, 5000000, "D订单"), HOUR);
        assert_eq!(h.lower_bound(0, 5000000, "订单失败"), HOUR + 6);
        assert_eq!(h.lower_bound(0, 5000000, "É中文"), 0);
        assert!(literal("订单123"));
        assert!(!literal("订单ABC"));
        assert_eq!(
            h.candidates(0, 5_000_000, "订单"),
            Some(vec![(HOUR, HOUR + 5), (HOUR + 6, 5_000_000)])
        );
        assert_eq!(h.candidates(0, HOUR - 1, "支付"), Some(vec![]));
        assert_eq!(h.candidates(0, HOUR, "未知"), None);
        h.truncate(100);
        assert_eq!(h.candidates(0, HOUR, "订单"), Some(vec![(100, HOUR)]));
        assert_eq!(h.lower_bound(0, 5000000, "missing"), 100);
        Ok(())
    }
}
