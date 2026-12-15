//! Auto-tiered databases use a single writer and an unindexed log table.
//! A bounded Bloom filter can only prove absence. A possible hit (including
//! any bit left by rollback or archival) is checked against exact event IDs.
use crate::db::Db;
use anyhow::{Context, Result, ensure};
use duckdb::arrow::array::StringArray;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Default)]
pub struct Keys(Vec<u64>);

impl Keys {
    pub fn prepare(db: Db<'_>, managed: bool) -> Result<Self> {
        if db.remote {
            return Ok(Self::default());
        }
        let indexed = !db
            .strings(
                "SELECT 'pk' FROM duckdb_constraints()
             WHERE database_name=current_database() AND schema_name=current_schema()
             AND table_name='application_logs' AND constraint_type='PRIMARY KEY'",
                &[],
            )?
            .is_empty();
        if indexed && !managed {
            return Ok(Self::default());
        }
        if indexed {
            // DuckDB can fault in the entire string ART during DELETE, even
            // for a narrow range. Convert once, atomically, before serving.
            db.transaction(|db| {
                let schema = include_str!("schema.sql").split(';')
                    .find(|sql| sql.trim_start().starts_with("CREATE TABLE IF NOT EXISTS application_logs ("))
                    .context("missing application log schema")?
                    .replace("IF NOT EXISTS application_logs", "tiered_log_copy")
                    .replace("event_id VARCHAR PRIMARY KEY", "event_id VARCHAR NOT NULL");
                db.exec(&schema)?;
                check_columns(db, "tiered_log_copy")?;
                db.exec("INSERT INTO tiered_log_copy SELECT * FROM application_logs")?;
                let same: bool = db.conn.query_row(
                    "SELECT (SELECT count(*) FROM application_logs)=(SELECT count(*) FROM tiered_log_copy)",
                    [], |r| r.get(0)
                )?;
                ensure!(same, "log table conversion count mismatch");
                db.exec("DROP TABLE application_logs; ALTER TABLE tiered_log_copy RENAME TO application_logs")
            })?;
        }
        Ok(Self(vec![0; 1 << 21]))
    }

    // The conversion above must commit before another reader starts scanning.
    pub fn populate(mut self, db: Db<'_>) -> Result<Self> {
        if self.indexed() {
            return Ok(self);
        }
        let mut stmt = db.conn.prepare("SELECT event_id FROM application_logs")?;
        for batch in stmt.stream_arrow([])? {
            let batch = batch?;
            let ids = batch
                .column(0)
                .as_any()
                .downcast_ref::<StringArray>()
                .context("expected event IDs")?;
            for i in 0..batch.num_rows() {
                self.record(ids.value(i));
            }
        }
        Ok(self)
    }
    pub fn indexed(&self) -> bool {
        self.0.is_empty()
    }
    pub fn record(&mut self, id: &str) -> bool {
        let mut hash = DefaultHasher::new();
        id.hash(&mut hash);
        let h = hash.finish();
        let mut x = h as usize;
        let step = ((h >> 32) as usize) | 1;
        let mut maybe = true;
        for _ in 0..8 {
            let mask = 1u64 << (x & 63);
            let word = (x >> 6) & (self.0.len() - 1);
            maybe &= self.0[word] & mask != 0;
            self.0[word] |= mask;
            x = x.wrapping_add(step);
        }
        maybe
    }
}

// Both the hot table and each Parquet generation are read in column order.
pub fn check_columns(db: Db<'_>, source: &str) -> Result<()> {
    let columns = |table: &str| {
        db.strings(
            &format!(
                "SELECT column_name || '/' || column_type FROM (DESCRIBE SELECT * FROM {table})"
            ),
            &[],
        )
    };
    ensure!(
        columns(source)? == columns("application_logs")?,
        "unexpected log schema"
    );
    Ok(())
}
