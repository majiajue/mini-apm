// Staged replacement for mini-apm/collector-rust/src/transport.rs.
use anyhow::{Context, Result, ensure};
use axum::Router;
use axum_server::{
    Handle,
    tls_rustls::{self, RustlsConfig},
};
use std::{
    env, fs,
    net::TcpListener,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Tls {
    config: RustlsConfig,
    managed: Option<ManagedBundle>,
}

impl Tls {
    pub fn shared(&self) -> Self {
        Self {
            config: self.config.clone(),
            managed: None,
        }
    }
}

struct ManagedBundle {
    current: PathBuf,
    active: PathBuf,
}

async fn candidate(cert: &Path, key: &Path, bundle: bool) -> Result<RustlsConfig> {
    for (path, private, limit) in [(cert, false, 256 * 1024), (key, true, 64 * 1024)] {
        let meta = if bundle {
            fs::symlink_metadata(path)?
        } else {
            fs::metadata(path)?
        };
        ensure!(
            meta.is_file() && (1..=limit).contains(&meta.len()),
            "invalid TLS file"
        );
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                meta.permissions().mode() & 0o077 == 0,
                "TLS key file must be owner-only"
            );
        }
    }
    Ok(RustlsConfig::from_pem_file(cert, key).await?)
}

async fn load_bundle(directory: &Path) -> Result<RustlsConfig> {
    candidate(
        &directory.join("fullchain.pem"),
        &directory.join("key.pem"),
        true,
    )
    .await
}

pub async fn load(port: u16) -> Result<Option<Tls>> {
    let cert = env::var_os("MINI_TLS_CERT_FILE");
    let key = env::var_os("MINI_TLS_KEY_FILE");
    if let Some(root) = env::var_os("MINI_TLS_BUNDLE_DIR") {
        ensure!(
            cert.is_none() && key.is_none(),
            "configure either a managed TLS bundle or fixed TLS files"
        );
        let current = PathBuf::from(root).join("current");
        let active = current
            .canonicalize()
            .context("cannot resolve current TLS bundle")?;
        let config = load_bundle(&active).await?;
        return Ok(Some(Tls {
            config,
            managed: Some(ManagedBundle { current, active }),
        }));
    }
    if cert.is_none() && key.is_none() {
        ensure!(
            port != 7072,
            "7072 requires HTTPS certificate and key files"
        );
        return Ok(None);
    }
    let cert = cert.context("MINI_TLS_CERT_FILE is required")?;
    let key = key.context("MINI_TLS_KEY_FILE is required")?;
    let config = candidate(Path::new(&cert), Path::new(&key), false).await?;
    Ok(Some(Tls {
        config,
        managed: None,
    }))
}

async fn watch(config: RustlsConfig, bundle: ManagedBundle) {
    let mut observed = Some(bundle.active);
    let mut ticks = tokio::time::interval(Duration::from_secs(2));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let next = bundle.current.canonicalize().ok();
        if next == observed {
            continue;
        }
        observed = next;
        if let Some(path) = &observed {
            match load_bundle(path).await {
                Ok(candidate) => {
                    config.reload_from_config(candidate.get_inner());
                    eprintln!("tls_reload_succeeded");
                }
                Err(_) => eprintln!("tls_reload_rejected invalid_bundle"),
            }
        } else {
            eprintln!("tls_reload_rejected unresolved_bundle");
        }
    }
}

pub fn listen(tls: bool, port: u16) -> Result<TcpListener> {
    let host = env::var("MINI_BIND_ADDRESS").unwrap_or_else(|_| "127.0.0.1".into());
    let listener = TcpListener::bind((host.as_str(), port))?;
    ensure!(
        tls || listener.local_addr()?.ip().is_loopback(),
        "plain HTTP requires loopback"
    );
    listener.set_nonblocking(true)?;
    Ok(listener)
}

pub async fn serve(listener: TcpListener, tls: Option<Tls>, routes: Router) -> Result<()> {
    if let Some(tls) = tls {
        let handle = Handle::new();
        let watcher = tls
            .managed
            .map(|bundle| tokio::spawn(watch(tls.config.clone(), bundle)));
        let server = tls_rustls::from_tcp_rustls(listener, tls.config)?
            .map(|acceptor| acceptor.handshake_timeout(Duration::from_secs(5)))
            .handle(handle.clone());
        let stop = tokio::spawn(async move {
            crate::shutdown().await;
            handle.graceful_shutdown(Some(Duration::from_secs(25)));
        });
        let outcome = server.serve(routes.into_make_service()).await;
        stop.abort();
        if let Some(watcher) = watcher {
            watcher.abort();
        }
        outcome?;
    } else {
        let listener = tokio::net::TcpListener::from_std(listener)?;
        axum::serve(listener, routes)
            .with_graceful_shutdown(crate::shutdown())
            .await?;
    }
    Ok(())
}
