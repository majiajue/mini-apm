use crate::{auth::Principal, timing::Timings};
use anyhow::{Result, ensure};
use axum::http::{Method, StatusCode};
use serde::Serialize;
use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Instant,
};
use tokio::sync::{Semaphore, oneshot};

const CAPACITY: usize = 128;

struct Entry {
    queued: Instant,
    line: Vec<u8>,
    sync: bool,
    timing: Option<Arc<Timings>>,
    done: oneshot::Sender<()>,
}

pub struct Audit {
    sink: Option<SyncSender<Entry>>,
    worker: Option<std::thread::JoinHandle<()>>,
    id_prefix: String,
    sequence: AtomicU64,
    failed: Arc<AtomicBool>,
    pub slots: Semaphore,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Event<'a> {
    timestamp_ms: i64,
    request_id: &'a str,
    tenant: Option<&'a str>,
    actor: Option<&'a str>,
    role: Option<&'static str>,
    category: &'static str,
    method: &'a str,
    route: &'a str,
    phase: &'static str,
    status: Option<u16>,
}

impl Audit {
    pub fn open(path: &Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if path.exists() {
            ensure!(
                std::fs::symlink_metadata(path)?.is_file(),
                "audit destination must be a regular file"
            );
        }
        let mut file = options.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                file.metadata()?.permissions().mode() & 0o077 == 0,
                "audit file must be owner-only"
            );
        }
        file.sync_data()?;
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("audit random source unavailable"))?;
        Self::start(hex::encode(nonce), move |line, sync, timing| {
            if let Some(t) = timing {
                t.audit_append.measure(|| file.write_all(line))?;
                if sync {
                    t.audit_sync.measure(|| file.sync_data())?;
                }
                return Ok(());
            }
            file.write_all(line)?;
            if sync {
                file.sync_data()?;
            }
            Ok(())
        })
    }

    // One file needs one writer. Waiting for disk must not consume Tokio's
    // blocking threads. The worker owns each accepted entry even if HTTP closes.
    fn start(
        id_prefix: String,
        mut write: impl FnMut(&[u8], bool, Option<&Timings>) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let (sink, queue) = mpsc::sync_channel::<Entry>(CAPACITY);
        let failed = Arc::new(AtomicBool::new(false));
        let failure = failed.clone();
        let worker = std::thread::Builder::new()
            .name("mini-apm-audit".into())
            .spawn(move || {
                // Drain only ready records. Never add a batching timer or delay a
                // management durability barrier to wait for another request.
                let mut group = Vec::with_capacity(32);
                let mut bytes = Vec::with_capacity(8192);
                let mut pending = None;
                while let Some(first) = pending.take().or_else(|| queue.recv().ok()) {
                    group.push(first);
                    while group.len() < 32 && !group[0].sync {
                        let Ok(next) = queue.try_recv() else { break };
                        // Never make an earlier read wait for a later sync, or
                        // charge another tenant for this physical file write.
                        if next.sync
                            || !matches!((&group[0].timing,&next.timing),
                            (Some(a),Some(b)) if Arc::ptr_eq(a,b))
                        {
                            pending = Some(next);
                            break;
                        }
                        group.push(next);
                    }
                    let first = &group[0];
                    let line = if group.len() == 1 {
                        &first.line
                    } else {
                        bytes.clear();
                        for entry in &group {
                            bytes.extend_from_slice(&entry.line);
                        }
                        &bytes
                    };
                    let began = Instant::now();
                    let result = write(line, first.sync, first.timing.as_deref());
                    let elapsed = began.elapsed();
                    for entry in &group {
                        if let Some(t) = &entry.timing {
                            t.audit_wait.record(began.duration_since(entry.queued));
                            t.audit_write.record(elapsed);
                        }
                    }
                    if result.is_err() {
                        failure.store(true, Ordering::Release);
                        eprintln!("audit_write_failed");
                        // Dropping the receiver also fails every queued acknowledgement.
                        break;
                    }
                    for entry in group.drain(..) {
                        let _ = entry.done.send(());
                    }
                }
            })?;
        Ok(Self {
            sink: Some(sink),
            worker: Some(worker),
            id_prefix,
            sequence: AtomicU64::new(0),
            failed,
            slots: Semaphore::new(CAPACITY),
        })
    }

    pub fn request<'a>(
        &'a self,
        category: &'static str,
        method: &'a Method,
        route: &'a str,
    ) -> Record<'a> {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        Record {
            audit: self,
            id: format!("{}-{id}", self.id_prefix),
            category,
            method,
            route,
        }
    }

    pub fn available(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
            && self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
    }
}

impl Drop for Audit {
    fn drop(&mut self) {
        drop(self.sink.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub struct Record<'a> {
    audit: &'a Audit,
    pub id: String,
    category: &'static str,
    method: &'a Method,
    route: &'a str,
}

impl Record<'_> {
    pub async fn write(
        &self,
        actor: Option<&Principal>,
        status: Option<StatusCode>,
        timing: Option<Arc<Timings>>,
    ) -> Result<()> {
        ensure!(self.audit.available(), "audit unavailable");
        let event = Event {
            timestamp_ms: crate::now(),
            request_id: &self.id,
            tenant: actor.map(|p| p.tenant.as_ref()),
            actor: actor.map(|p| p.id.as_ref()),
            role: actor.map(|p| p.role.as_str()),
            category: self.category,
            method: match *self.method {
                Method::GET => "GET",
                Method::HEAD => "HEAD",
                Method::POST => "POST",
                Method::DELETE => "DELETE",
                Method::PUT => "PUT",
                Method::PATCH => "PATCH",
                Method::OPTIONS => "OPTIONS",
                _ => "OTHER",
            },
            route: self.route,
            phase: if status.is_some() {
                "complete"
            } else {
                "start"
            },
            status: status.map(|code| code.as_u16()),
        };
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        let sync = self.category != "query";
        let (done, received) = oneshot::channel();
        let entry = Entry {
            queued: Instant::now(),
            line,
            sync,
            timing,
            done,
        };
        self.audit
            .sink
            .as_ref()
            .expect("live audit")
            .try_send(entry)
            .map_err(|_| anyhow::anyhow!("audit unavailable"))?;
        received
            .await
            .map_err(|_| anyhow::anyhow!("audit unavailable"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn ready_queries_share_writes_without_crossing_tenants_or_barriers() -> Result<()> {
        let (started, ready) = oneshot::channel();
        let mut started = Some(started);
        let (release, wait) = mpsc::channel();
        let (writes, records) = mpsc::channel();
        let audit = Audit::start("batch".into(), move |bytes, sync, _| {
            writes.send((bytes.to_vec(), sync)).unwrap();
            if let Some(tx) = started.take() {
                tx.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            Ok(())
        })?;
        let a = Arc::new(Timings::default());
        let b = Arc::new(Timings::default());
        let send = |line: &str, sync, timing: &Arc<Timings>| {
            let (done, acked) = oneshot::channel();
            audit
                .sink
                .as_ref()
                .unwrap()
                .try_send(Entry {
                    queued: Instant::now(),
                    line: line.as_bytes().to_vec(),
                    sync,
                    timing: Some(timing.clone()),
                    done,
                })
                .unwrap();
            acked
        };
        let first = send("start\n", true, &a);
        ready.await?;
        let entries = [
            send("a\n", false, &a),
            send("b\n", false, &a),
            send("c\n", false, &b),
            send("intent\n", true, &b),
            send("end\n", false, &b),
        ];
        release.send(())?;
        first.await?;
        for entry in entries {
            entry.await?;
        }
        assert_eq!(
            records.try_iter().collect::<Vec<_>>(),
            [
                (b"start\n".to_vec(), true),
                (b"a\nb\n".to_vec(), false),
                (b"c\n".to_vec(), false),
                (b"intent\n".to_vec(), true),
                (b"end\n".to_vec(), false)
            ]
        );
        assert_eq!(a.audit_write.status()["count"], 3);
        assert_eq!(b.audit_write.status()["count"], 3);
        Ok(())
    }

    #[test]
    fn blocked_audit_does_not_occupy_the_only_blocking_thread() -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_time()
            .build()?;
        runtime.block_on(async {
            let (started, ready) = oneshot::channel();
            let mut started = Some(started);
            let (release, wait) = mpsc::channel();
            let timing = Arc::new(Timings::default());
            let audit = Arc::new(Audit::start("test".into(), move |line, sync, _| {
                assert!(line.ends_with(b"\n"));
                if let Some(tx) = started.take() {
                    assert!(sync);
                    tx.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                } else {
                    assert!(!sync);
                }
                Ok(())
            })?);
            let first = {
                let audit = audit.clone();
                let timing = timing.clone();
                tokio::spawn(async move {
                    audit
                        .request("management", &Method::POST, "/api/test")
                        .write(None, None, Some(timing))
                        .await
                })
            };
            ready.await?;
            assert!(!first.is_finished());
            tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking(|| ()))
                .await??;
            first.abort();
            assert!(first.await.unwrap_err().is_cancelled());
            release.send(())?;
            audit
                .request("query", &Method::GET, "/api/test")
                .write(None, Some(StatusCode::OK), None)
                .await?;
            assert_eq!(timing.status()["auditWrite"]["count"], 1);
            assert_eq!(timing.status()["auditWait"]["count"], 1);
            Ok(())
        })
    }

    #[tokio::test]
    async fn failed_io_after_disconnect_rejects_pending_and_future_records() -> Result<()> {
        let (release, wait) = mpsc::channel();
        let (started, ready) = oneshot::channel();
        let mut started = Some(started);
        let audit = Audit::start("test".into(), move |_, _, _| {
            started.take().unwrap().send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Err(std::io::Error::other("simulated disk failure"))
        })?;
        let record = audit.request("management", &Method::POST, "/api/test");
        tokio::select! {
            _ = record.write(None, None, None) => panic!("early acknowledgement"),
            _ = ready => (),
        }
        let queued = audit.request("login", &Method::POST, "/auth/login");
        let pending = queued.write(None, Some(StatusCode::OK), None);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("acknowledged while disk blocked"),
            _ = std::future::ready(()) => (),
        }
        // Canceled HTTP handlers release their admission slots. Accepted
        // audit entries must remain bounded independently until disk recovers.
        for _ in 1..CAPACITY {
            tokio::select! {
                biased;
                _ = queued.write(None, None, None) => panic!("queue filled early"),
                _ = std::future::ready(()) => (),
            }
        }
        assert!(queued.write(None, None, None).await.is_err());
        assert!(audit.available());
        release.send(())?;
        assert!(pending.await.is_err());
        assert!(!audit.available());
        assert!(record.write(None, None, None).await.is_err());
        Ok(())
    }
}
