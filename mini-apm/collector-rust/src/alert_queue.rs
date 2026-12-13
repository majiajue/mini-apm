//! Serialize alert changes on a separate connection to the same embedded DuckDB.
//! Only alert tables may be modified here. Ingest and retention stay on the writer.
use crate::db::{Db, Session};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

pub struct AlertQueue {
    session: Arc<Mutex<Session>>,
    slots: Arc<Semaphore>,
    capacity: usize,
    counters: Arc<Counters>,
}

#[derive(Default)]
struct Counters {
    pending_peak: AtomicU64,
    active: AtomicU64,
    committed: AtomicU64,
    failed: AtomicU64,
    rejected: AtomicU64,
    timed_out: AtomicU64,
    last_wait_us: AtomicU64,
    max_wait_us: AtomicU64,
    last_run_us: AtomicU64,
    max_run_us: AtomicU64,
}

impl AlertQueue {
    pub fn new(session: Session, capacity: usize) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            slots: Arc::new(Semaphore::new(capacity + 1)),
            capacity,
            counters: Arc::default(),
        }
    }

    pub async fn submit(
        &self,
        timeout: Duration,
        work: impl FnOnce(Db<'_>) -> Result<Value> + Send + 'static,
    ) -> Result<Value> {
        let Ok(slot) = self.slots.clone().try_acquire_owned() else {
            self.counters.rejected.fetch_add(1, Ordering::Relaxed);
            bail!("alert queue full");
        };
        let start = Instant::now();
        let counters = self.counters.clone();
        counters.pending_peak.fetch_max(
            (self.capacity + 1 - self.slots.available_permits()) as u64,
            Ordering::Relaxed,
        );
        let operation = async {
            // FIFO lock waits are cancellable. Once dispatched, the task owns both
            // permits until commit/rollback, even if its HTTP caller disappears.
            let mut session = self.session.clone().lock_owned().await;
            tokio::task::spawn_blocking(move || {
                let _slot = slot;
                let began = Instant::now();
                let wait = began.duration_since(start).as_micros() as u64;
                counters.last_wait_us.store(wait, Ordering::Relaxed);
                counters.max_wait_us.fetch_max(wait, Ordering::Relaxed);
                counters.active.store(1, Ordering::Relaxed);
                let result = session.run(|db| db.transaction(work));
                let duration = began.elapsed().as_micros() as u64;
                counters.last_run_us.store(duration, Ordering::Relaxed);
                counters.max_run_us.fetch_max(duration, Ordering::Relaxed);
                counters.active.store(0, Ordering::Relaxed);
                if result.is_ok() {
                    counters.committed.fetch_add(1, Ordering::Relaxed);
                } else {
                    let n = counters.failed.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_multiple_of(100) {
                        eprintln!("alert_transaction_failed total={n}");
                    }
                }
                result
            })
            .await?
        };
        match tokio::time::timeout(timeout, operation).await {
            Ok(result) => result,
            Err(_) => {
                self.counters.timed_out.fetch_add(1, Ordering::Relaxed);
                bail!("alert transaction timed out")
            }
        }
    }

    pub fn status(&self) -> Value {
        let c = &self.counters;
        let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let pending = self.capacity + 1 - self.slots.available_permits();
        json!({"mode":"isolated","waitCapacity":self.capacity,"pending":pending,
           "pendingPeak":load(&c.pending_peak),"active":load(&c.active),
           "committed":load(&c.committed),"failed":load(&c.failed),"rejected":load(&c.rejected),
           "timedOut":load(&c.timed_out),"lastWaitUs":load(&c.last_wait_us),"maxWaitUs":load(&c.max_wait_us),
           "lastRunUs":load(&c.last_run_us),"maxRunUs":load(&c.max_run_us)})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Backend;
    use tokio::sync::oneshot;

    fn queue() -> Result<(Arc<AlertQueue>, Session)> {
        let mut db = Session::new(Backend::Embedded {
            path: ":memory:".into(),
            threads: 2,
            memory: 96,
            temp: 64,
        });
        db.run(|db| db.exec("CREATE TABLE events(id INT); CREATE TABLE alerts(id INT)"))?;
        Ok((Arc::new(AlertQueue::new(db.reader()?, 1)), db))
    }

    #[tokio::test]
    async fn alert_load_does_not_block_ingest_and_cancelled_waiters_do_not_execute() -> Result<()> {
        let (queue, mut writer) = queue()?;
        let (started, ready) = oneshot::channel();
        let (resume, paused) = std::sync::mpsc::channel();
        let first = queue.clone();
        let task = tokio::spawn(async move {
            first
                .submit(Duration::from_secs(10), move |db| {
                    db.exec("INSERT INTO alerts VALUES (1)")?;
                    let count = || db.strings("SELECT count(*)::VARCHAR FROM events", &[]);
                    assert_eq!(count()?, ["0"]);
                    let _ = started.send(());
                    paused.recv_timeout(Duration::from_secs(5))?;
                    assert_eq!(count()?, ["0"]);
                    Ok(Value::Null)
                })
                .await
        });
        ready.await?;
        writer.run(|db| db.transaction(|db| db.exec("INSERT INTO events VALUES(1)")))?;
        let next = queue.clone();
        let waiter = tokio::spawn(async move {
            next.submit(Duration::from_secs(5), |db| {
                db.exec("INSERT INTO alerts VALUES (2)")?;
                Ok(Value::Null)
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while queue.slots.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert!(
            queue
                .submit(Duration::from_secs(1), |_| Ok(Value::Null))
                .await
                .is_err()
        );
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert!(
            queue
                .submit(Duration::from_millis(5), |_| panic!("expired waiter ran"))
                .await
                .is_err()
        );
        // A client leaving after dispatch must not release the running transaction's slot.
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(queue.status()["active"], 1);
        resume.send(())?;
        queue
            .submit(Duration::from_secs(5), |db| {
                assert_eq!(db.strings("SELECT id::VARCHAR FROM alerts", &[])?, ["1"]);
                assert_eq!(db.strings("SELECT id::VARCHAR FROM events", &[])?, ["1"]);
                Ok(Value::Null)
            })
            .await?;
        let state = queue.status();
        assert_eq!(state["committed"], 2);
        assert_eq!(state["timedOut"], 1);
        assert_eq!(state["rejected"], 1);
        assert_eq!(state["pending"], 0);
        Ok(())
    }

    #[tokio::test]
    async fn rollback_leaves_the_alert_connection_reusable() -> Result<()> {
        let (queue, _writer) = queue()?;
        let timeout = Duration::from_secs(5);
        assert!(
            queue
                .submit(timeout, |db| {
                    db.exec("INSERT INTO alerts VALUES (1)")?;
                    bail!("forced rollback")
                })
                .await
                .is_err()
        );
        queue
            .submit(timeout, |db| {
                assert!(
                    db.strings("SELECT id::VARCHAR FROM alerts", &[])?
                        .is_empty()
                );
                Ok(Value::Null)
            })
            .await?;
        assert_eq!(queue.status()["failed"], 1);
        assert_eq!(queue.status()["committed"], 1);
        Ok(())
    }
}
