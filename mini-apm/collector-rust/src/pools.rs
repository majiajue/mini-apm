//! Only slow or failed Hikari borrows with a sampled parent have a span.
//! Interval metrics include untraced checkouts, so the two counts can differ.
use crate::db::{Db, int, text};
use crate::queries::{self, Query};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};

pub const TIMEOUTS: &str = "hikari_timeouts";
type Cursor = (i64, i64, String, String);

pub struct Waits {
    service: String,
    instance: String,
    pool: String,
    from: i64,
    to: i64,
    timeouts: bool,
    after: Option<Cursor>,
    limit: usize,
}

impl Waits {
    pub fn parse(q: &Query) -> Result<Self> {
        let (from, to) = queries::time_window(q)?;
        let pool = queries::option(q, "pool").context("pool required")?;
        ensure!(
            pool.len() <= 64
                && pool.as_bytes()[0].is_ascii_alphanumeric()
                && pool
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid pool"
        );
        let after = queries::option(q, "cursor")
            .map(|s| -> Result<Cursor> {
                ensure!(s.len() <= 512, "invalid cursor");
                let c: Cursor = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?;
                ensure!(
                    crate::ingest::hex_id(&c.2, 32) && crate::ingest::hex_id(&c.3, 16),
                    "invalid cursor"
                );
                Ok(c)
            })
            .transpose()
            .context("invalid cursor")?;
        Ok(Self {
            service: queries::option(q, "service")
                .context("service required")?
                .to_owned(),
            instance: queries::option(q, "instance")
                .context("instance required")?
                .to_owned(),
            pool: pool.into(),
            from,
            to,
            after,
            timeouts: queries::option(q, "timeouts")
                .unwrap_or("false")
                .parse()
                .context("invalid timeouts")?,
            limit: queries::limit(q, 25, 1, 100)?,
        })
    }

    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let mut params = vec![
            text(self.service),
            text(self.instance),
            int(self.to.saturating_mul(1000)),
            int(self.from.saturating_mul(1000)),
            int(self.to.saturating_mul(1000)),
            text(self.pool),
        ];
        let mut sql = String::from(
            r#"WITH waits AS (
            SELECT trace_id,span_id,service,instance,start_micros,duration_micros,error,
              json_extract_string(tags_json,'$."pool.timeout"')='true' AS timed_out
            FROM spans WHERE service=? AND instance=? AND component='hikari' AND kind='EXIT'
              AND start_micros<=? AND duration_micros>=0
              AND start_micros::HUGEINT+duration_micros BETWEEN ? AND ?
              AND json_extract_string(tags_json,'$."pool.name"')=?
            ) SELECT json_object('service',service,'instance',instance,'traceId',trace_id,'spanId',span_id,
              'startMicros',start_micros,'durationMicros',duration_micros,'error',error,'timeout',timed_out)::VARCHAR
              FROM waits WHERE true"#,
        );
        if self.timeouts {
            sql.push_str(" AND timed_out");
        }
        if let Some((duration, start, trace, span)) = self.after {
            sql.push_str(" AND (duration_micros,start_micros,trace_id,span_id)<(?,?,?,?)");
            params.extend([int(duration), int(start), text(trace), text(span)]);
        }
        sql.push_str(
            " ORDER BY duration_micros DESC,start_micros DESC,trace_id DESC,span_id DESC LIMIT ?",
        );
        params.push(int(self.limit as i64 + 1));
        let mut calls = db.json(&sql, &params)?;
        let more = calls.len() > self.limit;
        calls.truncate(self.limit);
        let next = if more {
            let last = &calls[self.limit - 1];
            Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&[
                &last["durationMicros"],
                &last["startMicros"],
                &last["traceId"],
                &last["spanId"],
            ])?))
        } else {
            None
        };
        Ok(json!({"calls":calls,"hasMore":more,"nextCursor":next}))
    }
}
