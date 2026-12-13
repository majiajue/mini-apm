use anyhow::{Context, Result, bail, ensure};
use duckdb::{Connection, params_from_iter, types::Value as D};
use serde_json::Value;
use std::{
    collections::HashSet,
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub fn verify_distinct_files(paths: &[PathBuf]) -> Result<()> {
    let mut locations = HashSet::new();
    #[cfg(unix)]
    let mut inodes = HashSet::new();
    for path in paths {
        let parent = path.parent().context("database directory")?;
        fs::create_dir_all(parent)?;
        let current = match fs::symlink_metadata(path) {
            Ok(_) => {
                let resolved = path.canonicalize()?;
                let metadata = fs::metadata(&resolved)?;
                ensure!(metadata.is_file(), "database must be a regular file");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(
                        inodes.insert((metadata.dev(), metadata.ino())),
                        "tenants share a DuckDB file"
                    );
                }
                resolved
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => parent
                .canonicalize()?
                .join(path.file_name().context("database filename")?),
            Err(error) => return Err(error.into()),
        };
        ensure!(locations.insert(current), "tenants share a DuckDB file");
    }
    Ok(())
}

#[derive(Clone)]
pub enum Backend {
    Embedded {
        path: PathBuf,
        threads: usize,
        memory: usize,
        temp: usize,
    },
    Quack {
        uri: String,
        extensions: PathBuf,
        token: String,
    },
}

impl Backend {
    pub fn from_env(path: PathBuf) -> Result<Self> {
        match env::var("MINI_STORAGE_BACKEND").as_deref() {
            Err(_) | Ok("embedded") => Ok(Self::Embedded {
                path,
                threads: crate::setting("MINI_DUCKDB_THREADS", 0, 0, 128)?,
                memory: crate::setting("MINI_DUCKDB_MEMORY_MB", 0, 0, 1_048_576)?,
                temp: crate::setting("MINI_DUCKDB_TEMP_LIMIT_MB", 0, 0, 16_777_216)?,
            }),
            Ok("quack") => {
                let uri = env::var("MINI_QUACK_URI")?;
                let address = uri
                    .strip_prefix("quack:")
                    .context("expected quack:host:port")?;
                let (host, port) = address
                    .trim_start_matches("//")
                    .rsplit_once(':')
                    .context("missing Quack port")?;
                ensure!(
                    !host.is_empty()
                        && host
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                        && port.parse::<u16>().is_ok_and(|port| port > 0),
                    "expected quack:host:port"
                );
                let extensions =
                    PathBuf::from(env::var("MINI_QUACK_EXTENSION_DIR")?).canonicalize()?;
                let file = env::var("MINI_QUACK_TOKEN_FILE")?;
                ensure!(
                    std::fs::metadata(&file)?.len() <= 256,
                    "Quack token file too large"
                );
                let token = std::fs::read_to_string(file)?.trim().to_owned();
                ensure!(
                    (24..=128).contains(&token.len())
                        && token
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                    "invalid Quack token"
                );
                Ok(Self::Quack {
                    uri,
                    extensions,
                    token,
                })
            }
            Ok(_) => bail!("MINI_STORAGE_BACKEND must be embedded or quack"),
        }
    }
    pub fn remote(&self) -> bool {
        matches!(self, Self::Quack { .. })
    }

    pub fn partition(&self, path: PathBuf, count: usize) -> Result<Self> {
        let Self::Embedded {
            threads,
            memory,
            temp,
            ..
        } = self
        else {
            ensure!(count == 1, "multiple tenants require distinct storage");
            return Ok(self.clone());
        };
        if count == 1 {
            return Ok(Self::Embedded {
                path,
                threads: *threads,
                memory: *memory,
                temp: *temp,
            });
        }
        let memory = if *memory == 0 { 512 } else { *memory } / count;
        let threads = if *threads == 0 { 4 } else { *threads } / count;
        let temp = if *temp == 0 { 4096 } else { *temp } / count;
        ensure!(
            memory >= 64 && threads >= 1 && temp >= 1,
            "insufficient DuckDB budgets for tenant count"
        );
        Ok(Self::Embedded {
            path,
            threads,
            memory,
            temp,
        })
    }
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Embedded { path, .. } => Some(path),
            Self::Quack { .. } => None,
        }
    }

    pub fn wal_bytes(&self) -> Option<u64> {
        let mut wal = self.path()?.as_os_str().to_owned();
        wal.push(".wal");
        match fs::metadata(wal) {
            Ok(meta) => Some(meta.len()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
            Err(_) => None,
        }
    }

    fn open(&self) -> Result<Connection> {
        match self {
            Self::Embedded {
                path,
                threads,
                memory,
                temp,
            } => {
                std::fs::create_dir_all(path.parent().context("database directory")?)?;
                let conn = Connection::open(path)?;
                if *threads > 0 {
                    conn.execute_batch(&format!("SET threads={threads}"))?;
                }
                if *memory > 0 {
                    conn.execute_batch(&format!("SET memory_limit='{memory}MB'"))?;
                }
                if *temp > 0 {
                    conn.execute_batch(&format!("SET max_temp_directory_size='{temp}MB'"))?;
                }
                Ok(conn)
            }
            Self::Quack {
                uri,
                extensions,
                token,
            } => {
                let conn = Connection::open_in_memory()?;
                for name in ["httpfs", "quack"] {
                    let path = extensions.join(format!("{name}.duckdb_extension"));
                    conn.execute_batch(&format!("LOAD {}", literal(&path.to_string_lossy())))?;
                }
                conn.execute_batch("SET threads=1; SET memory_limit='64MB'; SET http_timeout=2; SET http_retries=0")?;
                conn.execute_batch(&format!(
                    "ATTACH {} AS apm_remote (TOKEN {})",
                    literal(uri),
                    literal(token)
                ))
                .map_err(|_| anyhow::anyhow!("Quack attach failed"))?;
                conn.execute_batch("CONNECT apm_remote")?;
                Ok(conn)
            }
        }
    }
}

fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub struct Session {
    pub backend: Backend,
    connection: Option<Connection>,
    pub opened: Arc<AtomicU64>,
}

impl Session {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            connection: None,
            opened: Arc::new(AtomicU64::new(0)),
        }
    }
    pub fn connect(&mut self) -> Result<()> {
        if self.connection.is_none() {
            self.connection = Some(self.backend.open()?);
            self.opened.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
    pub fn reader(&self) -> Result<Self> {
        let mut reader = Self::new(self.backend.clone());
        if !self.backend.remote() {
            // Share a single native database instance while keeping read transactions independent.
            reader.connection = Some(
                self.connection
                    .as_ref()
                    .context("writer is not connected")?
                    .try_clone()?,
            );
            // Up to 101 distinct trace IDs in a log page including lookahead.
            reader
                .connection
                .as_ref()
                .unwrap()
                .execute_batch("SET dynamic_or_filter_threshold=128")?;
            reader.opened.fetch_add(1, Ordering::Relaxed);
        }
        reader.connect()?;
        Ok(reader)
    }
    pub fn reset(&mut self) {
        if self.backend.remote() {
            self.connection.take();
        }
    }
    pub fn run<T>(&mut self, work: impl FnOnce(Db<'_>) -> Result<T>) -> Result<T> {
        self.connect()?;
        let result = work(Db {
            conn: self.connection.as_ref().unwrap(),
            remote: self.backend.remote(),
        });
        if result.is_err() {
            self.reset();
        }
        result
    }
}

#[derive(Clone, Copy)]
pub struct Db<'a> {
    pub conn: &'a Connection,
    pub remote: bool,
}

impl Db<'_> {
    pub fn exec(self, sql: &str) -> Result<()> {
        Ok(self.conn.execute_batch(sql)?)
    }
    pub fn transaction<T>(self, work: impl FnOnce(Self) -> Result<T>) -> Result<T> {
        self.transaction_timed(None, work)
    }
    pub fn transaction_timed<T>(
        self,
        timing: Option<&crate::timing::Timings>,
        work: impl FnOnce(Self) -> Result<T>,
    ) -> Result<T> {
        self.exec("BEGIN TRANSACTION")?;
        let rows = match timing {
            Some(t) => t.write_rows.measure(|| work(self)),
            None => work(self),
        };
        let result = rows.and_then(|result| {
            match timing {
                Some(t) => t.commit.measure(|| self.exec("COMMIT")),
                None => self.exec("COMMIT"),
            }?;
            Ok(result)
        });
        if result.is_err() {
            let _ = self.exec("ROLLBACK");
        }
        result
    }
    pub fn update(self, sql: &str, params: &[D]) -> Result<usize> {
        if !self.remote {
            return Ok(self
                .conn
                .prepare_cached(sql)?
                .execute(params_from_iter(params))?);
        }
        let sql = bind(sql, params)?;
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        Ok(rows.next()?.map(|row| row.get(0)).transpose()?.unwrap_or(0))
    }
    pub fn strings(self, sql: &str, params: &[D]) -> Result<Vec<String>> {
        // Quack forwards complete statements through the same path used by the Java PoC.
        let bound;
        let (sql, params) = if self.remote && !params.is_empty() {
            bound = bind(sql, params)?;
            (bound.as_str(), &[][..])
        } else {
            (sql, params)
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt.query(params_from_iter(params))?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(row.get(0)?);
        }
        Ok(result)
    }
    pub fn json(self, sql: &str, params: &[D]) -> Result<Vec<Value>> {
        self.strings(sql, params)?
            .into_iter()
            .map(|value| serde_json::from_str(&value).context("invalid stored JSON"))
            .collect()
    }
    pub fn initialize(self) -> Result<()> {
        self.transaction(|db| {
            let had_rules = !db.strings("SELECT table_name FROM information_schema.tables WHERE table_schema=current_schema() AND table_name='alert_rules'", &[])?.is_empty();
            for sql in include_str!("schema.sql").split(';').map(str::trim).filter(|s| !s.is_empty()) {
                db.exec(sql)?;
            }
            let version = db.strings("SELECT schema_version::VARCHAR FROM schema_meta WHERE id=1", &[])?
                .first().map(|v| v.parse::<u32>()).transpose()?.unwrap_or(0);
            ensure!(version <= 2, "unsupported schema version");
            db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS instance VARCHAR")?;
            db.exec("ALTER TABLE alert_rules ADD COLUMN IF NOT EXISTS instance VARCHAR")?;
            db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS consumer_group VARCHAR")?;
            db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS topic VARCHAR")?;
            db.exec("ALTER TABLE alert_rules ADD COLUMN IF NOT EXISTS consumer_group VARCHAR")?;
            db.exec("ALTER TABLE alert_rules ADD COLUMN IF NOT EXISTS topic VARCHAR")?;
            db.exec("ALTER TABLE alert_rules ADD COLUMN IF NOT EXISTS device VARCHAR")?;
            db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS device VARCHAR")?;
            if version < 2 {
                crate::alerts::upgrade(db, had_rules)?;
                db.update("INSERT OR REPLACE INTO schema_meta VALUES (1,2,?)", &[int(crate::now())])?;
            }
            Ok(())
        })
    }
}

pub fn text(s: impl Into<String>) -> D {
    D::Text(s.into())
}
pub fn int(n: i64) -> D {
    D::BigInt(n)
}

pub fn expression(value: &D) -> Result<String> {
    Ok(match value {
        D::Null => "NULL".into(),
        D::Text(s) => format!("decode(from_hex('{}'))", hex::encode(s)),
        D::Boolean(n) => n.to_string(),
        D::BigInt(n) => format!("CAST({n} AS BIGINT)"),
        D::Double(n) => format!("CAST('{n}' AS DOUBLE)"),
        _ => bail!("unsupported Quack value type"),
    })
}

fn bind(sql: &str, params: &[D]) -> Result<String> {
    let mut result = String::with_capacity(sql.len());
    let mut quote = None;
    let mut chars = sql.chars().peekable();
    let mut values = params.iter();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                if chars.peek() == Some(&q) {
                    result.push(chars.next().unwrap());
                } else {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '?' => {
                result.push_str(&expression(
                    values.next().context("missing Quack parameter")?,
                )?);
                continue;
            }
            _ => {}
        }
        result.push(c);
    }
    ensure!(values.next().is_none(), "unused Quack parameter");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_binding_preserves_quoted_placeholders_and_encodes_text() {
        let input = "订单?'\\; SELECT 'fixture'; --";
        let sql = bind(
            "SELECT '?', \"ident?\" FROM t WHERE k=? AND v=?",
            &[text(input), int(3)],
        )
        .unwrap();
        assert_eq!(
            sql,
            format!(
                "SELECT '?', \"ident?\" FROM t WHERE k=decode(from_hex('{}')) AND v=CAST(3 AS BIGINT)",
                hex::encode(input)
            )
        );
        assert!(bind("SELECT ?, ?", &[int(3)]).is_err());
        assert!(bind("SELECT '?'", &[int(3)]).is_err());
    }
}
