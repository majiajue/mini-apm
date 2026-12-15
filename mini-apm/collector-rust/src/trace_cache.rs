//! Per-tenant cache of immutable response bytes. Only the embedded collector
//! controls all writes. Never retain misses or log/context responses.
use axum::body::Bytes;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(10);
const ENTRIES: usize = 256;
const MAX_DETAIL: usize = 64 * 1024;

struct Detail {
    accessed: Instant,
    body: Bytes,
}

#[derive(Default)]
struct State {
    entries: HashMap<String, Detail>,
    bytes: usize,
    revision: u64,
    hits: u64,
    misses: u64,
}

impl State {
    fn remove(&mut self, id: &str) {
        if let Some(old) = self.entries.remove(id) {
            self.bytes -= old.body.len();
        }
    }
}

#[derive(Default)]
pub struct TraceCache {
    budget: usize,
    state: Mutex<State>,
}

impl TraceCache {
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.budget > 0
    }

    // A miss carries the pre-query revision. A concurrent write can
    // invalidate a result even before its database read has completed.
    pub fn lookup(&self, id: &str) -> Result<Bytes, u64> {
        let mut s = self.state.lock().unwrap();
        if let Some(detail) = s.entries.get_mut(id) {
            if detail.accessed.elapsed() < TTL {
                detail.accessed = Instant::now();
                let body = detail.body.clone();
                s.hits += 1;
                return Ok(body);
            }
            s.remove(id);
        }
        s.misses += 1;
        Err(s.revision)
    }

    pub fn store(&self, id: String, revision: u64, body: &Bytes) {
        if body.len() > MAX_DETAIL.min(self.budget) {
            return;
        }
        let mut s = self.state.lock().unwrap();
        if s.revision != revision {
            return;
        }
        s.remove(&id);
        while s.entries.len() >= ENTRIES || s.bytes + body.len() > self.budget {
            let Some(oldest) = s
                .entries
                .iter()
                .min_by_key(|(_, d)| d.accessed)
                .map(|(id, _)| id.clone())
            else {
                return;
            };
            s.remove(&oldest);
        }
        s.bytes += body.len();
        s.entries.insert(
            id,
            Detail {
                accessed: Instant::now(),
                body: body.clone(),
            },
        );
    }

    pub fn changed<'a>(&self, mut ids: impl Iterator<Item = &'a str>) {
        if !self.enabled() {
            return;
        }
        let Some(first) = ids.next() else { return };
        let mut s = self.state.lock().unwrap();
        s.revision = s.revision.wrapping_add(1);
        s.remove(first);
        for id in ids {
            if s.entries.is_empty() {
                break;
            }
            s.remove(id);
        }
    }

    pub fn clear(&self) {
        let mut s = self.state.lock().unwrap();
        s.revision = s.revision.wrapping_add(1);
        s.entries.clear();
        s.bytes = 0;
    }

    pub fn status(&self) -> Value {
        let s = self.state.lock().unwrap();
        json!({"entries":s.entries.len(),"bytes":s.bytes,"budgetBytes":self.budget,
               "hits":s.hits,"misses":s.misses,"ttlMs":TTL.as_millis()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_invalidate_late_fills_and_keep_other_traces() {
        let cache = TraceCache::new(128);
        let rev = cache.lookup("a").unwrap_err();
        cache.store("b".into(), rev, &Bytes::from_static(b"other"));
        cache.changed(["a"].into_iter());
        cache.store("a".into(), rev, &Bytes::from_static(b"stale"));
        assert!(cache.lookup("a").is_err());
        assert_eq!(cache.lookup("b").unwrap(), "other");
        cache.clear();
        assert!(cache.lookup("b").is_err());
        assert_eq!(cache.status()["bytes"], 0);
    }

    #[test]
    fn repeated_access_renews_idle_time_and_protects_the_hot_entry() {
        let cache = TraceCache::new(2);
        let rev = cache.lookup("a").unwrap_err();
        cache.store("a".into(), rev, &Bytes::from_static(b"a"));
        cache.store("b".into(), rev, &Bytes::from_static(b"b"));
        {
            let mut state = cache.state.lock().unwrap();
            state.entries.get_mut("a").unwrap().accessed -= Duration::from_secs(8);
            state.entries.get_mut("b").unwrap().accessed -= Duration::from_secs(5);
        }
        assert!(cache.lookup("a").is_ok());
        cache.store("c".into(), rev, &Bytes::from_static(b"c"));
        assert!(cache.lookup("b").is_err());
        assert!(cache.lookup("a").is_ok());
    }

    #[test]
    fn limits_and_expiration_are_enforced() {
        let cache = TraceCache::new(3);
        let rev = cache.lookup("a").unwrap_err();
        cache.store("a".into(), rev, &Bytes::from_static(b"ab"));
        cache.store("b".into(), rev, &Bytes::from_static(b"cd"));
        cache.store("c".into(), rev, &Bytes::from_static(b"large"));
        assert_eq!(cache.status()["bytes"], 2);
        assert!(cache.lookup("a").is_err());
        cache
            .state
            .lock()
            .unwrap()
            .entries
            .get_mut("b")
            .unwrap()
            .accessed -= TTL;
        assert!(cache.lookup("b").is_err());
        assert_eq!(cache.status()["bytes"], 0);
    }
}
