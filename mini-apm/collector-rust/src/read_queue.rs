//! Combine only requests waiting to start the same query. No result cache.
use crate::{Api, ApiError, App, Db, load, queries, timing::Timing};
use axum::{body::Bytes, http::header, response::IntoResponse};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

const LARGE_BYTES: usize = 1024 * 1024;
const SEND_SLOTS: usize = 4;

// A single shared result can wake many sockets at once. Keep the permit
// until the HTTP layer has released the last slice for this response.
struct Delivery {
    bytes: Bytes,
    _slot: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Delivery {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub struct LargeResponses {
    slots: Arc<Semaphore>,
    waited: AtomicU64,
    timed_out: AtomicU64,
}

impl LargeResponses {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(SEND_SLOTS)),
            waited: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
        }
    }

    async fn wrap(&self, bytes: Bytes) -> Result<Bytes, ApiError> {
        if bytes.len() < LARGE_BYTES {
            return Ok(bytes);
        }
        let slot = match self.slots.clone().try_acquire_owned() {
            Ok(slot) => slot,
            Err(_) => {
                self.waited.fetch_add(1, Ordering::Relaxed);
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.slots.clone().acquire_owned(),
                )
                .await
                .map_err(|_| {
                    self.timed_out.fetch_add(1, Ordering::Relaxed);
                    ApiError::Busy
                })?
                .map_err(|_| ApiError::Busy)?
            }
        };
        Ok(Bytes::from_owner(Delivery { bytes, _slot: slot }))
    }

    pub fn status(&self) -> Value {
        json!({"minBytes":LARGE_BYTES, "capacity":SEND_SLOTS,
               "active":SEND_SLOTS-self.slots.available_permits(),
               "waited":load(&self.waited),"timedOut":load(&self.timed_out)})
    }
}

type Key = Vec<(String, String)>;
type Receiver = watch::Receiver<Option<Bytes>>;

#[derive(Default)]
pub struct Pending {
    groups: Mutex<HashMap<Key, Receiver>>,
    joined: AtomicU64,
    executions: AtomicU64,
    wait: Timing,
    fetch: Timing,
    encode: Timing,
}

// Registration is owned by the work, never by a particular HTTP client.
// Early errors and cancellation also remove the key and close the channel.
struct Registration {
    pending: Arc<Pending>,
    key: Key,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.pending.groups.lock().unwrap().remove(&self.key);
    }
}

struct Leader {
    registration: Registration,
    result: watch::Sender<Option<Bytes>>,
}

impl Pending {
    fn join(self: &Arc<Self>, query: queries::Query) -> (Receiver, Option<Leader>) {
        let mut key = query.into_iter().collect::<Key>();
        key.sort_unstable();
        let mut groups = self.groups.lock().unwrap();
        if let Some(receiver) = groups.get(&key) {
            self.joined.fetch_add(1, Ordering::Relaxed);
            return (receiver.clone(), None);
        }
        let (result, receiver) = watch::channel(None);
        groups.insert(key.clone(), receiver.clone());
        let registration = Registration {
            pending: self.clone(),
            key,
        };
        (
            receiver,
            Some(Leader {
                registration,
                result,
            }),
        )
    }

    pub fn status(&self) -> Value {
        let pending = self.groups.lock().unwrap().len();
        json!({"pendingGroups":pending,"joined":load(&self.joined),"executions":load(&self.executions),
               "wait":self.wait.status(),"fetch":self.fetch.status(),"encode":self.encode.status()})
    }

    pub async fn execute<T>(
        self: &Arc<Self>,
        app: &App,
        query: queries::Query,
        fetch: impl FnOnce(Db<'_>) -> anyhow::Result<T> + Send + 'static,
        encode: impl FnOnce(T) -> anyhow::Result<Vec<u8>> + Send + 'static,
    ) -> Api {
        let queued = Instant::now();
        // Followers count against the same tenant's admission limit as any other read.
        let trace = Arc::ptr_eq(self, &app.trace_queue);
        let permit = Arc::new(app.gate(trace).acquire().await?);
        let (mut receiver, leader) = self.join(query);
        if let Some(leader) = leader {
            let permit = permit.clone();
            let app = app.clone();
            // The first client can disconnect without canceling other clients' work.
            tokio::spawn(async move {
                // On any error the sender closes and every receiver gets a retryable 503.
                let _ = app
                    .read_admitted(trace, queued, permit, move |db| {
                        let Leader {
                            registration,
                            result,
                        } = leader;
                        let pending = registration.pending.clone();
                        // Stop accepting followers BEFORE taking a database snapshot.
                        drop(registration);
                        if !result.is_closed() {
                            pending.executions.fetch_add(1, Ordering::Relaxed);
                            pending.wait.record(queued.elapsed());
                            let rows = pending.fetch.measure(|| fetch(db))?;
                            if result.is_closed() {
                                return Ok(());
                            }
                            let body = pending.encode.measure(|| encode(rows))?;
                            let _ = result.send(Some(Bytes::from(body)));
                        }
                        Ok(())
                    })
                    .await;
            });
        }
        receiver.changed().await.map_err(|_| ApiError::Busy)?;
        let body = receiver.borrow().clone().ok_or(ApiError::Busy)?;
        // Retain admission while waiting for delivery capacity, but no DB connection.
        let body = app.large_responses.wrap(body).await?;
        drop(permit);
        Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Backend, Collector};
    use axum::body::to_bytes;
    use std::time::Duration;
    use tokio::time::timeout;

    fn app() -> App {
        Arc::new(
            Collector::new(
                "local".into(),
                Backend::Embedded {
                    path: ":memory:".into(),
                    threads: 1,
                    memory: 0,
                    temp: 0,
                },
                4096,
                4,
                4096,
                4,
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn trace_can_read_when_bulk_capacity_is_exhausted() {
        let app = app();
        let Some(slots) = app.bulk_slots.clone() else {
            return;
        };
        let _held = slots
            .clone()
            .acquire_many_owned(slots.available_permits() as u32)
            .await
            .unwrap();
        let copy = app.clone();
        let blocked =
            tokio::spawn(async move { copy.read(|_| Ok(Some(serde_json::json!(1)))).await });
        wait_for(|| app.reads.status()["active"] == 1).await;
        let result = timeout(
            Duration::from_secs(2),
            app.read_class(true, |_| Ok(Some(serde_json::json!(2)))),
        )
        .await
        .unwrap();
        assert!(result.is_ok() && !blocked.is_finished());
        drop(_held);
        assert!(blocked.await.unwrap().is_ok());
    }

    fn read(app: App, value: &'static str) -> tokio::task::JoinHandle<Api> {
        tokio::spawn(async move {
            app.trace_queue
                .execute(
                    &app,
                    queries::Query::new(),
                    move |_| {
                        if value == "error" {
                            anyhow::bail!("fixture");
                        }
                        Ok(value)
                    },
                    |text| Ok(text.as_bytes().to_vec()),
                )
                .await
        })
    }

    async fn wait_for(test: impl Fn() -> bool) {
        timeout(Duration::from_secs(3), async {
            while !test() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn large_bodies_keep_their_slot_until_the_last_slice_is_dropped() {
        let gate = LargeResponses::new();
        let body = Bytes::from(vec![1; LARGE_BYTES]);
        let mut blocked = Vec::new();
        for _ in 0..SEND_SLOTS {
            blocked.push(gate.wrap(body.clone()).await.unwrap());
        }
        let slice = blocked.pop().unwrap().slice(1..);
        assert_eq!(gate.status()["active"], SEND_SLOTS);
        assert_eq!(gate.wrap(Bytes::from_static(b"ok")).await.unwrap(), "ok");
        let next = gate.wrap(body);
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("sent beyond the concurrency limit"),
            _ = std::future::ready(()) => (),
        }
        assert_eq!(gate.status()["waited"], 1);
        drop(slice);
        let delivered = next.await.unwrap();
        assert_eq!(delivered.len(), LARGE_BYTES);
        drop((delivered, blocked));
        assert_eq!(gate.status()["active"], 0);
    }

    #[test]
    fn keys_use_every_decoded_parameter_and_never_cross_tenants_or_routes() {
        let q = queries::Query::from([
            ("service".into(), "one".into()),
            ("cursor".into(), "a&b".into()),
        ]);
        let first = Arc::new(Pending::default());
        let second = Arc::new(Pending::default());
        let (_rx, leader) = first.join(q.clone());
        let leader = leader.unwrap();
        assert!(first.join(q.clone()).1.is_none());
        assert!(second.join(q.clone()).1.is_some());
        let mut other = q.clone();
        other.insert("cursor".into(), "a".into());
        assert!(first.join(other).1.is_some());
        // Even if the first response hasn't arrived yet, a caller after
        // query start must get a new snapshot.
        drop(leader.registration);
        assert!(first.join(q).1.is_some());
        assert_eq!(first.status()["pendingGroups"], 0);
    }

    #[tokio::test]
    async fn disconnected_leader_does_not_cancel_admitted_followers() {
        let app = app();
        let held = app.reader_rx.lock().await;
        let first = read(app.clone(), "shared");
        wait_for(|| app.trace_queue.status()["pendingGroups"] == 1).await;
        let second = read(app.clone(), "unexpected");
        wait_for(|| app.trace_queue.status()["joined"] == 1).await;
        assert_eq!(app.gate(true).status()["active"], 2);
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        drop(held);
        let response = second.await.unwrap().unwrap();
        assert_eq!(to_bytes(response.into_body(), 32).await.unwrap(), "shared");
        wait_for(|| app.gate(true).status()["active"] == 0).await;
        assert_eq!(app.trace_queue.status()["executions"], 1);
        let fresh = read(app.clone(), "fresh").await.unwrap().unwrap();
        assert_eq!(to_bytes(fresh.into_body(), 32).await.unwrap(), "fresh");
    }

    #[tokio::test]
    async fn failure_wakes_every_waiter_and_releases_the_key() {
        let app = app();
        let held = app.reader_rx.lock().await;
        let first = read(app.clone(), "error");
        wait_for(|| app.trace_queue.status()["pendingGroups"] == 1).await;
        let other = read(app.clone(), "unexpected");
        wait_for(|| app.trace_queue.status()["joined"] == 1).await;
        drop(held);
        for task in [first, other] {
            let result = timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(result, Err(ApiError::Busy)));
        }
        assert_eq!(app.trace_queue.status()["pendingGroups"], 0);
        assert!(read(app.clone(), "retry").await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn no_database_work_after_all_waiters_disconnect() {
        let app = app();
        let held = app.reader_rx.lock().await;
        let task = read(app.clone(), "unused");
        wait_for(|| app.trace_queue.status()["pendingGroups"] == 1).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        drop(held);
        wait_for(|| app.gate(true).status()["active"] == 0).await;
        assert_eq!(app.trace_queue.status()["pendingGroups"], 0);
        assert_eq!(app.trace_queue.status()["executions"], 0);
    }
}
