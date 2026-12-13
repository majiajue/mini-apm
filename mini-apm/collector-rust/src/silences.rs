// Preserve the event log. Only the delivery cursor observes maintenance windows.
use crate::db::{Db, int, text};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Window {
    service: String,
    instance: Option<String>,
    reason: String,
    start_ms: Option<i64>,
    minutes: i64,
}

impl Window {
    pub fn validate(&self, now: i64) -> Result<()> {
        for value in std::iter::once(&self.service).chain(self.instance.iter()) {
            ensure!(
                !value.trim().is_empty()
                    && value.trim() == value
                    && value != "*"
                    && value.len() <= 1024
                    && !value.chars().any(char::is_control),
                "exact service and optional exact instance required"
            );
        }
        ensure!(
            !self.reason.trim().is_empty() && self.reason.chars().count() <= 120,
            "reason required (max 120 characters)"
        );
        ensure!(
            (1..=10080).contains(&self.minutes),
            "duration must be 1 to 10080 minutes"
        );
        let start = self.start_ms.unwrap_or(now);
        ensure!(
            (now..=now + 90 * 86_400_000).contains(&start),
            "start must be within the next 90 days"
        );
        Ok(())
    }

    pub fn create(self, db: Db<'_>, now: i64) -> Result<Value> {
        let start = self.start_ms.unwrap_or(now).max(now);
        let end = start + self.minutes * 60_000;
        let instance = self.instance.unwrap_or_default();
        // The single writer serializes this check with the insert. Avoid adjacent
        // windows so a delayed transition has one unambiguous release instant.
        let conflicts = db.strings(
            r#"
            SELECT id FROM alert_silences WHERE service=? AND starts_ms<=? AND coalesce(cancelled_ms,ends_ms)>=?
              AND starts_ms<coalesce(cancelled_ms,ends_ms) AND (instance IS NULL OR ?='' OR instance=?) LIMIT 1
        "#,
            &[
                text(&self.service),
                int(end),
                int(start),
                text(&instance),
                text(&instance),
            ],
        )?;
        if !conflicts.is_empty() {
            return Ok(json!({"conflict":true}));
        }
        let id = db.strings("SELECT uuid()::VARCHAR", &[])?.remove(0);
        db.update(
            r#"
            INSERT INTO alert_silences(id,service,instance,reason,starts_ms,ends_ms,created_ms)
            VALUES (?,?,nullif(?,''),?,?,?,?)
        "#,
            &[
                text(&id),
                text(self.service),
                text(instance),
                text(crate::redaction::message(self.reason.trim())),
                int(start),
                int(end),
                int(now),
            ],
        )?;
        Ok(json!({"id":id,"startMs":start,"endMs":end}))
    }
}

pub fn cancel(db: Db<'_>, id: &str, now: i64) -> Result<Value> {
    let count = db.update(
        r#"
        UPDATE alert_silences SET cancelled_ms=?
        WHERE id=? AND ends_ms>? AND cancelled_ms IS NULL
    "#,
        &[int(now), text(id), int(now)],
    )?;
    Ok(json!({"cancelled":count>0}))
}

pub fn list(db: Db<'_>, history: bool, after: &str, limit: usize, now: i64) -> Result<Value> {
    let mut rows=db.json(r#"
        SELECT json_object('id',id,'service',service,'instance',instance,'reason',reason,
            'startMs',starts_ms,'endMs',ends_ms,'createdMs',created_ms,'cancelledMs',cancelled_ms,
            'status',CASE WHEN cancelled_ms IS NOT NULL THEN 'cancelled'
                WHEN ends_ms<=? THEN 'expired' WHEN starts_ms>? THEN 'scheduled' ELSE 'active' END)::VARCHAR
        FROM alert_silences WHERE (ends_ms<=? OR cancelled_ms IS NOT NULL)=?
          AND (?='' OR (created_ms,id)<(SELECT (created_ms,id) FROM alert_silences WHERE id=?))
        ORDER BY created_ms DESC,id DESC LIMIT ?
    "#,&[int(now),int(now),int(now),duckdb::types::Value::Boolean(history),
        text(after),text(after),int(limit as i64+1)])?;
    let next = if rows.len() > limit {
        rows[limit - 1]["id"].clone()
    } else {
        Value::Null
    };
    rows.truncate(limit);
    Ok(json!({"silences":rows,"nextCursor":next}))
}

// A short incident wholly inside maintenance generates neither notification.
// Otherwise release each affected transition at the end of its matching window.
// Use the release time for paging, retaining the original timestamp in the payload.
pub fn notifications(
    db: Db<'_>,
    tenant: &str,
    from: i64,
    to: i64,
    after: &str,
    limit: usize,
) -> Result<Value> {
    let mut rows=db.json(r#"
        WITH windows AS (
            SELECT service,instance,starts_ms,coalesce(cancelled_ms,ends_ms) AS ends_ms
            FROM alert_silences
            WHERE starts_ms<coalesce(cancelled_ms,ends_ms)
              AND coalesce(cancelled_ms,ends_ms)>=? AND starts_ms<=?
        ), bounds AS (
            SELECT least(?,coalesce(min(starts_ms),?)) AS earliest FROM windows
        ), candidates AS (
            SELECT *,triggered_at_ms AS changed,'firing' AS phase,'0:'||id AS marker
              FROM alert_events WHERE triggered_at_ms BETWEEN (SELECT earliest FROM bounds) AND ?
            UNION ALL
            SELECT *,closed_at_ms AS changed,status AS phase,'1:'||id AS marker
              FROM alert_events WHERE closed_at_ms BETWEEN (SELECT earliest FROM bounds) AND ? AND status IN ('resolved','closed')
        ), timeline AS (
            SELECT e.*,coalesce(w.ends_ms,e.changed) AS due
              FROM candidates e LEFT JOIN windows w ON e.service=w.service
                AND (w.instance IS NULL OR w.instance=e.instance)
                AND e.changed>=w.starts_ms AND e.changed<w.ends_ms
              WHERE w.starts_ms IS NULL OR e.closed_at_ms IS NULL OR e.closed_at_ms>=w.ends_ms
                OR e.triggered_at_ms<w.starts_ms
        )
        SELECT json_object('id',id,'ruleId',rule_id,'ruleName',rule_name,'severity',severity,
          'service',service,'instance',instance,'consumerGroup',consumer_group,'topic',topic,'device',device,'metric',metric,'threshold',threshold,
          'triggerValue',actual_value,'triggeredAtMs',triggered_at_ms,'windowMinutes',window_minutes,
          'changedAtMs',changed,'notifyAtMs',due,'status',phase,'marker',marker)::VARCHAR
        FROM timeline WHERE (due,marker)>(?,?) AND due<=? ORDER BY due,marker LIMIT ?
    "#,&[int(from),int(to),int(from),int(from),int(to),int(to),
        int(from),text(after),int(to),int(limit as i64+1)])?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(json!({"tenant":tenant,"changes":rows,"hasMore":more,"toMs":to}))
}

// Escalation is a delivery decision, never an alert lifecycle transition.
// A scan lists overdue firing events only. Explicit IDs also allow the
// forwarder to reconcile incidents for which this receiver holds a receipt.
pub struct Escalations {
    minutes: i64,
    after: String,
    ids: Vec<String>,
    limit: usize,
}

impl Escalations {
    pub fn parse(q: &crate::queries::Query) -> Result<Self> {
        use crate::queries::{limit, number, option};
        let minutes = number(q, "minutes")?.unwrap_or_default();
        ensure!((1..=10080).contains(&minutes), "minutes must be 1 to 10080");
        let after = option(q, "after").unwrap_or_default().to_owned();
        let mut ids = Vec::new();
        if let Some(raw) = q.get("ids") {
            ensure!(
                after.is_empty() && !q.contains_key("limit"),
                "lookup does not accept paging"
            );
            for id in raw.split(',') {
                ensure!(
                    ids.len() < 100
                        && !id.is_empty()
                        && id.len() <= 64
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                    "invalid event IDs (max 100)"
                );
                ids.push(id.to_owned());
            }
        }
        Ok(Self {
            minutes,
            after,
            ids,
            limit: limit(q, 100, 1, 100)?,
        })
    }

    pub fn load(&self, db: Db<'_>, tenant: &str, now: i64) -> Result<Value> {
        let delay = self.minutes * 60_000;
        let mut params = vec![int(now), int(delay)];
        let filter = if self.ids.is_empty() {
            params.extend([text(&self.after), int(now - delay)]);
            "e.id>? AND e.status='firing' AND e.triggered_at_ms<=?".to_owned()
        } else {
            params.extend(self.ids.iter().map(text));
            format!("e.id IN ({})", vec!["?"; self.ids.len()].join(","))
        };
        params.extend([int(now), int(now), int(now), int(self.limit as i64 + 1)]);
        let sql = format!(
            r#"
          WITH windows AS (
            SELECT service,instance,starts_ms,coalesce(cancelled_ms,ends_ms) AS ends_ms
            FROM alert_silences WHERE starts_ms<coalesce(cancelled_ms,ends_ms) AND starts_ms<=?
          ), candidates AS (
            SELECT e.*,
              CASE WHEN e.status='firing' THEN 'escalated' ELSE e.status END AS phase,
              CASE WHEN e.status='firing' THEN coalesce(w.ends_ms,e.triggered_at_ms)+?
                   ELSE e.closed_at_ms END AS changed
            FROM alert_events e LEFT JOIN windows w ON w.service=e.service
              AND (w.instance IS NULL OR w.instance=e.instance)
              AND e.triggered_at_ms>=w.starts_ms AND e.triggered_at_ms<w.ends_ms
            WHERE {filter}
              AND ((e.status='firing' AND e.acked_at_ms IS NULL AND e.closed_at_ms IS NULL)
                OR e.status IN ('closed','resolved'))
          )
          SELECT json_object('id',e.id,'ruleId',e.rule_id,'ruleName',e.rule_name,'severity',e.severity,
            'service',e.service,'instance',e.instance,'consumerGroup',e.consumer_group,'topic',e.topic,'device',e.device,
            'metric',e.metric,'threshold',e.threshold,'triggerValue',e.actual_value,
            'triggeredAtMs',e.triggered_at_ms,'windowMinutes',e.window_minutes,
            'changedAtMs',e.changed,'notifyAtMs',coalesce(w.ends_ms,e.changed),'status',e.phase)::VARCHAR
          FROM candidates e LEFT JOIN windows w ON w.service=e.service
            AND (w.instance IS NULL OR w.instance=e.instance)
            AND e.changed>=w.starts_ms AND e.changed<w.ends_ms
          WHERE coalesce(w.ends_ms,e.changed)<=?
            AND NOT EXISTS (SELECT 1 FROM windows a WHERE a.service=e.service
              AND (a.instance IS NULL OR a.instance=e.instance) AND a.starts_ms<=? AND ?<a.ends_ms)
          ORDER BY e.id LIMIT ?
        "#
        );
        let mut events = db.json(&sql, &params)?;
        let next = if events.len() > self.limit {
            events.truncate(self.limit);
            events.last().map(|e| e["id"].clone())
        } else {
            None
        };
        Ok(json!({"tenant":tenant,"minutes":self.minutes,"events":events,"nextCursor":next}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duckdb::Connection;

    fn window(instance: Option<&str>, start: i64) -> Window {
        Window {
            service: "cache".into(),
            instance: instance.map(str::to_owned),
            start_ms: Some(start),
            minutes: 1,
            reason: "password=not-public".into(),
        }
    }

    #[test]
    fn escalation_rechecks_acknowledgement_and_waits_for_maintenance() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        window(Some("a"), 1000).create(db, 1000)?;
        window(Some("b"), 50000).create(db, 1000)?;
        db.exec(r#"INSERT INTO alert_events(id,rule_id,rule_name,service,instance,metric,actual_value,threshold,severity,status,message,triggered_at_ms)
            SELECT id,'rule','name','cache',target,'redis_evictions',1,0,'critical','firing','',2000
            FROM (VALUES ('a','a'),('b','b'),('c','c'),('d','d'),('e','e')) t(id,target)"#)?;
        let mut q = crate::queries::Query::from([
            ("minutes".into(), "1".into()),
            ("limit".into(), "1".into()),
        ]);
        let read = |q: &crate::queries::Query, now| Escalations::parse(q)?.load(db, "t", now);
        assert_eq!(read(&q, 61999)?["events"], json!([]));
        let first = read(&q, 62000)?;
        assert_eq!(first["nextCursor"], "c");
        assert_eq!(first["events"][0]["status"], "escalated");
        q.insert("after".into(), "c".into());
        assert_eq!(read(&q, 62000)?["events"][0]["id"], "d");
        crate::alerts::acknowledge(db, "c")?;
        db.exec("UPDATE alert_events SET status='resolved',closed_at_ms=63000 WHERE id='d'")?;
        db.exec("UPDATE alert_events SET status='closed',closed_at_ms=64000 WHERE id='e'")?;
        q.remove("limit");
        q.remove("after");
        assert_eq!(read(&q, 109999)?["events"], json!([]));
        let held = read(&q, 110000)?;
        assert_eq!(held["events"][0]["id"], "b");
        assert_eq!(held["events"][0]["changedAtMs"], 62000);
        assert_eq!(held["events"][0]["notifyAtMs"], 110000);
        assert_eq!(read(&q, 120999)?["events"].as_array().unwrap().len(), 1);
        assert_eq!(read(&q, 121000)?["events"][0]["id"], "a");
        q.insert("ids".into(), "c,d,e".into());
        let terminal = read(&q, 121000)?;
        assert_eq!(terminal["events"][0]["status"], "resolved");
        assert_eq!(terminal["events"][1]["status"], "closed");
        assert_eq!(crate::alerts::badge(db)?["firingCount"], 2);
        assert_eq!(
            crate::alerts::changes(db, "t", 0, 121000, "", 20)?["changes"]
                .as_array()
                .unwrap()
                .len(),
            7
        );
        Ok(())
    }

    #[test]
    fn quiet_windows_scope_history_conflicts_and_cancellation() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let w = window(Some("a"), 1000);
        w.validate(1000)?;
        let a = w.create(db, 1000)?;
        assert!(window(Some("a"), 999).validate(1000).is_err());
        assert_eq!(window(None, 2000).create(db, 1000)?["conflict"], true);
        let b = window(Some("b"), 3000).create(db, 1100)?;
        let page = list(db, false, "", 1, 1500)?;
        assert_eq!(page["silences"][0]["status"], "scheduled");
        let next = list(db, false, page["nextCursor"].as_str().unwrap(), 1, 1500)?;
        assert_eq!(next["silences"][0]["id"], a["id"]);
        assert!(!next.to_string().contains("not-public"));
        assert_eq!(
            cancel(db, b["id"].as_str().unwrap(), 2000)?["cancelled"],
            true
        );
        assert_eq!(
            cancel(db, b["id"].as_str().unwrap(), 2001)?["cancelled"],
            false
        );
        assert_eq!(
            list(db, true, "", 10, 2100)?["silences"][0]["status"],
            "cancelled"
        );
        assert_eq!(
            list(db, true, "", 10, 61000)?["silences"][1]["status"],
            "expired"
        );
        Ok(())
    }

    #[test]
    fn notifications_page_on_release_time_and_keep_raw_changes() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        window(Some("a"), 1000).create(db, 1000)?;
        db.exec(
            r#"
            INSERT INTO alert_events(id,rule_id,rule_name,service,instance,metric,actual_value,
                threshold,severity,status,message,triggered_at_ms,closed_at_ms)
            SELECT id,'rule','name','cache',target,'redis_evictions',1,0,'warning',
                CASE WHEN done IS NULL THEN 'firing' ELSE 'resolved' END,'',started,done
            FROM (VALUES ('before','a',900,2000),('short','a',1000,60999),
                ('long','a',2000,62000),('open','a',3000,NULL),
                ('other','b',4000,NULL),('boundary','a',61000,NULL)) t(id,target,started,done)
        "#,
        )?;
        let raw = crate::alerts::changes(db, "t", 0, 63000, "", 20)?;
        assert_eq!(raw["changes"].as_array().unwrap().len(), 9);
        let live = notifications(db, "t", 0, 60999, "", 20)?;
        assert_eq!(live["changes"].as_array().unwrap().len(), 2);
        assert_eq!(live["changes"][1]["id"], "other");
        let mut from = 61000;
        let mut marker = String::new();
        let mut phases = Vec::new();
        loop {
            let page = notifications(db, "t", from, 63000, &marker, 1)?;
            let change = &page["changes"][0];
            from = change["notifyAtMs"].as_i64().unwrap();
            marker = change["marker"].as_str().unwrap().to_owned();
            phases.push(marker.clone());
            if page["hasMore"] == false {
                break;
            }
        }
        assert_eq!(
            phases,
            ["0:boundary", "0:long", "0:open", "1:before", "1:long"]
        );
        Ok(())
    }
}
