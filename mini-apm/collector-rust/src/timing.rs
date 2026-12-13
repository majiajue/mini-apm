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

#[derive(Default)]
pub struct Timings {
    pub write_rows: Timing,
    pub commit: Timing,
    pub checkpoint: Timing,
    pub query_wait: Timing,
    pub query_run: Timing,
    pub audit_wait: Timing,
    pub audit_write: Timing,
    pub audit_append: Timing,
    pub audit_sync: Timing,
}

impl Timings {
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
