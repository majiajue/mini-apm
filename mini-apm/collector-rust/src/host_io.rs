//! Device counters stay in the OTLP table. The console and alert evaluator
//! use the same interval boundaries, reset checks and device identity.
use crate::db::{Db, int, text};
use crate::queries::{Query, limit, option, time_window};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const METRICS: &[&str] = &[
    "host_disk_read_ms",
    "host_disk_write_ms",
    "host_disk_read_mib_s",
    "host_disk_write_mib_s",
    "host_net_receive_mib_s",
    "host_net_transmit_mib_s",
];

// Parse labels and metadata once each. Apply the exact device filter
// before decoding metadata, including for multi-device alert evaluation.
const RATES: &str = r#"
WITH labeled AS (
    SELECT instance,timestamp_ms,time_nanos,metric_name,series_hash,value,metric_type,
        json_extract_string(labels_json,['device','direction']) AS labels,metadata_json
    FROM otlp_metric_points WHERE service='infra.host' AND timestamp_ms BETWEEN ? AND ?
      AND metric_name IN ('system.disk.io','system.disk.operations','system.disk.operation_time',
                          'system.network.io','system.network.errors','system.network.dropped')
      {instance}
), selected AS MATERIALIZED (
    SELECT * EXCLUDE(labels),labels[1] AS device,labels[2] AS direction
    FROM labeled WHERE device<>'' AND (
       (starts_with(metric_name,'system.disk.') AND direction IN ('read','write')) OR
       (starts_with(metric_name,'system.network.') AND direction IN ('receive','transmit'))
    ) {device}
), counters AS (
    SELECT * EXCLUDE(metadata_json),json_extract_string(metadata_json,
        ['startTimeUnixNano','scope','unit','monotonic','aggregationTemporality']) AS meta
    FROM selected
), raw AS (
    SELECT * EXCLUDE(meta),meta[1] AS started,meta[2] AS scope,
        metric_type='sum' AND value>=0 AND meta[4]='true' AND meta[5]='cumulative'
          AND meta[3]=CASE metric_name
            WHEN 'system.disk.operations' THEN '{operations}'
            WHEN 'system.disk.operation_time' THEN 's'
            WHEN 'system.network.errors' THEN '{errors}'
            WHEN 'system.network.dropped' THEN '{packets}' ELSE 'By' END AS valid
    FROM counters
), samples AS (
    SELECT instance,device,direction,metric_name,timestamp_ms,time_nanos,
        CASE WHEN count(*)=1 AND bool_and(valid) THEN max(value) END AS counter,
        max(series_hash) AS series_id,max(started) AS started,max(scope) AS scope
    FROM raw
    GROUP BY instance,device,direction,metric_name,timestamp_ms,time_nanos
), adjacent AS (
    SELECT *,lag(time_nanos) OVER w AS prior,
        CASE WHEN started=lag(started) OVER w AND series_id=lag(series_id) OVER w
          AND counter>=lag(counter) OVER w THEN counter-lag(counter) OVER w END AS delta
    FROM samples WINDOW w AS (PARTITION BY instance,device,direction,metric_name ORDER BY time_nanos)
), per_second AS (
    SELECT *,CASE WHEN time_nanos-prior BETWEEN 1 AND 90000000000
         THEN delta*1e9/(time_nanos-prior) END AS rate
    FROM adjacent WHERE timestamp_ms>=?
), rates AS (
    SELECT instance,device,direction,time_nanos,timestamp_ms,
       max(rate) FILTER (metric_name IN ('system.disk.io','system.network.io')) AS bytes_sec,
       max(rate) FILTER (metric_name='system.disk.operations') AS iops,
       CASE WHEN count(DISTINCT (prior,started,scope)) FILTER (
                 metric_name IN ('system.disk.operations','system.disk.operation_time'))=1
            THEN 1000*max(rate) FILTER (metric_name='system.disk.operation_time') /
                 nullif(max(rate) FILTER (metric_name='system.disk.operations'),0) END AS latency,
       max(rate) FILTER (metric_name='system.network.errors') AS errors_sec,
       max(rate) FILTER (metric_name='system.network.dropped') AS drops_sec
    FROM per_second GROUP BY instance,device,direction,time_nanos,timestamp_ms
)
"#;

pub struct Window {
    instance: String,
    disk: bool,
    from: i64,
    to: i64,
    device: Option<String>,
    search: String,
    after: String,
    limit: usize,
}

impl Window {
    pub fn parse(q: &Query) -> Result<Self> {
        let (from, to) = time_window(q)?;
        let disk = match option(q, "kind") {
            Some("disk") => true,
            Some("network") => false,
            _ => anyhow::bail!("kind must be disk or network"),
        };
        let device = option(q, "device").map(str::to_owned);
        ensure!(
            device.is_none() || (!q.contains_key("after") && !q.contains_key("q")),
            "device detail does not accept list filters"
        );
        Ok(Self {
            instance: option(q, "instance")
                .context("instance required")?
                .to_owned(),
            disk,
            from,
            to,
            device,
            search: option(q, "q").unwrap_or_default().to_owned(),
            after: option(q, "after").unwrap_or_default().to_owned(),
            limit: limit(q, 25, 1, 100)?,
        })
    }

    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let Some(device) = self.device else {
            let metric = if self.disk {
                "system.disk.io"
            } else {
                "system.network.io"
            };
            let mut rows = db.json(
                r#"
               WITH series AS (
                 SELECT labels_json,max(timestamp_ms) AS last_sample
                 FROM otlp_metric_points WHERE service='infra.host' AND instance=?
                   AND timestamp_ms BETWEEN ? AND ? AND metric_name=? AND metric_type='sum'
                 GROUP BY labels_json
               ), devices AS (
                 SELECT labels_json::JSON->>'device' AS device,max(last_sample) AS last_ms FROM series
                 GROUP BY device
               )
               SELECT json_object('device',device,'lastMs',last_ms)::VARCHAR
               FROM devices WHERE device>? AND contains(lower(device),lower(?))
               ORDER BY device LIMIT ?
            "#,
                &[
                    text(self.instance),
                    int(self.from),
                    int(self.to),
                    text(metric),
                    text(self.after),
                    text(self.search),
                    int(self.limit as i64 + 1),
                ],
            )?;
            let more = rows.len() > self.limit;
            rows.truncate(self.limit);
            return Ok(json!({"devices":rows,"hasMore":more}));
        };
        let directions = if self.disk {
            "('read','write')"
        } else {
            "('receive','transmit')"
        };
        // Discard unrelated labels cheaply. Escaped JSON may not contain
        // the literal device, so always pass it through to the exact match.
        let rates = RATES
            .replace(
                "{instance}",
                "AND instance=? AND (contains(labels_json,?) OR contains(labels_json,chr(92)))",
            )
            .replace(
                "{device}",
                &format!("AND device=? AND direction IN {directions}"),
            );
        let sql = format!(
            r#"{rates}
          SELECT json_object('timestamp',timestamp_ms,'values',list(struct_pack(direction:=direction,
            bytesPerSec:=bytes_sec,iops:=iops,latencyMs:=latency,
            errorsPerSec:=errors_sec,dropsPerSec:=drops_sec) ORDER BY direction))::VARCHAR
          FROM rates GROUP BY time_nanos,timestamp_ms ORDER BY time_nanos DESC LIMIT 3001"#
        );
        let mut rows = db.json(
            &sql,
            &[
                int(self.from.saturating_sub(90000)),
                int(self.to),
                text(self.instance),
                text(&device),
                text(&device),
                int(self.from),
            ],
        )?;
        let more = rows.len() > 3000;
        rows.truncate(3000);
        rows.reverse();
        Ok(json!({"points":rows,"truncated":more,"toMs":self.to,"device":device}))
    }
}

pub fn evaluate(db: Db<'_>, now: i64) -> Result<usize> {
    let minutes=db.strings("SELECT max(window_minutes)::VARCHAR FROM alert_rules WHERE enabled AND starts_with(metric,'host_') HAVING count(*)>0",&[])?;
    let Some(window) = minutes.first() else {
        return Ok(0);
    };
    let from = now - window.parse::<i64>()? * 60000;
    let rates = RATES
        .replace(
            "{instance}",
            "AND instance IN (SELECT instance FROM watches)",
        )
        .replace(
            "{device}",
            "AND (instance,device,direction) IN (SELECT (instance,device,direction) FROM watches)",
        );
    let sql = format!(
        r#"
      MERGE INTO alert_events e USING (
        WITH watches AS (
          SELECT *,split_part(metric,'_',3) AS direction FROM alert_rules
          WHERE enabled AND starts_with(metric,'host_')
        ), observations AS (
          {rates}
          SELECT w.id,r.timestamp_ms,r.time_nanos,
            CASE WHEN ends_with(w.metric,'_ms') THEN r.latency ELSE r.bytes_sec/1048576 END AS reading
          FROM rates r JOIN watches w USING(instance,device,direction)
          WHERE r.timestamp_ms>=?-w.window_minutes*60000
        ), peaks AS (
          SELECT id,max(reading) AS peak FROM observations GROUP BY id
          HAVING max(timestamp_ms)>=? AND first(reading ORDER BY time_nanos DESC) IS NOT NULL
        )
        SELECT w.*,p.peak,p.peak>w.threshold OR (w.operator='>=' AND p.peak=w.threshold) AS breach
        FROM watches w JOIN peaks p USING(id)
      ) x ON e.rule_id=x.id AND e.status IN ('firing','acknowledged')
      WHEN MATCHED AND NOT x.breach THEN UPDATE SET status='resolved',closed_at_ms=?
      WHEN NOT MATCHED AND x.breach THEN
        INSERT (id,rule_id,rule_name,service,instance,device,metric,actual_value,threshold,severity,
                status,message,triggered_at_ms,window_minutes)
        VALUES ('evt-'||uuid()::VARCHAR,x.id,x.name,x.service,x.instance,x.device,x.metric,x.peak,x.threshold,
          x.severity,'firing',x.device||' · '||x.direction||' · '||round(x.peak,3)::VARCHAR||
          CASE WHEN ends_with(x.metric,'_ms') THEN ' ms' ELSE ' MiB/s' END,?,x.window_minutes)
      RETURNING merge_action
    "#
    );
    let changes = db.strings(
        &sql,
        &[
            int(from - 90000),
            int(now),
            int(from),
            int(now),
            int(now - 90000),
            int(now),
            int(now),
        ],
    )?;
    Ok(changes.iter().filter(|a| *a == "INSERT").count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts;
    use duckdb::Connection;

    fn sample(db: Db<'_>, time: i64, boot: i64, values: [i64; 3]) -> Result<()> {
        for ((metric, unit), v) in [
            ("io", "By"),
            ("operations", "{operations}"),
            ("operation_time", "s"),
        ]
        .into_iter()
        .zip(values)
        {
            if v < 0 {
                continue;
            }
            let metadata = json!({"unit":unit,"scope":["host","1"],"aggregationTemporality":"cumulative","monotonic":true,"startTimeUnixNano":boot.to_string()});
            db.update(
                r#"INSERT INTO otlp_metric_points VALUES ('infra.host','A','',?,?,?,'sum',?,
              '{"device":"sda","direction":"write"}','series',?) ON CONFLICT DO NOTHING"#,
                &[
                    int(time),
                    int(time * 1_000_000),
                    text(format!("system.disk.{metric}")),
                    int(v),
                    text(metadata.to_string()),
                ],
            )?;
        }
        Ok(())
    }

    #[test]
    fn escaped_device_and_similar_labels_match_exactly_in_details_and_alerts() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let device = r#"盘'?"\_%"#;
        let labels = json!({"device":device, "direction":"write"})
            .to_string()
            .replace('盘', r"\u76d8");
        assert!(!labels.contains(device));
        for (ms, value) in [(1000, 0), (2000, 1048576)] {
            sample(db, ms, 1, [value, 10, 2])?;
        }
        db.update(
            "UPDATE otlp_metric_points SET labels_json=?",
            &[text(labels)],
        )?;
        db.update(
            "INSERT INTO otlp_metric_points SELECT service,instance,language,timestamp_ms,time_nanos,
              metric_name,metric_type,value*4,?,'other',metadata_json FROM otlp_metric_points",
            &[text(json!({"device":format!("{device}0"), "direction":"write"}).to_string())],
        )?;
        let rule = json!({"name":"exact","service":"infra.host","instance":"A","device":device,
            "metric":"host_disk_write_mib_s","operator":">=","threshold":1,"windowMinutes":1});
        alerts::upsert(db, alerts::Rule::parse(&rule)?)?;
        let query = Query::from([
            ("instance".into(), "A".into()),
            ("kind".into(), "disk".into()),
            ("device".into(), device.into()),
            ("fromMs".into(), "2000".into()),
            ("toMs".into(), "2000".into()),
        ]);
        let detail = Window::parse(&query)?.load(db)?;
        assert_eq!(detail["points"][0]["values"][0]["bytesPerSec"], 1048576.0);
        assert_eq!(evaluate(db, 2000)?, 1);
        assert_eq!(
            db.strings("SELECT device FROM alert_events WHERE actual_value=1", &[])?,
            [device]
        );
        Ok(())
    }

    #[test]
    fn disk_resets_mismatched_endpoints_idle_and_stale_alerts() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let rule = json!({"name":"disk","service":"infra.host","instance":"A","device":"sda","metric":"host_disk_write_ms","operator":">","threshold":50,"windowMinutes":1});
        alerts::upsert(db, alerts::Rule::parse(&rule)?)?;
        let mut q = Query::from([
            ("instance".into(), "A".into()),
            ("kind".into(), "disk".into()),
            ("fromMs".into(), "3000".into()),
            ("toMs".into(), "200000".into()),
        ]);
        sample(db, 3000, 1, [1024, 12, 3])?;
        sample(db, 1000, 1, [0, 2, 2])?;
        sample(db, 3000, 1, [1024, 12, 3])?;
        assert_eq!(Window::parse(&q)?.load(db)?["devices"][0]["device"], "sda");
        q.insert("device".into(), "sda".into());
        let first = Window::parse(&q)?.load(db)?;
        let point = &first["points"][0]["values"][0];
        assert_eq!(point["bytesPerSec"], 512.0);
        assert_eq!(point["iops"], 5.0);
        assert_eq!(point["latencyMs"], 100.0);
        assert_eq!(evaluate(db, 3000)?, 1);
        assert_eq!(evaluate(db, 3000)?, 0);
        sample(db, 4000, 1, [1024, 12, 3])?;
        sample(db, 5000, 1, [10, 2, 1])?;
        sample(db, 6000, 2, [11, 3, 2])?;
        sample(db, 7000, 2, [12, 4, -1])?;
        sample(db, 8000, 2, [13, 5, 3])?;
        sample(db, 101000, 2, [14, 6, 4])?;
        let result = Window::parse(&q)?.load(db)?;
        let points = result["points"].as_array().unwrap();
        assert_eq!(points.len(), 7);
        for p in &points[1..] {
            assert!(p["values"][0]["latencyMs"].is_null());
        }
        for i in [2, 3, 6] {
            assert!(points[i]["values"][0]["bytesPerSec"].is_null());
        }
        assert_eq!(points[1]["values"][0]["bytesPerSec"], 0.0);
        evaluate(db, 101000)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 1);
        sample(db, 102000, 2, [15, 106, 5])?;
        evaluate(db, 102000)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 0);
        Ok(())
    }
}
