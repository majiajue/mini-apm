//! Offline export and immutable, tenant-scoped partition snapshots. Never discover
//! archives across tenants. A completed manifest publishes the new directory.
use crate::{db::Db, log_search::Search, queries::Query};
use anyhow::{Context, Result, ensure};
use duckdb::{AccessMode, Config, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder},
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) const HOUR: i64 = 3_600_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Part {
    pub hour: i64,
    pub rows: i64,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Byte lengths of equal-duration shards. Empty for legacy/small hours.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slices: Vec<u64>,
}

pub(crate) fn sql_path(path: &Path) -> Result<String> {
    let name = path.to_str().context("non UTF-8 archive path")?;
    ensure!(
        !name.contains(['*', '?', '[', ']']),
        "archive path contains glob characters"
    );
    Ok(format!("'{}'", name.replace('\'', "''")))
}

fn part_path(folder: &Path, hour: i64) -> PathBuf {
    folder.join(format!("hour-{hour}.parquet"))
}

impl Part {
    pub fn paths(&self, folder: &Path) -> Result<Vec<PathBuf>> {
        if let Some(id) = &self.generation {
            ensure!(crate::ingest::hex_id(id, 32), "invalid archive generation");
            if !self.slices.is_empty() {
                ensure!(self.slices.len() <= 12, "invalid shard count");
                return Ok((0..self.slices.len())
                    .map(|i| folder.join(format!("hour-{}-{id}-{i}.parquet", self.hour)))
                    .collect());
            }
            Ok(vec![
                folder.join(format!("hour-{}-{id}.parquet", self.hour)),
            ])
        } else {
            ensure!(self.slices.is_empty(), "missing generation");
            Ok(vec![part_path(folder, self.hour)])
        }
    }
    pub fn source(&self, folder: &Path) -> Result<String> {
        let paths = self
            .paths(folder)?
            .iter()
            .map(|p| sql_path(p))
            .collect::<Result<Vec<_>>>()?;
        Ok(format!(
            "read_parquet([{}],hive_partitioning=false)",
            paths.join(",")
        ))
    }
}

/// One immutable snapshot per tenant. Paths are derived from the authenticated
/// tenant and numeric hours only, never taken from filters or manifest strings.
#[derive(Default)]
pub struct Archive {
    parts: std::collections::BTreeMap<i64, Vec<String>>,
    rows: u64,
    bytes: u64,
    compression: std::sync::OnceLock<Value>,
    pub manifest: Vec<Part>,
}

impl Archive {
    pub fn open(folder: &Path) -> Result<Self> {
        let path = folder.join("manifest.json");
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_file() && meta.len() <= 4 * 1024 * 1024,
            "invalid archive manifest"
        );
        let manifest: Vec<Part> = serde_json::from_slice(&fs::read(path)?)?;

        let mut archive = Self::default();
        for part in &manifest {
            ensure!(
                (0..=253402300799999 / HOUR).contains(&part.hour) && part.rows > 0,
                "invalid partition hour or count"
            );
            let mut paths = Vec::new();
            let mut size = 0u64;
            for (i, path) in part.paths(folder)?.into_iter().enumerate() {
                paths.push(sql_path(&path)?);
                let meta = fs::symlink_metadata(&path)?;
                ensure!(
                    meta.is_file()
                        && meta.len() == part.slices.get(i).copied().unwrap_or(part.bytes),
                    "invalid partition"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    ensure!(meta.nlink() == 1, "shared archive partition");
                }
                size = size
                    .checked_add(meta.len())
                    .context("invalid partition size")?;
            }
            ensure!(size == part.bytes, "partition size mismatch");
            archive.bytes = archive
                .bytes
                .checked_add(size)
                .context("invalid archive size")?;
            archive.rows = archive
                .rows
                .checked_add(part.rows as u64)
                .context("invalid archive row count")?;
            ensure!(
                archive.parts.insert(part.hour, paths).is_none(),
                "duplicate archive hour"
            );
        }
        archive.manifest = manifest;
        Ok(archive)
    }

    pub fn status(&self) -> Value {
        serde_json::json!({"partitions":self.parts.len(),"rows":self.rows,"bytes":self.bytes})
    }

    // Bound dashboard work to footers of the newest twelve files per
    // immutable snapshot, including externally produced legacy archives.
    pub fn compression(&self, db: Db<'_>) -> Result<Value> {
        if let Some(v) = self.compression.get() {
            return Ok(v.clone());
        }
        let files: Vec<_> = self
            .parts
            .values()
            .rev()
            .flatten()
            .take(12)
            .cloned()
            .collect();
        if files.is_empty() {
            return Ok(Value::Null);
        }
        let (raw,packed):(i64,i64)=db.conn.query_row(
            &format!("SELECT sum(total_uncompressed_size)::BIGINT,sum(total_compressed_size)::BIGINT FROM parquet_metadata([{}])",files.join(",")),
            [],|row|Ok((row.get(0)?,row.get(1)?)))?;
        let v =
            serde_json::json!({"rawBytes":raw,"compressedBytes":packed,"sampleFiles":files.len()});
        let _ = self.compression.set(v.clone());
        Ok(v)
    }

    pub fn last_hour(&self) -> Option<i64> {
        self.parts.keys().next_back().copied()
    }

    pub fn scan(&self, from: i64, to: i64) -> Option<String> {
        self.scan_minutes(from, to, None)
    }

    pub fn scan_minutes(
        &self,
        from: i64,
        to: i64,
        minutes: Option<&[(i64, i64)]>,
    ) -> Option<String> {
        if from > to {
            return None;
        }
        let paths: Vec<_> = self
            .parts
            .range(from / HOUR..=to / HOUR)
            .flat_map(|(&hour, v)| {
                let edge = move |i: usize| hour * HOUR + HOUR * i as i64 / v.len() as i64;
                v.iter()
                    .enumerate()
                    .filter(move |(i, _)| {
                        edge(*i) <= to
                            && edge(*i + 1) > from
                            && minutes.is_none_or(|runs| {
                                runs.iter().any(|&(a, b)| a < edge(*i + 1) && b >= edge(*i))
                            })
                    })
                    .map(|(_, p)| p.as_str())
            })
            .collect();
        (!paths.is_empty()).then(|| {
            format!(
                "read_parquet([{}],hive_partitioning=false)",
                paths.join(",")
            )
        })
    }
}

fn export(input: &Path, folder: &Path, from: i64, to: i64) -> Result<()> {
    ensure!(
        from >= 0 && from < to && to <= 253402300800000 && from % HOUR == 0 && to % HOUR == 0,
        "expected whole UTC hours [fromMs,toMs)"
    );
    let mut wal = input.as_os_str().to_owned();
    wal.push(".wal");
    ensure!(
        input.is_file() && !Path::new(&wal).try_exists()?,
        "use a closed, checkpointed database"
    );
    let conn =
        Connection::open_with_flags(input, Config::default().access_mode(AccessMode::ReadOnly)?)?;
    conn.execute_batch("SET threads=2; SET memory_limit='256MB'")?;
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)?;
    let folder = folder.canonicalize()?;
    let mut manifest = Vec::new();
    for hour in from / HOUR..to / HOUR {
        let path = part_path(&folder, hour);
        let target = sql_path(&path)?;
        let condition = format!(
            "timestamp_ms >= {} AND timestamp_ms < {}",
            hour * HOUR,
            (hour + 1) * HOUR
        );
        let rows: i64 = conn.query_row(
            &format!("SELECT count(*) FROM application_logs WHERE {condition}"),
            [],
            |r| r.get(0),
        )?;
        if rows == 0 {
            continue;
        }
        conn.execute_batch(&format!("COPY (SELECT * FROM application_logs WHERE {condition}) TO {target} (FORMAT PARQUET, COMPRESSION ZSTD, ROW_GROUP_SIZE 32768)"))?;
        let saved: i64 = conn.query_row(
            &format!("SELECT count(*) FROM read_parquet({target}) WHERE {condition}"),
            [],
            |r| r.get(0),
        )?;
        ensure!(saved == rows, "partition count mismatch");
        manifest.push(Part {
            generation: None,
            slices: Vec::new(),
            hour,
            rows,
            bytes: fs::metadata(path)?.len(),
        });
    }
    ensure!(!manifest.is_empty(), "no application logs in range");
    let pending = folder.join("manifest.partial");
    fs::write(&pending, serde_json::to_vec_pretty(&manifest)?)?;
    fs::rename(pending, folder.join("manifest.json"))?;
    println!(
        "{}",
        serde_json::json!({"partitions":manifest.len(),"rows":manifest.iter().map(|p|p.rows).sum::<i64>(),"bytes":manifest.iter().map(|p|p.bytes).sum::<u64>()})
    );
    Ok(())
}

fn read(folder: &Path, mut query: Query) -> Result<Value> {
    let folder = folder.canonicalize()?;
    ensure!(
        query.contains_key("fromMs") && query.contains_key("toMs"),
        "fromMs and toMs required"
    );
    ensure!(
        query.get("kind").is_none_or(|v| v == "application"),
        "archive holds only application logs"
    );
    query.insert("kind".into(), "application".into());
    let archive = Archive::open(&folder)?;
    let search = Search::parse(query)?;
    let conn = Connection::open_in_memory()?;
    conn.execute_batch("SET threads=2; SET memory_limit='256MB'")?;
    let db = Db {
        conn: &conn,
        remote: false,
    };
    db.exec(include_str!("schema.sql"))?;
    crate::log_search::EmptyRanges::new(archive).search(db, search)
}

pub fn run(args: &[String]) -> Result<()> {
    match args {
        [cmd, db, folder, from, to] if cmd == "archive-logs" => {
            export(Path::new(db), Path::new(folder), from.parse()?, to.parse()?)
        }
        [cmd, folder] if cmd == "search-archive" => {
            let mut bytes = Vec::new();
            std::io::stdin().take(16385).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 16384, "filters too large");
            println!(
                "{}",
                read(Path::new(folder), crate::log_search::filters(&bytes)?)?
            );
            Ok(())
        }
        _ => anyhow::bail!(
            "archive-logs DATABASE NEW_DIR FROM_MS TO_MS | search-archive DIR < filters.json"
        ),
    }
}
