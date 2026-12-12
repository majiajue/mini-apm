use crate::db::{Db, int, text};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use duckdb::types::Value as D;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;

pub type Query = HashMap<String, String>;

pub fn option<'a>(query: &'a Query, name: &str) -> Option<&'a str> {
    query
        .get(name)
        .filter(|value| !value.trim().is_empty())
        .map(String::as_str)
}
pub fn number(query: &Query, key: &str) -> Result<Option<i64>> {
    option(query, key)
        .map(|s| s.parse().with_context(|| format!("invalid {key}")))
        .transpose()
}
pub fn limit(query: &Query, default: usize, min: usize, max: usize) -> Result<usize> {
    Ok(number(query, "limit")?
        .unwrap_or(default as i64)
        .clamp(min as i64, max as i64) as usize)
}
pub fn range(query: &Query, start: &str, end: &str) -> Result<(Option<i64>, Option<i64>)> {
    let (from, to) = (number(query, start)?, number(query, end)?);
    ensure!(
        !matches!((from,to),(Some(a),Some(b)) if a>b),
        "{start} must be <= {end}"
    );
    Ok((from, to))
}
pub fn time_window(query: &Query) -> Result<(i64, i64)> {
    let (from, to) = range(query, "fromMs", "toMs")?;
    let to = to.unwrap_or_else(crate::now);
    let from = from.unwrap_or(to.saturating_sub(3_600_000));
    ensure!(from <= to, "fromMs must be <= toMs");
    Ok((from, to))
}

fn add(sql: &mut String, params: &mut Vec<D>, fragment: &str, value: Option<D>) {
    if let Some(value) = value {
        sql.push_str(fragment);
        params.push(value);
    }
}

pub struct Statement {
    pub sql: String,
    pub params: Vec<D>,
    pub limit: usize,
}

pub struct TraceQuery {
    root_predicate: String,
    root_params: Vec<D>,
    trace_predicate: String,
    trace_params: Vec<D>,
    limit: usize,
}

pub fn trace_filter(query: &Query) -> Result<TraceQuery> {
    let limit = limit(query, 50, 1, 500)?;
    let mut sql = String::from("true");
    let mut params = Vec::new();
    let (from, to) = range(query, "fromMicros", "toMicros")?;
    let duration = |key| -> Result<Option<i64>> {
        option(query, key)
            .map(|s| {
                let n = s.parse::<f64>().with_context(|| format!("invalid {key}"))?;
                ensure!(n.is_finite() && n >= 0.0, "invalid {key}");
                Ok((n * 1000.0).round() as i64)
            })
            .transpose()
    };
    let (min, max) = (duration("minDurationMs")?, duration("maxDurationMs")?);
    ensure!(
        !matches!((min,max),(Some(a),Some(b)) if a>b),
        "minDurationMs must be <= maxDurationMs"
    );
    let error = option(query, "error")
        .map(|value| match value {
            "true" => Ok(D::Boolean(true)),
            "false" => Ok(D::Boolean(false)),
            _ => anyhow::bail!("error must be true or false"),
        })
        .transpose()?;
    for (part, v) in [
        (" AND r.service=?", option(query, "service").map(text)),
        (" AND r.trace_id=?", option(query, "traceId").map(text)),
        (" AND r.start_micros>=?", from.map(int)),
        (" AND r.start_micros<=?", to.map(int)),
        (" AND r.duration_micros>=?", min.map(int)),
        (" AND r.duration_micros<=?", max.map(int)),
    ] {
        add(&mut sql, &mut params, part, v);
    }
    if let Some(q) = option(query, "q") {
        sql.push_str(" AND (POSITION(LOWER(?) IN LOWER(r.root_name))>0 OR r.trace_id=?)");
        params.extend([text(q), text(q)]);
    }
    if let Some(cursor) = option(query, "cursor") {
        let decoded = (|| -> Result<_> {
            let data =
                URL_SAFE_NO_PAD.decode(cursor.strip_prefix("c1_").context("cursor version")?)?;
            let node: Value = serde_json::from_slice(&data)?;
            Ok((
                node["startMicros"].as_i64().context("cursor time")?,
                node["traceId"].as_str().context("cursor id")?.to_owned(),
            ))
        })()
        .map_err(|_| anyhow::anyhow!("invalid cursor"))?;
        sql.push_str(" AND (r.start_micros<? OR (r.start_micros=? AND r.trace_id<?))");
        params.extend([int(decoded.0), int(decoded.0), text(decoded.1)]);
    }
    let root_predicate = sql;
    let root_params = params;
    let mut sql = String::new();
    let mut params = Vec::new();
    add(
        &mut sql,
        &mut params,
        " AND EXISTS (SELECT 1 FROM spans e WHERE e.trace_id=r.trace_id AND e.error)=?",
        error,
    );
    let participant = option(query, "participantService");
    let instance = option(query, "participantInstance");
    ensure!(
        participant.is_some() || instance.is_none(),
        "participantInstance requires participantService"
    );
    if let Some(service) = participant {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM spans p WHERE p.trace_id=r.trace_id AND p.service=?",
        );
        params.push(text(service));
        add(
            &mut sql,
            &mut params,
            " AND p.instance=?",
            instance.map(text),
        );
        sql.push(')');
    }
    Ok(TraceQuery {
        root_predicate,
        root_params,
        trace_predicate: sql,
        trace_params: params,
        limit,
    })
}

impl TraceQuery {
    fn fetch(&self, db: Db<'_>, bounded: bool) -> Result<Vec<Value>> {
        // A root outside the ordered seed can never precede a root inside it. Rank
        // *all* fragments of candidate IDs before checking that the winner is in seed.
        let mut params = self.root_params.clone();
        params.extend(self.trace_params.iter().cloned());
        let seed_limit = if bounded {
            params.push(int((4 * (self.limit + 1)) as i64));
            " ORDER BY start_micros DESC,trace_id DESC LIMIT ?"
        } else {
            ""
        };
        params.push(int(self.limit as i64 + 1));
        let sql = format!(
            r#"
          WITH seed AS MATERIALIZED (
            SELECT trace_id,service,instance,root_span_id FROM traces r
            WHERE {root_predicate} {trace_predicate}{seed_limit}
          ), ranked AS (
            SELECT t.*,row_number() OVER (PARTITION BY t.trace_id ORDER BY
                CASE WHEN coalesce(s.parent_id,'')='' THEN 0 ELSE 1 END,
                t.start_micros,t.service,t.instance,t.root_span_id) rn
            FROM (SELECT * FROM traces WHERE trace_id IN (SELECT trace_id FROM seed)) t
            LEFT JOIN spans s ON s.trace_id=t.trace_id AND s.service=t.service
              AND s.instance=t.instance AND s.span_id=t.root_span_id
          ), page AS MATERIALIZED (
            SELECT r.* FROM ranked r SEMI JOIN seed USING(trace_id,service,instance,root_span_id)
            WHERE r.rn=1
            ORDER BY r.start_micros DESC,r.trace_id DESC LIMIT ?
          ), stats AS (
            SELECT trace_id,count(*) span_count,bool_or(error) has_error FROM spans
            SEMI JOIN page USING(trace_id) GROUP BY trace_id
          ), services AS (
            SELECT trace_id,count(DISTINCT service) service_count FROM traces
            SEMI JOIN page USING(trace_id) GROUP BY trace_id
          )
          SELECT to_json(struct_pack(traceId:=r.trace_id,service:=r.service,instance:=r.instance,
            rootName:=r.root_name,startMicros:=r.start_micros,durationMicros:=r.duration_micros,rootSpanId:=r.root_span_id,
            spanCount:=coalesce(st.span_count,0),serviceCount:=sc.service_count,error:=coalesce(st.has_error,false)))::VARCHAR
          FROM page r JOIN services sc USING(trace_id) LEFT JOIN stats st USING(trace_id)
          ORDER BY r.start_micros DESC,r.trace_id DESC
        "#,
            root_predicate = self.root_predicate,
            trace_predicate = self.trace_predicate
        );
        db.json(&sql, &params)
    }
}

pub fn traces(db: Db<'_>, filter: TraceQuery) -> Result<Value> {
    let mut items = filter.fetch(db, true)?;
    if items.len() <= filter.limit {
        items = filter.fetch(db, false)?;
    }
    let has_more = items.len() > filter.limit;
    items.truncate(filter.limit);
    let next = items.last().filter(|_| has_more).map(|last| {
        let cursor = format!(
            r#"{{"startMicros":{},"traceId":{}}}"#,
            last["startMicros"], last["traceId"]
        );
        format!("c1_{}", URL_SAFE_NO_PAD.encode(cursor))
    });
    Ok(json!({"traces":items,"hasMore":has_more,"nextCursor":next}))
}
pub fn trace(db: Db<'_>, id: &str) -> Result<Option<Value>> {
    let params = [text(id)];
    let roots=db.json(r#"
        SELECT to_json(struct_pack(service:=t.service,instance:=t.instance,rootSpanId:=t.root_span_id))::VARCHAR
        FROM traces t LEFT JOIN spans s ON s.trace_id=t.trace_id AND s.service=t.service AND s.instance=t.instance
          AND s.span_id=t.root_span_id WHERE t.trace_id=?
        ORDER BY CASE WHEN coalesce(s.parent_id,'')='' THEN 0 ELSE 1 END,t.start_micros,t.service,t.instance,t.root_span_id
    "#,&params)?;
    let Some(root) = roots.first() else {
        return Ok(None);
    };
    let service = root["service"].clone();
    let mut roots = roots;
    roots.sort_by(|a, b| {
        ["service", "instance", "rootSpanId"]
            .map(|k| a[k].as_str())
            .cmp(&["service", "instance", "rootSpanId"].map(|k| b[k].as_str()))
    });
    let spans=db.json(r#"
        SELECT to_json(struct_pack(service:=service,instance:=instance,spanId:=span_id,parentId:=parent_id,kind:=kind,
          component:=component,name:=name,startMicros:=start_micros,durationMicros:=duration_micros,error:=error,
          tags:=tags_json::JSON))::VARCHAR FROM spans WHERE trace_id=? ORDER BY start_micros,service,instance,span_id
    "#,&params)?;
    let services=db.json(r#"
        SELECT to_json(struct_pack(service:=service,instance:=instance,language:=language))::VARCHAR FROM (
          SELECT DISTINCT s.service,s.instance,coalesce(p.language,'unknown') language
          FROM spans s LEFT JOIN processes p ON p.service=s.service AND p.instance=s.instance
          WHERE s.trace_id=? ORDER BY s.service,s.instance
        )
    "#,&params)?;
    let start = spans
        .first()
        .and_then(|s| s["startMicros"].as_i64())
        .unwrap_or(0);
    let end = spans
        .iter()
        .filter_map(|s| {
            Some(
                s["startMicros"]
                    .as_i64()?
                    .saturating_add(s["durationMicros"].as_i64()?),
            )
        })
        .max()
        .unwrap_or(start);
    Ok(Some(
        json!({"traceId":id,"service":service,"spans":spans,"services":services,"roots":roots,
                    "requestLogsSupported":true,"applicationErrorsSupported":true,
                    "startMicros":start,"durationMicros":end.saturating_sub(start).max(0),
                    "error":spans.iter().any(|s|s["error"]==true)}),
    ))
}

pub fn request_logs(db: Db<'_>, trace_id: &str, span_id: &str) -> Result<Value> {
    let mut logs = db.json(
        r#"
        SELECT to_json(struct_pack(traceId:=l.trace_id,spanId:=l.span_id,timestamp:=l.timestamp_ms,
            method:=l.method,path:=l.path,status:=l.status))::VARCHAR
        FROM request_logs l
        WHERE l.trace_id=? AND l.span_id=? AND EXISTS (
            SELECT 1 FROM spans s WHERE s.trace_id=l.trace_id AND s.span_id=l.span_id
        )
        ORDER BY l.timestamp_ms DESC,l.method,l.path,l.status LIMIT 51
    "#,
        &[text(trace_id), text(span_id)],
    )?;
    let truncated = logs.len() > 50;
    logs.truncate(50);
    Ok(json!({"requestLogs":logs,"truncated":truncated}))
}

pub fn application_errors(db: Db<'_>, trace_id: &str, span_id: &str) -> Result<Value> {
    let mut entries = db.json(
        r#"
        SELECT to_json(struct_pack(traceId:=l.trace_id,spanId:=l.span_id,eventId:=l.event_id,
            timestamp:=l.timestamp_ms,level:='ERROR',logger:=l.logger,message:=l.message))::VARCHAR
        FROM application_errors l
        WHERE l.trace_id=? AND l.span_id=? AND EXISTS (
            SELECT 1 FROM spans s WHERE s.trace_id=l.trace_id AND s.span_id=l.span_id
        )
        ORDER BY l.timestamp_ms DESC,l.event_id LIMIT 51
    "#,
        &[text(trace_id), text(span_id)],
    )?;
    let truncated = entries.len() > 50;
    entries.truncate(50);
    // Also protect responses containing records written by older Collector versions.
    for entry in &mut entries {
        if let Some(message) = entry["message"].as_str() {
            entry["message"] = json!(crate::redaction::message(message));
        }
        if let Some(logger) = entry["logger"].as_str() {
            entry["logger"] = json!(crate::redaction::logger(logger));
        }
    }
    Ok(json!({"applicationErrors":entries,"truncated":truncated}))
}

pub fn metrics_filter(query: &Query) -> Result<(String, Statement)> {
    let service = option(query, "service")
        .context("service required")?
        .to_owned();
    let limit = limit(query, 200, 0, 20_000)?;
    let (from, to) = range(query, "fromMs", "toMs")?;
    let mut sql = r#"
        WITH points AS NOT MATERIALIZED (
          SELECT service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,
                 labels_hash AS series_hash, NULL::VARCHAR AS metadata_json, 0::BIGINT AS time_nanos
          FROM metrics
          UNION ALL
          SELECT service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,
                 series_hash,metadata_json,time_nanos
          FROM otlp_metric_points
        ), selected AS (
          SELECT service,instance,coalesce(language,'') lang,timestamp_ms
          FROM points WHERE service=?
    "#
    .to_owned();
    let mut params = vec![text(&service)];
    add(
        &mut sql,
        &mut params,
        " AND instance=?",
        option(query, "instance").map(text),
    );
    add(&mut sql, &mut params, " AND timestamp_ms>=?", from.map(int));
    add(&mut sql, &mut params, " AND timestamp_ms<=?", to.map(int));
    params.push(int(limit as i64 + 1));
    sql.push_str(r#"
          GROUP BY ALL ORDER BY timestamp_ms DESC,instance,lang LIMIT ?
        )
        SELECT to_json(struct_pack(service:=s.service,instance:=s.instance,language:=s.lang,
          timestamp:=s.timestamp_ms,metrics:=list(struct_pack(name:=m.metric_name,type:=m.metric_type,
            value:=m.value,labels:=m.labels_json::JSON,otlp:=m.metadata_json::JSON)
            ORDER BY m.metric_name,m.series_hash,m.time_nanos)))::VARCHAR
        FROM selected s JOIN points m ON m.service=s.service AND m.instance=s.instance
          AND coalesce(m.language,'')=s.lang AND m.timestamp_ms=s.timestamp_ms
        GROUP BY s.service,s.instance,s.lang,s.timestamp_ms ORDER BY s.timestamp_ms DESC,s.instance,s.lang
    "#);
    Ok((service, Statement { sql, params, limit }))
}
// Keep the same field order as the existing JSON response. Borrow unescaped
// strings from the row; escaped strings are unescaped by serde into owned data.
#[derive(Serialize, Deserialize)]
struct MetricSnapshot<'a> {
    #[serde(borrow)]
    instance: Cow<'a, str>,
    #[serde(borrow, skip_serializing_if = "str::is_empty")]
    language: Cow<'a, str>,
    #[serde(borrow)]
    metrics: Vec<MetricPoint<'a>>,
    #[serde(borrow)]
    service: Cow<'a, str>,
    timestamp: i64,
}

#[derive(Serialize, Deserialize)]
struct MetricPoint<'a> {
    labels: Value,
    #[serde(borrow)]
    name: Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    otlp: Option<Value>,
    #[serde(borrow, rename = "type")]
    kind: Cow<'a, str>,
    value: Option<serde_json::Number>,
}

pub fn metrics(db: Db<'_>, service: String, filter: Statement) -> Result<Vec<u8>> {
    let mut snapshots = db.strings(&filter.sql, &filter.params)?;
    let truncated = snapshots.len() > filter.limit;
    snapshots.truncate(filter.limit);
    // Build the legacy wire representation one snapshot at a time. A 24-hour
    // response can contain hundreds of thousands of points.
    let mut body = Vec::with_capacity(snapshots.iter().map(String::len).sum::<usize>() + 128);
    body.extend_from_slice(br#"{"service":"#);
    serde_json::to_writer(&mut body, &service)?;
    body.extend_from_slice(br#","snapshots":["#);
    for (i, raw) in snapshots.into_iter().rev().enumerate() {
        let snapshot: MetricSnapshot = serde_json::from_str(&raw)?;
        if i > 0 {
            body.push(b',');
        }
        serde_json::to_writer(&mut body, &snapshot)?;
    }
    body.extend_from_slice(br#"],"truncated":"#);
    serde_json::to_writer(&mut body, &truncated)?;
    body.push(b'}');
    Ok(body)
}
pub fn processes(db: Db<'_>) -> Result<Value> {
    Ok(json!({"processes":db.json(
        "SELECT json_merge_patch(payload_json,json_object('lastSeen',last_seen_ms))::VARCHAR FROM processes ORDER BY service,instance", &[])?}))
}
pub fn events(db: Db<'_>, limit: i64) -> Result<Value> {
    Ok(json!({"events":db.json(
        "SELECT payload_json FROM events ORDER BY timestamp_ms DESC,event_id DESC LIMIT ?", &[int(limit.max(0))])?}))
}
pub fn counts(db: Db<'_>) -> Result<Value> {
    Ok(db.json(r#"
        SELECT to_json(struct_pack(traces:=(SELECT count(DISTINCT trace_id) FROM traces),spans:=(SELECT count(*) FROM spans),
          metrics:=(SELECT count(*) FROM metrics)+(SELECT count(*) FROM otlp_metric_points),events:=(SELECT count(*) FROM events),processes:=(SELECT count(*) FROM processes),
          alertRules:=(SELECT count(*) FROM alert_rules),alertEvents:=(SELECT count(*) FROM alert_events),
          requestLogs:=(SELECT count(*) FROM request_logs),
          applicationErrors:=(SELECT count(*) FROM application_errors)))::VARCHAR
    "#,&[])?.pop().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use duckdb::Connection;

    #[test]
    fn snapshot_preserves_escaped_labels_and_nullable_histogram_values() -> Result<()> {
        let row = json!({
            "service": "订单", "instance": "host\\1", "language": "", "timestamp": 42,
            "metrics": [
                {"name":"g\"1","type":"gauge","labels":{"nested":{"z":1,"a":"line\n2"}},
                 "value":-2.5,"otlp":null},
                {"name":"h","type":"histogram","labels":{},"value":null,
                 "otlp":{"histogram":{"bucketCounts":["0","9007199254740993"]}}}
            ]
        });
        let mut expected = row.clone();
        expected.as_object_mut().unwrap().remove("language");
        expected["metrics"][0]
            .as_object_mut()
            .unwrap()
            .remove("otlp");
        let raw = serde_json::to_string(&row)?;
        let snapshot: MetricSnapshot = serde_json::from_str(&raw)?;
        assert_eq!(
            serde_json::to_vec(&snapshot)?,
            serde_json::to_vec(&expected)?
        );
        Ok(())
    }

    #[test]
    fn candidate_fragments_cannot_displace_an_older_matching_root() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        // The newest fragments all belong to a trace rooted in a different service.
        db.exec("INSERT INTO traces VALUES ('x','outer','a','r','outer',1,10,false,1,0),
                      ('a','orders','a','r','a',40,10,false,1,0),('b','orders','a','r','b',40,10,false,1,0);
                 INSERT INTO traces SELECT 'x','orders','a','child'||i,'sub',100+i,10,false,1,0 FROM range(20) t(i);
                 INSERT INTO spans SELECT trace_id,service,instance,root_span_id,root_span_id,
                    CASE WHEN root_name='sub' THEN 'r' ELSE NULL END,'ENTRY','http',root_name,start_micros,10,
                    root_name='sub','{}' FROM traces")?;
        let mut q = Query::from([
            ("limit".into(), "1".into()),
            ("service".into(), "orders".into()),
        ]);
        let page = traces(db, trace_filter(&q)?)?;
        assert_eq!(page["traces"][0]["traceId"], "b");
        assert_eq!(page["hasMore"], true);
        q.insert("cursor".into(), page["nextCursor"].as_str().unwrap().into());
        let last = traces(db, trace_filter(&q)?)?;
        assert_eq!(last["traces"][0]["traceId"], "a");
        assert_eq!(last["hasMore"], false);
        let q = Query::from([
            ("error".into(), "true".into()),
            ("participantService".into(), "orders".into()),
        ]);
        let matched = traces(db, trace_filter(&q)?)?;
        assert_eq!(matched["traces"][0]["service"], "outer");
        assert_eq!(matched["traces"][0]["spanCount"], 21);
        Ok(())
    }
}
