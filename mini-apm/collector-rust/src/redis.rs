// The Contrib Redis receiver emits one unlabeled cumulative sum per counter and scrape.
// Pair only adjacent samples from the same series. Missing pairs remain NULL.
use crate::db::{Db, int, text};
use anyhow::Result;
use serde_json::{Value, json};

pub const HIT_RATE: &str = "redis_hit_rate";
pub const EVICTIONS: &str = "redis_evictions";

const INTERVALS: &str = r#"
WITH samples AS (
    SELECT instance,timestamp_ms,metric_name,
        CASE WHEN count(*)=1 THEN max(value) END AS counter,
        max(series_hash) AS series_id,
        max(metadata_json::JSON->>'startTimeUnixNano') AS started
    FROM otlp_metric_points
    WHERE service='infra.redis' AND timestamp_ms BETWEEN ? AND ? {instance}
      AND metric_name IN ('redis.keyspace.hits','redis.keyspace.misses','redis.keys.evicted')
      AND metric_type='sum' AND labels_json='{}' AND value>=0
      AND (metadata_json::JSON->>'aggregationTemporality')='cumulative'
      AND (metadata_json::JSON->>'monotonic')='true'
    GROUP BY instance,timestamp_ms,metric_name
), changes AS (
    SELECT instance,timestamp_ms,metric_name,lag(timestamp_ms) OVER w AS prior_ms,
        CASE WHEN timestamp_ms-lag(timestamp_ms) OVER w<=90000
            AND started=lag(started) OVER w AND series_id=lag(series_id) OVER w
            AND counter>=lag(counter) OVER w
        THEN counter-lag(counter) OVER w END AS delta
    FROM samples WINDOW w AS (PARTITION BY instance,metric_name ORDER BY timestamp_ms)
), paired AS (
    SELECT instance,timestamp_ms,
        max(delta) FILTER (metric_name='redis.keys.evicted') AS evictions,
        max(delta) FILTER (metric_name='redis.keyspace.hits') AS hits,
        max(delta) FILTER (metric_name='redis.keyspace.misses') AS misses,
        count(DISTINCT prior_ms) FILTER (metric_name<>'redis.keys.evicted') AS starts
    FROM changes GROUP BY instance,timestamp_ms
), intervals AS (
    SELECT instance,timestamp_ms,evictions,
        CASE WHEN starts=1 AND misses IS NOT NULL THEN hits END AS hits,
        CASE WHEN starts=1 AND hits IS NOT NULL THEN misses END AS misses
    FROM paired
)
"#;

const SUMMARY: &str = r#"
    SELECT instance,
        100.0*sum(hits)/nullif(sum(hits)+sum(misses),0) AS hit_rate,
        sum(evictions) AS evicted, sum(hits) AS total_hits, sum(misses) AS total_misses,
        first(hits ORDER BY timestamp_ms DESC) IS NOT NULL AS paired_latest,
        first(evictions ORDER BY timestamp_ms DESC) IS NOT NULL AS eviction_latest,
        max(timestamp_ms) AS last_ms
    FROM intervals GROUP BY instance
"#;

pub fn measurements(db: Db<'_>, from: i64, to: i64) -> Result<Vec<Value>> {
    let intervals = INTERVALS.replace("{instance}", "");
    db.json(
        &format!(
            r#"{intervals}
        SELECT json_object('service','infra.redis','instance',instance,
            'redis_hit_rate',CASE WHEN paired_latest THEN hit_rate END,
            'redis_evictions',CASE WHEN eviction_latest THEN evicted END)::VARCHAR
        FROM ({SUMMARY}) WHERE last_ms>=?"#
        ),
        &[int(from), int(to), int(to - 90_000)],
    )
}

pub fn window(db: Db<'_>, instance: &str, from: i64, to: i64) -> Result<Value> {
    let intervals = INTERVALS.replace("{instance}", "AND instance=?");
    let sql = format!(
        r#"{intervals}, summary AS ({SUMMARY}),
        recent AS (SELECT * FROM intervals ORDER BY timestamp_ms DESC LIMIT 20001)
        SELECT json_object('hits',total_hits,'misses',total_misses,'evictions',evicted,'hitRate',hit_rate,
            'lastMs',last_ms,'pairedLatest',paired_latest,'evictionLatest',eviction_latest,
            'points',(SELECT list(struct_pack(timestamp:=timestamp_ms,hits:=hits,misses:=misses,
                evictions:=evictions,hitRate:=100.0*hits/nullif(hits+misses,0)) ORDER BY timestamp_ms)
                FROM recent))::VARCHAR FROM summary"#
    );
    let rows = db.json(&sql, &[int(from), int(to), text(instance)])?;
    let mut result = rows
        .into_iter()
        .next()
        .unwrap_or_else(|| json!({"points":[]}));
    let points = result["points"]
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("expected Redis interval list"))?;
    let truncated = points.len() > 20_000;
    if truncated {
        points.remove(0);
    }
    result["truncated"] = json!(truncated);
    Ok(result)
}

// An explicit client-side target is required. Never infer a dependency from timing alone.
pub fn calls(db: Db<'_>, instance: &str, from: i64, to: i64) -> Result<Value> {
    let rows=db.json(r#"
        SELECT json_object('traceId',trace_id,'spanId',span_id,'service',service,'instance',instance,
            'startMicros',start_micros,'durationMicros',duration_micros,'error',error)::VARCHAR
        FROM spans WHERE start_micros BETWEEN ? AND ? AND kind='EXIT' AND component='db'
          AND (tags_json::JSON->>'db.system')='redis'
          AND (tags_json::JSON->>'mini_apm.redis.instance')=?
        ORDER BY duration_micros DESC,start_micros DESC,trace_id,span_id LIMIT 20
    "#,&[int(from.saturating_mul(1000)),int(to.saturating_mul(1000).saturating_add(999)),text(instance)])?;
    Ok(json!({"calls":rows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts;
    use duckdb::Connection;

    fn sample(
        db: Db<'_>,
        instance: &str,
        stamp: i64,
        start: i64,
        counters: [i64; 3],
    ) -> Result<()> {
        for (metric, count) in [
            "redis.keyspace.hits",
            "redis.keyspace.misses",
            "redis.keys.evicted",
        ]
        .into_iter()
        .zip(counters)
        {
            if count < 0 {
                continue;
            }
            let metadata = json!({"startTimeUnixNano":start.to_string(),"monotonic":true,"aggregationTemporality":"cumulative"});
            db.update("INSERT INTO otlp_metric_points VALUES ('infra.redis',?,'unknown',?,?,?,'sum',?,'{}','series',?) ON CONFLICT DO NOTHING",
                &[text(instance),int(stamp),int(stamp*1_000_000),text(metric),int(count),text(metadata.to_string())])?;
        }
        Ok(())
    }

    #[test]
    fn redis_windows_exclude_idle_reset_gap_and_unpaired_samples() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        sample(db, "a", 1000, 1, [100, 30, 5])?;
        sample(db, "a", 2000, 1, [100, 30, 5])?;
        assert!(window(db, "a", 0, 2000)?["hitRate"].is_null());
        sample(db, "a", 3000, 1, [101, 33, 6])?;
        sample(db, "a", 4000, 1, [110, 34, 8])?;
        let summary = window(db, "a", 1000, 4000)?;
        assert_eq!(summary["hitRate"], 100.0 * 10.0 / 14.0);
        assert_eq!(summary["evictions"], 3.0);
        assert!(measurements(db, 1000, 95001)?.is_empty());
        sample(db, "a", 5000, 1, [0, 0, 0])?;
        sample(db, "a", 6000, 2, [100, 100, 3])?;
        sample(db, "a", 7000, 2, [101, -1, 4])?;
        sample(db, "a", 8000, 2, [102, 101, 4])?;
        sample(db, "a", 99000, 2, [110, 109, 7])?;
        let broken = window(db, "a", 4000, 99000)?;
        assert!(broken["hitRate"].is_null());
        assert_eq!(broken["evictions"], 1.0);
        assert!(measurements(db, 1000, 99000)?[0][EVICTIONS].is_null());
        Ok(())
    }

    #[test]
    fn redis_alerts_replay_and_resolve_per_instance() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let now = crate::now();
        for instance in ["a", "b"] {
            sample(db, instance, now - 5000, 1, [0, 0, 0])?;
            sample(db, instance, now - 4000, 1, [1, 9, 1])?;
            sample(db, instance, now - 4000, 1, [1, 9, 1])?;
        }
        let rule = json!({"service":"infra.redis","id":"low","name":"low","metric":HIT_RATE,"threshold":90,"operator":"<"});
        alerts::upsert(db, alerts::Rule::parse(&rule)?)?;
        assert_eq!(alerts::evaluate(db)?["triggered"], 2);
        assert_eq!(alerts::evaluate(db)?["triggered"], 0);
        let events = alerts::list(db, 10, None, None)?;
        for event in events["events"].as_array().unwrap() {
            alerts::acknowledge(db, event["id"].as_str().unwrap())?;
        }
        sample(db, "a", now - 3000, 1, [1000, 9, 1])?;
        sample(db, "b", now - 3000, 1, [0, 0, 0])?;
        alerts::evaluate(db)?;
        assert_eq!(
            alerts::list(db, 10, Some("resolved"), None)?["events"][0]["instance"],
            "a"
        );
        assert_eq!(
            alerts::list(db, 10, Some("acknowledged"), None)?["events"][0]["instance"],
            "b"
        );
        alerts::delete(db, "low")?;
        let mut from = 0;
        let mut cursor = String::new();
        let mut phases = Vec::new();
        loop {
            let page = alerts::changes(db, "test", from, crate::now(), &cursor, 1)?;
            let event = &page["changes"][0];
            from = event["changedAtMs"].as_i64().unwrap();
            cursor = event["marker"].as_str().unwrap().to_owned();
            phases.push(event["status"].as_str().unwrap().to_owned());
            if page["hasMore"] != true {
                break;
            }
        }
        phases.sort();
        assert_eq!(phases, ["closed", "firing", "firing", "resolved"]);
        Ok(())
    }
}
