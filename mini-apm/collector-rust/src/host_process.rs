//! Join a Linux sample to an agent registration only by a unique process
//! lifetime and PID. A hostname or a PID alone is never sufficient.
use crate::db::{Db, int, text};
use crate::queries::{Query, limit, option, time_window};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

const PREFIX: &str = r#"
WITH registered AS (
    SELECT service,instance,pid,language,json_extract_string(payload_json,'linuxProcessId') AS lifetime
    FROM processes WHERE pid>0 AND service<>'infra.host'
), apps AS (
    SELECT * FROM registered WHERE regexp_full_match(lifetime,'[0-9a-f]{64}')
    QUALIFY count(*) OVER (PARTITION BY lifetime)=1
), raw AS (
    SELECT instance AS machine,timestamp_ms,metric_name,value,
           json_extract_string(labels_json,['$."mini.process.id"','$."process.pid"']) AS tags
    FROM otlp_metric_points
    WHERE service='infra.host' AND timestamp_ms BETWEEN ? AND ?
      AND metric_type='gauge' AND value>=0
      AND metric_name IN ('process.memory.usage','mini.process.cpu.cores','process.thread.count',
                          'process.unix.file_descriptor.count')
      AND json_extract_string(metadata_json,'$.scope[0]')='mini-apm.linux'
      {target}
), samples AS (
    SELECT a.service,a.instance,a.language,a.pid,a.lifetime,r.machine,r.timestamp_ms,r.metric_name,r.value
    FROM raw r JOIN apps a ON a.lifetime=r.tags[1] AND a.pid::VARCHAR=r.tags[2]
)
"#;

pub enum Lookup {
    Host {
        name: String,
        id: Option<String>,
        search: String,
        after: String,
        size: usize,
    },
    App {
        service: String,
        instance: String,
    },
}

pub struct Window {
    from: i64,
    to: i64,
    lookup: Lookup,
}

fn check_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid process ID"
    );
    Ok(())
}

impl Window {
    pub fn parse(q: &Query) -> Result<Self> {
        let (from, to) = time_window(q)?;
        let instance = option(q, "instance")
            .context("instance required")?
            .to_owned();
        let lookup = if option(q, "view") == Some("processHost") {
            let service = option(q, "service").context("service required")?.to_owned();
            Lookup::App { service, instance }
        } else {
            let id = option(q, "processId").map(str::to_owned);
            let after = option(q, "after").unwrap_or_default().to_owned();
            if let Some(id) = &id {
                check_id(id)?;
                ensure!(
                    !q.contains_key("q") && !q.contains_key("after"),
                    "detail does not accept list filters"
                );
            } else if !after.is_empty() {
                check_id(&after)?;
            }
            Lookup::Host {
                name: instance,
                id,
                search: option(q, "q").unwrap_or_default().to_owned(),
                after,
                size: limit(q, 25, 1, 100)?,
            }
        };
        Ok(Self { from, to, lookup })
    }

    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let mut args = vec![int(self.from), int(self.to)];
        match self.lookup {
            Lookup::App { service, instance } => {
                let prefix = PREFIX.replace("{target}", "AND metric_name='process.memory.usage'");
                let sql = format!(
                    r#"{prefix}
                  SELECT json_object('hostInstance',machine,'processId',lifetime,'lastMs',max(timestamp_ms))::VARCHAR
                  FROM samples WHERE service=? AND instance=? GROUP BY machine,lifetime LIMIT 2"#
                );
                args.extend([text(service), text(instance)]);
                let mut rows = db.json(&sql, &args)?;
                Ok(match rows.len() {
                    1 => json!({"status":"matched","target":rows.pop()}),
                    0 => json!({"status":"no_match"}),
                    _ => json!({"status":"ambiguous"}),
                })
            }
            Lookup::Host {
                name,
                id,
                search,
                after,
                size,
            } => {
                args.push(text(name));
                if let Some(id) = id {
                    let prefix = PREFIX.replace("{target}", "AND instance=?");
                    let sql = format!(
                        r#"{prefix}
                      SELECT json_object('service',service,'instance',instance,'pid',pid,
                        'timestamp',timestamp_ms,
                        'rss',max(value) FILTER(metric_name='process.memory.usage'),
                        'cpu',max(value) FILTER(metric_name='mini.process.cpu.cores'),
                        'threads',max(value) FILTER(metric_name='process.thread.count'),
                        'fds',max(value) FILTER(metric_name='process.unix.file_descriptor.count'))::VARCHAR
                      FROM samples WHERE lifetime=?
                      GROUP BY service,instance,pid,timestamp_ms
                      HAVING count(*) FILTER(metric_name='process.memory.usage')=1
                      ORDER BY timestamp_ms DESC LIMIT 3001"#
                    );
                    args.push(text(id));
                    let mut points = db.json(&sql, &args)?;
                    let more = points.len() > 3000;
                    points.truncate(3000);
                    points.reverse();
                    let mut app = Value::Null;
                    for point in &mut points {
                        let row = point.as_object_mut().unwrap();
                        let mut fields = serde_json::Map::new();
                        for k in ["service", "instance", "pid"] {
                            if let Some(v) = row.remove(k) {
                                fields.insert(k.into(), v);
                            }
                        }
                        if app.is_null() {
                            app = Value::Object(fields);
                        }
                    }
                    Ok(json!({"points":points,"truncated":more,"toMs":self.to,"app":app}))
                } else {
                    let prefix = PREFIX.replace(
                        "{target}",
                        "AND instance=? AND metric_name='process.memory.usage'",
                    );
                    let sql = format!(
                        r#"{prefix}
                      SELECT json_object('service',service,'instance',instance,'pid',pid,'language',language,
                        'processId',lifetime,'lastMs',max(timestamp_ms),'rss',arg_max(value,timestamp_ms))::VARCHAR
                      FROM samples WHERE lifetime>? AND contains(lower(service||' '||instance||' '||pid::VARCHAR),lower(?))
                      GROUP BY service,instance,pid,language,lifetime ORDER BY lifetime LIMIT ?"#
                    );
                    args.extend([text(after), text(search), int(size as i64 + 1)]);
                    let mut rows = db.json(&sql, &args)?;
                    let more = rows.len() > size;
                    rows.truncate(size);
                    Ok(json!({"processes":rows,"hasMore":more}))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duckdb::Connection;

    #[test]
    fn reused_pids_and_ambiguous_registrations_never_link() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let id = "a".repeat(64);
        let other = "b".repeat(64);
        db.update(
            "INSERT INTO processes(service,instance,pid,last_seen_ms,payload_json)
          VALUES ('cart','cart-1',7,1,?)",
            &[text(json!({"linuxProcessId":id}).to_string())],
        )?;
        for (ms, pid, key) in [(1000, 7, &other), (2000, 8, &id), (3000, 7, &id)] {
            db.update(
                r#"INSERT INTO otlp_metric_points VALUES ('infra.host','linux','',?,?,
                'process.memory.usage','gauge',4096,?,'s','{"scope":["mini-apm.linux",""]}')"#,
                &[
                    int(ms),
                    int(ms * 1000000),
                    text(json!({"process.pid":pid.to_string(),"mini.process.id":key}).to_string()),
                ],
            )?;
        }
        let mut q = Query::from([
            ("instance".into(), "linux".into()),
            ("toMs".into(), "4000".into()),
        ]);
        let read = |q: &Query| Window::parse(q)?.load(db);
        assert_eq!(read(&q)?["processes"].as_array().unwrap().len(), 1);
        q.insert("processId".into(), id.clone());
        let detail = read(&q)?;
        assert_eq!(detail["points"].as_array().unwrap().len(), 1);
        assert_eq!(detail["points"][0]["timestamp"], 3000);
        assert_eq!(detail["app"]["service"], "cart");
        db.exec("INSERT INTO processes SELECT 'dup',instance,language,pid,host,runtime,started_at_ms,last_seen_ms,payload_json FROM processes")?;
        assert!(read(&q)?["app"].is_null());
        q.insert("processId".into(), "7".into());
        assert!(Window::parse(&q).is_err());
        Ok(())
    }
}
