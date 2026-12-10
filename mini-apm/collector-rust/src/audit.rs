use anyhow::{Result, ensure};
use axum::http::{Method, StatusCode};
use serde::Serialize;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tokio::sync::Semaphore;

use crate::auth::Principal;

pub struct Audit {
    sink: Arc<Mutex<File>>,
    id_prefix: String,
    sequence: AtomicU64,
    failed: AtomicBool,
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
        let file = options.open(path)?;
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
        Ok(Self {
            sink: Arc::new(Mutex::new(file)),
            id_prefix: hex::encode(nonce),
            sequence: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            slots: Semaphore::new(128),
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
    pub async fn write(&self, actor: Option<&Principal>, status: Option<StatusCode>) -> Result<()> {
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
        let sink = self.audit.sink.clone();
        let written = tokio::task::spawn_blocking(move || -> Result<()> {
            let mut file = sink
                .lock()
                .map_err(|_| anyhow::anyhow!("audit lock unavailable"))?;
            file.write_all(&line)?;
            if sync {
                file.sync_data()?;
            }
            Ok(())
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            if self.audit.available() {
                eprintln!("audit_write_failed");
            }
            self.audit.failed.store(true, Ordering::Release);
            anyhow::bail!("audit unavailable");
        }
        Ok(())
    }
}
