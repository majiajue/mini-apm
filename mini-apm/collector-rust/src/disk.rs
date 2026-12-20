// Filesystem probes never run on a request, writer, or checkpoint thread.
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MIB: u64 = 1 << 20;
const MAX_AGE: Duration = Duration::from_secs(10);
const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

#[derive(Default)]
struct Sample {
    at: Option<Instant>,
    bytes: Option<u64>,
    low: bool,
}

impl Sample {
    fn update(&mut self, at: Instant, bytes: Option<u64>, floor: u64) {
        self.at = Some(at);
        self.bytes = bytes;
        if let Some(bytes) = bytes {
            self.low = bytes < if self.low { recovery(floor) } else { floor };
        }
    }

    fn reason(&self, now: Instant) -> Option<&'static str> {
        if self
            .at
            .is_none_or(|t| now.saturating_duration_since(t) >= MAX_AGE)
        {
            Some("stale")
        } else if self.bytes.is_none() {
            Some("unavailable")
        } else if self.low {
            Some("low")
        } else {
            None
        }
    }
}

fn recovery(floor: u64) -> u64 {
    floor + (floor / 10).max(MIB)
}

struct Volume {
    path: PathBuf,
    identity: (u64, u64),
    floor: u64,
    sample: Mutex<Sample>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn identity(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let file = path.metadata()?;
    Ok((file.dev(), file.ino()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn available(path: &Path) -> std::io::Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: name is NUL terminated, stat is writable and only read on success.
    let info = unsafe {
        if libc::statvfs(name.as_ptr(), stat.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        stat.assume_init()
    };
    // Use space available to the service account, excluding reserved blocks.
    Ok((info.f_bavail as u128 * info.f_frsize as u128).min(u64::MAX as u128) as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn identity(_: &Path) -> std::io::Result<(u64, u64)> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn available(_: &Path) -> std::io::Result<u64> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl Volume {
    fn refresh(&self) {
        let at = Instant::now();
        let bytes = available(&self.path)
            .ok()
            .filter(|_| identity(&self.path).ok() == Some(self.identity));
        self.sample.lock().unwrap().update(at, bytes, self.floor);
    }
}

pub struct Guard(Option<Arc<Volume>>);

impl Guard {
    pub fn new(path: Option<&Path>, key: &str) -> Result<Self> {
        let floor = crate::setting(key, if SUPPORTED { 512 } else { 0 }, 0, 1 << 30)? as u64 * MIB;
        let Some(path) = path.filter(|p| floor != 0 && *p != Path::new(":memory:")) else {
            return Ok(Self(None));
        };
        anyhow::ensure!(SUPPORTED, "{key} requires Linux or macOS");
        let volume = Arc::new(Volume {
            identity: identity(path)?,
            path: path.to_owned(),
            floor,
            sample: Mutex::default(),
        });
        volume.refresh();
        Ok(Self(Some(volume)))
    }

    pub fn monitor(&self) -> Option<tokio::task::JoinHandle<()>> {
        let weak = Arc::downgrade(self.0.as_ref()?);
        Some(tokio::spawn(async move {
            while let Some(volume) = weak.upgrade() {
                if tokio::task::spawn_blocking(move || volume.refresh())
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }))
    }

    pub fn blocked(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|v| v.sample.lock().unwrap().reason(Instant::now()).is_some())
    }

    pub fn status(&self) -> Value {
        let Some(v) = &self.0 else {
            return json!({"enabled":false});
        };
        let s = v.sample.lock().unwrap();
        let now = Instant::now();
        json!({"enabled":true,"availableBytes":s.bytes,"minBytes":v.floor,
               "resumeBytes":recovery(v.floor),"reason":s.reason(now),
               "ageMs":s.at.map(|t|now.duration_since(t).as_millis())})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_hysteresis_survives_probe_failures() {
        let mut s = Sample::default();
        let t = Instant::now();
        let floor = 100 * MIB;
        assert_eq!(s.reason(t), Some("stale"));
        s.update(t, Some(floor), floor);
        assert_eq!(s.reason(t), None);
        assert_eq!(s.reason(t + MAX_AGE), Some("stale"));
        s.update(t, Some(floor - 1), floor);
        assert_eq!(s.reason(t), Some("low"));
        s.update(t, None, floor);
        assert_eq!(s.reason(t), Some("unavailable"));
        s.update(t, Some(110 * MIB - 1), floor);
        assert_eq!(s.reason(t), Some("low"));
        s.update(t, Some(110 * MIB), floor);
        assert_eq!(s.reason(t), None);
    }
}
