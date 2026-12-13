//! The receiver's lag_sum ignores uncommitted partitions. Derive lag from a
//! single scrape and compare against the latest known partition count instead.
use crate::db::{Db, int, text};
use crate::queries::{Query, limit, option, time_window};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const MISSING: &str = "kafka_missing";
pub const LAG: &str = "kafka_lag";

// Decode labels once per distinct series and join back only page targets.
// Keeping the raw scan inline avoids materializing every historical partition.
const SAMPLES: &str = r#"
WITH topics AS (
    SELECT instance,labels_json::JSON->>'topic' AS topic,time_nanos,
        CASE WHEN count(*)=1 AND max(value)>0 AND max(value)=floor(max(value))
             THEN try_cast(max(value) AS INTEGER) END AS expected
    FROM otlp_metric_points
    WHERE service='infra.kafka' AND timestamp_ms BETWEEN ? AND ? {cluster}
      AND metric_name='kafka.topic.partitions' AND metric_type='sum'
    GROUP BY instance,topic,time_nanos
), raw AS NOT MATERIALIZED (
    SELECT instance,timestamp_ms,time_nanos,value,labels_json FROM otlp_metric_points
    WHERE service='infra.kafka' AND timestamp_ms BETWEEN ? AND ? {cluster}
      AND metric_name='kafka.consumer_group.lag' AND metric_type='gauge'
), labels AS MATERIALIZED (
    SELECT instance,labels_json,
        labels_json::JSON->>'group' AS consumer_group,labels_json::JSON->>'topic' AS topic,
        CASE WHEN regexp_full_match(labels_json::JSON->>'partition','[0-9]+')
             THEN try_cast(labels_json::JSON->>'partition' AS INTEGER) END AS part
    FROM (SELECT DISTINCT instance,labels_json FROM raw)
), targets AS (
    SELECT DISTINCT instance,consumer_group,topic FROM labels
    WHERE consumer_group<>'' AND topic<>'' {filter} {page}
), points AS (
    SELECT instance,timestamp_ms,time_nanos,value,consumer_group,topic,part
    FROM raw JOIN (SELECT * FROM labels SEMI JOIN targets USING(instance,consumer_group,topic))
    USING(instance,labels_json)
), selected AS (
    SELECT instance,consumer_group,topic,{stamp} AS time_nanos FROM points
    GROUP BY ALL {recent}
), samples AS (
    SELECT instance,consumer_group,topic,time_nanos,max(timestamp_ms) AS stamp,
        count(*) AS received, min(part) AS smallest, max(part) AS largest,
        count(DISTINCT part) FILTER (value>=0 AND value=floor(value)) AS measured,
        sum(value) AS total, max(value) AS worst,
        arg_max(part,value ORDER BY part) AS slowest
    FROM points SEMI JOIN selected USING(instance,consumer_group,topic,time_nanos)
    GROUP BY instance,consumer_group,topic,time_nanos
), paired AS (
    SELECT s.*,CASE WHEN s.time_nanos-t.time_nanos<=90000000000 THEN t.expected END AS partitions
    FROM samples s ASOF LEFT JOIN topics t
      ON s.instance=t.instance AND s.topic=t.topic AND s.time_nanos>=t.time_nanos
), results AS (
    SELECT *, CASE WHEN measured=partitions AND received=partitions
      AND smallest=0 AND largest=partitions-1 THEN total END AS backlog
    FROM paired
)
"#;

pub struct Window {
    instance: String,
    from: i64,
    to: i64,
    limit: usize,
    query: String,
    cursor: Option<(String, String)>,
    detail: Option<(String, String)>,
}

impl Window {
    pub fn parse(q: &Query) -> Result<Self> {
        let (from, to) = time_window(q)?;
        let pair = |a, b| match (option(q, a), option(q, b)) {
            (Some(x), Some(y)) => Ok(Some((x.to_owned(), y.to_owned()))),
            (None, None) => Ok(None),
            _ => anyhow::bail!("{a} and {b} must be supplied together"),
        };
        let cursor = pair("afterGroup", "afterTopic")?;
        let detail = pair("group", "topic")?;
        let query = option(q, "q").unwrap_or_default().to_owned();
        ensure!(
            detail.is_none() || (cursor.is_none() && query.is_empty()),
            "detail does not accept list filters"
        );
        Ok(Self {
            instance: option(q, "instance")
                .context("instance required")?
                .to_owned(),
            from,
            to,
            limit: limit(q, 25, 1, 100)?,
            query,
            cursor,
            detail,
        })
    }

    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let mut params = vec![
            int(self.from.saturating_sub(90000)),
            int(self.to),
            text(&self.instance),
            int(self.from),
            int(self.to),
            text(&self.instance),
        ];
        let mut filter = String::new();
        let (stamp, page, recent, order, key, cap) = if let Some((group, topic)) = self.detail {
            filter.push_str(" AND consumer_group=? AND topic=?");
            params.extend([text(group), text(topic)]);
            (
                "time_nanos",
                "",
                "ORDER BY time_nanos DESC LIMIT 2001",
                "time_nanos DESC",
                "points",
                2000,
            )
        } else {
            if !self.query.is_empty() {
                filter.push_str(" AND (contains(lower(consumer_group),lower(?)) OR contains(lower(topic),lower(?)))");
                params.extend([text(&self.query), text(&self.query)]);
            }
            if let Some((group, topic)) = self.cursor {
                filter.push_str(" AND (consumer_group,topic)>(?,?)");
                params.extend([text(group), text(topic)]);
            }
            params.push(int(self.limit as i64 + 1));
            (
                "max(time_nanos)",
                "ORDER BY consumer_group,topic LIMIT ?",
                "",
                "consumer_group,topic",
                "groups",
                self.limit,
            )
        };
        let samples = SAMPLES
            .replace("{cluster}", "AND instance=?")
            .replace("{stamp}", stamp)
            .replace("{filter}", &filter)
            .replace("{page}", page)
            .replace("{recent}", recent);
        let sql = format!(
            r#"{samples}
            SELECT json_object('group',consumer_group,'topic',topic,'timestamp',stamp,
              'partitions',partitions,'measured',measured,'lag',backlog,
              'worst',CASE WHEN backlog IS NOT NULL THEN worst END,
              'partition',CASE WHEN backlog IS NOT NULL THEN slowest END)::VARCHAR
            FROM results ORDER BY {order}"#
        );
        let mut rows = db.json(&sql, &params)?;
        let more = rows.len() > cap;
        rows.truncate(cap);
        if key == "points" {
            rows.reverse();
        }
        Ok(json!({(key):rows,"hasMore":more,"toMs":self.to}))
    }
}

// Reuse the chart's completeness test, including the partition count preceding
// the window. A partial scrape must neither refresh a watch nor clear an incident.
pub fn evaluate_missing(db: Db<'_>, now: i64) -> Result<usize> {
    let windows=db.strings("SELECT max(window_minutes)::VARCHAR FROM alert_rules WHERE enabled AND metric='kafka_missing' HAVING count(*)>0",&[])?;
    let Some(minutes) = windows.first() else {
        return Ok(0);
    };
    let from = now - minutes.parse::<i64>()? * 60000;
    let samples=SAMPLES
        .replace("{cluster}","AND instance IN (SELECT instance FROM watches)")
        .replace("{stamp}", "time_nanos")
        .replace("{filter}", "AND (instance,consumer_group,topic) IN (SELECT (instance,consumer_group,topic) FROM watches)")
        .replace("{page}","")
        .replace("{recent}","");
    let sql = format!(
        r#"
        MERGE INTO alert_events e USING (
          WITH watches AS (
            SELECT * FROM alert_rules WHERE enabled AND metric='kafka_missing'
          ), latest AS (
            {samples}
            SELECT instance,consumer_group,topic,max(stamp) AS last_ms FROM results
            WHERE backlog IS NOT NULL GROUP BY instance,consumer_group,topic
          )
          SELECT w.*, coalesce(l.last_ms>=?-w.window_minutes*60000,false) AS reporting
          FROM watches w LEFT JOIN latest l USING(instance,consumer_group,topic)
        ) x ON e.rule_id=x.id AND e.instance=x.instance AND e.consumer_group=x.consumer_group
          AND e.topic=x.topic AND e.status IN ('firing','acknowledged')
        WHEN MATCHED AND x.reporting THEN UPDATE SET status='resolved',closed_at_ms=?
        WHEN NOT MATCHED AND NOT x.reporting THEN
          INSERT (id,rule_id,rule_name,service,instance,consumer_group,topic,metric,actual_value,
                  threshold,severity,status,message,triggered_at_ms,window_minutes)
          VALUES ('evt-'||uuid()::VARCHAR,x.id,x.name,x.service,x.instance,x.consumer_group,x.topic,
             x.metric,0,1,x.severity,'firing',x.consumer_group||' / '||x.topic||
             ' 最近 '||x.window_minutes||' 分钟无完整积压样本',?,x.window_minutes)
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
            int(now),
            int(now),
            int(now),
        ],
    )?;
    Ok(changes.iter().filter(|a| *a == "INSERT").count())
}

pub fn evaluate(db: Db<'_>, now: i64) -> Result<usize> {
    if db
        .strings(
            "SELECT id FROM alert_rules WHERE enabled AND metric='kafka_lag' LIMIT 1",
            &[],
        )?
        .is_empty()
    {
        return Ok(0);
    }
    let samples = SAMPLES
        .replace("{cluster}", "")
        .replace("{stamp}", "max(time_nanos)")
        .replace("{filter}", "")
        .replace("{page}", "")
        .replace("{recent}", "");
    let sql = format!(
        r#"
        MERGE INTO alert_events e USING (
            {samples}
            SELECT r.id,r.name,r.threshold,r.severity,r.window_minutes,s.instance,s.consumer_group,s.topic,s.backlog,
                s.backlog>r.threshold OR (r.operator='>=' AND s.backlog=r.threshold) AS breach
            FROM results s CROSS JOIN alert_rules r
            WHERE r.enabled AND r.metric='kafka_lag' AND s.backlog IS NOT NULL
              AND s.stamp>=?-r.window_minutes*60000
        ) x ON e.rule_id=x.id AND e.instance=x.instance AND e.consumer_group=x.consumer_group
          AND e.topic=x.topic AND e.status IN ('firing','acknowledged')
        WHEN MATCHED AND NOT x.breach THEN UPDATE SET status='resolved',closed_at_ms=?
        WHEN NOT MATCHED AND x.breach THEN
          INSERT (id,rule_id,rule_name,service,instance,consumer_group,topic,metric,actual_value,
                  threshold,severity,status,message,triggered_at_ms,window_minutes)
          VALUES ('evt-'||uuid()::VARCHAR,x.id,x.name,'infra.kafka',x.instance,x.consumer_group,x.topic,
             'kafka_lag',x.backlog,x.threshold,x.severity,'firing',x.consumer_group||' / '||x.topic||
             ' · lag '||x.backlog::VARCHAR,?,x.window_minutes)
        RETURNING merge_action
    "#
    );
    let changes = db.strings(
        &sql,
        &[
            int(now - 180000),
            int(now),
            int(now - 90000),
            int(now),
            int(now),
            int(now),
            int(now),
        ],
    )?;
    Ok(changes.iter().filter(|a| *a == "INSERT").count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::{self, Rule};
    use duckdb::Connection;

    fn add(db: Db<'_>, stamp: i64, group: &str, values: &[i64]) -> Result<()> {
        db.update(r#"INSERT INTO otlp_metric_points VALUES ('infra.kafka','A','',?,?,
        'kafka.topic.partitions','sum',2,'{"topic":"orders"}','topic','{}') ON CONFLICT DO NOTHING"#,
        &[int(stamp-5),int((stamp-5)*1000000)])?;
        for (part, v) in values.iter().enumerate() {
            let labels = json!({"topic":"orders","partition":part,"group":group}).to_string();
            db.update("INSERT INTO otlp_metric_points VALUES ('infra.kafka','A','',?,?,'kafka.consumer_group.lag','gauge',?,?,?,'{}') ON CONFLICT DO NOTHING",
            &[int(stamp),int(stamp*1000000),int(*v),text(&labels),text(&labels)])?;
        }
        Ok(())
    }

    #[test]
    fn exact_watch_requires_complete_group_and_keeps_distinct_windows() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let mut rule = json!({"name":"Watch","metric":MISSING,"operator":"<","threshold":1,"windowMinutes":1,
            "service":"infra.kafka","instance":"A","consumerGroup":"group_%","topic":"orders"});
        for (field, value) in [
            ("service", json!("infra.redis")),
            ("consumerGroup", json!("")),
            ("topic", json!(" ")),
            ("windowMinutes", json!(0)),
            ("operator", json!(">")),
            ("instance", json!("")),
        ] {
            let mut bad = rule.clone();
            bad[field] = value;
            assert!(Rule::parse(&bad).is_err());
        }
        let id = alerts::upsert(db, Rule::parse(&rule)?)?["id"].clone();
        let mut longer = rule.clone();
        longer["windowMinutes"] = json!(2);
        alerts::upsert(db, Rule::parse(&longer)?)?;
        let start = 1_000_000;
        add(db, start, "group_%", &[10, 11])?;
        add(db, start + 30000, "group_%", &[0, -1])?;
        add(db, start + 60001, "group_X", &[0, 0])?;
        add(db, start + 90000, "group_%", &[0, 0])?;
        assert_eq!(evaluate_missing(db, start + 60000)?, 0);
        assert_eq!(evaluate_missing(db, start + 60001)?, 1);
        let event = alerts::list(db, 10, None, None)?["events"][0].clone();
        assert_eq!(event["ruleId"], id);
        assert_eq!(event["consumerGroup"], "group_%");
        alerts::acknowledge(db, event["id"].as_str().unwrap())?;
        add(db, start + 70000, "group_%", &[1])?;
        assert_eq!(evaluate_missing(db, start + 70000)?, 0);
        assert_eq!(
            alerts::list(db, 10, None, None)?["events"][0]["status"],
            "acknowledged"
        );
        assert_eq!(evaluate_missing(db, start + 90000)?, 0);
        assert_eq!(
            alerts::list(db, 10, None, None)?["events"][0]["status"],
            "resolved"
        );
        assert_eq!(evaluate_missing(db, start + 160000)?, 1);
        rule["id"] = id;
        rule["topic"] = json!("invoices");
        alerts::upsert(db, Rule::parse(&rule)?)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 0);
        assert_eq!(evaluate_missing(db, start + 160001)?, 1);
        let q = Query::from([
            ("watchService".into(), "infra.kafka".into()),
            ("watchInstance".into(), "A".into()),
            ("watchGroup".into(), "group_%".into()),
            ("watchTopic".into(), "invoices".into()),
            ("ruleQ".into(), "INVOICES".into()),
            ("ruleLimit".into(), "1".into()),
        ]);
        let page = alerts::list_page(db, 10, None, None, alerts::RulePage::parse(&q)?)?;
        assert_eq!(page["watchRule"]["id"], rule["id"]);
        assert_eq!(page["rules"][0]["topic"], "invoices");
        assert!(page["nextRuleCursor"].is_null());
        Ok(())
    }

    #[test]
    fn lag_requires_complete_fresh_samples_and_isolates_groups() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let rule = json!({"name":"Lag","metric":LAG,"operator":">","service":"infra.kafka","threshold":10});
        alerts::upsert(db, Rule::parse(&rule)?)?;
        let start = 1_000_000;
        for g in ["a_%", "b"] {
            add(db, start, g, &[10, 11])?;
        }
        add(db, start, "b", &[10, 11])?;
        assert_eq!(evaluate(db, start)?, 2);
        assert_eq!(evaluate(db, start)?, 0);
        add(db, start + 100, "a_%", &[0, -1])?;
        add(db, start + 100, "b", &[0, 0])?;
        evaluate(db, start + 100)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 1);
        add(db, start + 200, "a_%", &[0])?;
        evaluate(db, start + 200)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 1);
        let mut q = Query::from([
            ("instance".into(), "A".into()),
            ("toMs".into(), "1100000".into()),
            ("limit".into(), "1".into()),
        ]);
        let list = Window::parse(&q)?.load(db)?;
        assert_eq!(list["hasMore"], true);
        assert_eq!(list["groups"][0]["group"], "a_%");
        assert!(list["groups"][0]["lag"].is_null());
        q.insert("afterGroup".into(), "a_%".into());
        assert!(Window::parse(&q).is_err());
        q.insert("afterTopic".into(), "orders".into());
        assert_eq!(Window::parse(&q)?.load(db)?["groups"][0]["group"], "b");
        q.remove("afterGroup");
        q.remove("afterTopic");
        q.insert("q".into(), "_%".into());
        assert_eq!(Window::parse(&q)?.load(db)?["hasMore"], false);
        q.remove("q");
        q.insert("group".into(), "a_%".into());
        q.insert("topic".into(), "orders".into());
        let detail = Window::parse(&q)?.load(db)?;
        let samples = detail["points"].as_array().unwrap();
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0]["lag"], 21.0);
        assert_eq!(samples[0]["partition"], 1);
        for p in &samples[1..] {
            assert!(p["lag"].is_null());
        }
        add(db, start + 300, "a_%", &[0, 0])?;
        evaluate(db, start + 100000)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 1);
        add(db, start + 100001, "a_%", &[0, 0])?;
        evaluate(db, start + 100001)?;
        assert_eq!(alerts::badge(db)?["firingCount"], 0);
        Ok(())
    }
}
