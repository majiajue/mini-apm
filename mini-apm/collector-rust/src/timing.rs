//! Fixed-size, per-tenant diagnostics. No identifiers, payloads or unbounded samples.
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const SLOW_US: u64 = 1_000_000;

#[derive(Default)]
pub struct Timing(Mutex<Sample>);

#[derive(Clone, Copy, Default)]
struct Sample {
    count: u64,
    total_us: u64,
    last_us: u64,
    max_us: u64,
    max_at_ms: i64,
    slow: u64,
    stalls: u64,
    last_stall_ms: i64,
    last_slow_at_ms: i64,
}

impl Timing {
    pub fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = work();
        self.record(start.elapsed());
        result
    }

    pub fn record(&self, elapsed: Duration) {
        let us = elapsed.as_micros() as u64;
        let mut sample = self.0.lock().unwrap_or_else(|e| e.into_inner());
        sample.count += 1;
        sample.total_us = sample.total_us.saturating_add(us);
        sample.last_us = us;
        if sample.count == 1 || us > sample.max_us {
            sample.max_us = us;
            sample.max_at_ms = crate::now();
        }
        if us >= 20_000 {
            sample.stalls += 1;
            sample.last_stall_ms = crate::now();
        }
        if us >= SLOW_US {
            sample.slow += 1;
            sample.last_slow_at_ms = crate::now();
        }
    }

    pub fn recently_stalled(&self) -> bool {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.last_stall_ms > 0 && (0..120).contains(&(crate::now() - s.last_stall_ms))
    }

    pub fn status(&self) -> Value {
        let s = *self.0.lock().unwrap_or_else(|e| e.into_inner());
        json!({"count":s.count,"totalUs":s.total_us, "lastUs":s.last_us, "maxUs":s.max_us,
               "maxAtMs":s.max_at_ms,"over20ms":s.stalls,"lastStallMs":s.last_stall_ms, "slowCount":s.slow, "lastSlowAtMs":s.last_slow_at_ms})
    }
}

// Keep only timings, never IDs, query text or payloads. The light status
// path still reads just the aggregate counters.
const HISTORY: usize = 64;
#[derive(Default)]
pub struct WriteTiming {
    total: Timing,
    stalls: Mutex<std::collections::VecDeque<(i64, u64)>>,
}

impl WriteTiming {
    // Only the single telemetry writer records the commit timer.
    pub fn last_elapsed(&self) -> Duration {
        let sample = self.total.0.lock().unwrap_or_else(|e| e.into_inner());
        Duration::from_micros(sample.last_us)
    }

    pub fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = work();
        self.record(start.elapsed());
        result
    }
    fn record(&self, elapsed: Duration) {
        self.total.record(elapsed);
        if elapsed >= Duration::from_millis(20) {
            let mut recent = self.stalls.lock().unwrap_or_else(|e| e.into_inner());
            if recent.len() == HISTORY {
                recent.pop_front();
            }
            recent.push_back((crate::now(), elapsed.as_micros() as u64));
        }
    }
    fn history(&self) -> Vec<Value> {
        let entries = self
            .stalls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        entries
            .into_iter()
            .map(|(at, us)| json!({"endMs":at,"elapsedUs":us}))
            .collect()
    }
    fn status(&self) -> Value {
        self.total.status()
    }
}

#[derive(Default)]
pub struct Timings {
    pub write_rows: WriteTiming,
    pub commit: WriteTiming,
    pub checkpoint: WriteTiming,
    pub query_wait: Timing,
    pub query_run: Timing,
    pub audit_wait: Timing,
    pub audit_write: Timing,
    pub audit_append: Timing,
    pub audit_sync: Timing,
}

impl Timings {
    pub fn write_stalls(&self) -> Value {
        json!({"writeRows":self.write_rows.history(), "commit":self.commit.history(),
               "checkpoint":self.checkpoint.history()})
    }
    pub fn status(&self) -> Value {
        json!({"slowThresholdUs":SLOW_US,
            "writeRows":self.write_rows.status(), "commit":self.commit.status(),"checkpoint":self.checkpoint.status(),
            "queryWait":self.query_wait.status(), "queryRun":self.query_run.status(),
            "auditWait":self.audit_wait.status(), "auditWrite":self.audit_write.status(),
            "auditAppend":self.audit_append.status(), "auditSync":self.audit_sync.status()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recent_write_stalls_are_retained() {
        let stage = WriteTiming::default();
        stage.record(Duration::from_micros(19_999));
        assert!(stage.history().is_empty());
        for i in 0..=HISTORY {
            stage.record(Duration::from_micros(20_000 + i as u64));
        }
        let entries = stage.history();
        assert_eq!(entries.len(), HISTORY);
        assert_eq!(entries[0]["elapsedUs"], 20_001);
        assert_eq!(stage.status()["over20ms"], HISTORY + 1);
    }

    #[test]
    fn slow_threshold_and_peak_are_independent_of_last_sample() {
        let timing = Timing::default();
        assert_eq!(timing.status()["maxAtMs"], 0);
        timing.record(Duration::from_secs(2));
        let peak = timing.status()["maxAtMs"].clone();
        assert!(peak.as_i64().unwrap() > 0);
        timing.record(Duration::from_secs(1));
        timing.record(Duration::from_micros(999_999));
        let status = timing.status();
        assert_eq!(status["count"], 3);
        assert_eq!(status["totalUs"], 3_999_999);
        assert_eq!(status["slowCount"], 2);
        assert_eq!(status["maxUs"], 2_000_000);
        assert_eq!(status["maxAtMs"], peak);
        assert_eq!(status["lastUs"], 999_999);
    }
}
