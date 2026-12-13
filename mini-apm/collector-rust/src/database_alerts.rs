//! Connection counts are levels. Only cumulative, non-monotonic sums from the
//! database receiver profiles are eligible; MySQL thread kinds are independent.
use crate::db::{Db, int};
use anyhow::Result;

pub fn service(metric: &str) -> Option<&'static str> {
    match metric {
        "db_pg_backends" => Some("infra.postgresql"),
        "db_mysql_connected" | "db_mysql_running" => Some("infra.mysql"),
        _ => None,
    }
}

pub fn evaluate(db: Db<'_>, now: i64) -> Result<usize> {
    let windows = db.strings(
        "SELECT max(window_minutes)::VARCHAR FROM alert_rules WHERE enabled AND starts_with(metric,'db_') HAVING count(*)>0",
        &[],
    )?;
    let Some(window) = windows.first() else {
        return Ok(0);
    };
    // Pre-filter targets before JSON parsing. Collapse duplicate millisecond samples
    // to an unknown reading instead of adding competing collectors together.
    let from = now - window.parse::<i64>()? * 60_000;
    let changes = db.strings(
        r#"MERGE INTO alert_events e USING (
          WITH watches AS (
            SELECT * FROM alert_rules WHERE enabled AND starts_with(metric,'db_')
          ), targets AS MATERIALIZED (
            SELECT row_number() OVER () AS target,service,instance,metric
            FROM (SELECT DISTINCT service,instance,metric FROM watches)
          ), samples AS (
            SELECT t.target,p.timestamp_ms,p.value,p.metric_type,
              json_extract_string(p.metadata_json,['$.unit','$.aggregationTemporality','$.monotonic']) AS meta
            FROM otlp_metric_points p JOIN targets t USING(service,instance)
            WHERE p.timestamp_ms BETWEEN ? AND ? AND p.metric_name IN ('postgresql.backends','mysql.threads')
              AND t.metric=CASE p.metric_name WHEN 'postgresql.backends' THEN 'db_pg_backends'
                   ELSE 'db_mysql_'||json_extract_string(p.labels_json,'$.kind') END
          ), readings AS (
            SELECT target,timestamp_ms,
              CASE WHEN count(*)=1 THEN max(CASE WHEN metric_type='sum'
                AND meta=['1','cumulative','false'] AND isfinite(value) AND value>=0
                AND value=floor(value) THEN value END) END AS reading
            FROM samples GROUP BY target,timestamp_ms
          ), peaks AS (
            SELECT w.id,max(r.reading) AS peak FROM readings r
            JOIN targets t USING(target) JOIN watches w USING(service,instance,metric)
            WHERE r.timestamp_ms >= ?-w.window_minutes*60000 GROUP BY w.id
            HAVING max(r.timestamp_ms)>=? AND first(r.reading ORDER BY r.timestamp_ms DESC) IS NOT NULL
          )
          SELECT w.*,p.peak,p.peak>w.threshold OR (w.operator='>=' AND p.peak=w.threshold) AS breach
          FROM watches w JOIN peaks p USING(id)
        ) x ON e.rule_id=x.id AND e.status IN ('firing','acknowledged')
        WHEN MATCHED AND NOT x.breach THEN UPDATE SET status='resolved',closed_at_ms=?
        WHEN NOT MATCHED AND x.breach THEN
          INSERT (id,rule_id,rule_name,service,instance,metric,actual_value,threshold,severity,
                  status,message,triggered_at_ms,window_minutes)
          VALUES ('evt-'||uuid()::VARCHAR,x.id,x.name,x.service,x.instance,x.metric,x.peak,x.threshold,
            x.severity,'firing',x.instance||' · '||x.metric||' · peak '||x.peak::VARCHAR||
            ' '||x.operator||' '||x.threshold::VARCHAR||' ('||x.window_minutes::VARCHAR||' min)',?,x.window_minutes)
        RETURNING merge_action"#,
        &[int(from), int(now), int(now), int(now - 90_000), int(now), int(now)],
    )?;
    Ok(changes.iter().filter(|action| *action == "INSERT").count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{Rule, upsert};
    use crate::db::text;
    use duckdb::Connection;
    use serde_json::json;

    #[test]
    fn peaks_are_scoped_by_target_kind_and_window() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        for (id, metric, window, op) in [
            ("short", "db_mysql_running", 1, ">="),
            ("long", "db_mysql_running", 5, ">"),
            ("sessions", "db_mysql_connected", 1, ">"),
            ("pg", "db_pg_backends", 1, ">="),
        ] {
            upsert(
                db,
                Rule::parse(
                    &json!({"id":id,"name":id,"service":service(metric),"metric":metric,
                "instance":"orders","windowMinutes":window,"operator":op,"threshold":5}),
                )?,
            )?;
        }
        let add = |ms: i64, kind: &str, count: i64, series: &str| {
            let pg = kind == "pg";
            db.update(
                r#"INSERT INTO otlp_metric_points VALUES (?,?,'unknown',?,?,?,'sum',?,?,?,
             '{"unit":"1","aggregationTemporality":"cumulative","monotonic":false}')"#,
                &[
                    text(if pg {
                        "infra.postgresql"
                    } else {
                        "infra.mysql"
                    }),
                    text("orders"),
                    int(ms),
                    int(ms * 1000000),
                    text(if pg {
                        "postgresql.backends"
                    } else {
                        "mysql.threads"
                    }),
                    int(count),
                    text(json!({"kind":kind}).to_string()),
                    text(series),
                ],
            )?;
            Ok::<_, anyhow::Error>(())
        };
        add(900000, "running", 9, "r")?;
        add(940000, "running", 5, "r")?;
        add(950000, "created", 500, "c")?;
        add(990000, "connected", 5, "x")?;
        add(990000, "pg", 6, "p")?;
        add(1000001, "connected", 100, "x")?;
        let states = || {
            db.strings("SELECT rule_id||':'||status||':'||actual_value::INTEGER FROM alert_events ORDER BY rule_id",&[])
        };
        assert_eq!(evaluate(db, 1000000)?, 3);
        assert_eq!(
            states()?,
            ["long:firing:9", "pg:firing:6", "short:firing:5"]
        );
        db.exec("UPDATE alert_events SET status='acknowledged' WHERE rule_id='long'")?;
        assert_eq!(evaluate(db, 1000000)?, 0);
        // A low but stale point, invalid metadata and duplicate latest samples must not recover.
        add(1100000, "running", 1, "r")?;
        add(1195000, "pg", 0, "p")?;
        add(1195000, "pg", 1, "q")?;
        add(1199000, "connected", 11, "x")?;
        db.exec("UPDATE otlp_metric_points SET metadata_json='{}' WHERE timestamp_ms=1199000")?;
        assert_eq!(evaluate(db, 1200000)?, 0);
        assert_eq!(
            states()?,
            ["long:acknowledged:9", "pg:firing:6", "short:firing:5"]
        );
        add(1300000, "running", 1, "r")?;
        add(1300000, "pg", 1, "p")?;
        add(1300000, "connected", 7, "x")?;
        assert_eq!(evaluate(db, 1300000)?, 1);
        assert_eq!(
            states()?,
            [
                "long:resolved:9",
                "pg:resolved:6",
                "sessions:firing:7",
                "short:resolved:5"
            ]
        );
        Ok(())
    }
}
