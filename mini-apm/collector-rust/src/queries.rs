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
    fn fetch(&self, db: Db<'_>, bounded: bool) -> Result<(Vec<Value>, bool)> {
        // A root outside the ordered seed can never precede a root inside it. Rank
        // *all* fragments of candidate IDs before checking that the winner is in seed.
        let mut params = self.root_params.clone();
        params.extend(self.trace_params.iter().cloned());
        let capacity = (4 * (self.limit + 1)) as i64;
        let seed_limit = if bounded {
            params.push(int(capacity));
            " ORDER BY start_micros DESC,trace_id DESC LIMIT ?"
        } else {
            ""
        };
        params.push(int(self.limit as i64 + 1));
        // Read the candidate spans once for both root selection and page stats.
        // On a full search, avoid materializing the entire spans table.
        let (subset, span_source, marker) = if bounded {
            params.push(int(capacity));
            (
                r#"candidate_spans AS MATERIALIZED (
                SELECT trace_id,service,instance,span_id,parent_id,error
                FROM spans SEMI JOIN seed USING(trace_id)
              ),"#,
                "candidate_spans",
                "UNION ALL SELECT NULL, NULL, 'null' WHERE (SELECT count(*) FROM seed)=?",
            )
        } else {
            ("", "spans", "")
        };
        let sql = format!(
            r#"
          WITH seed AS MATERIALIZED (
            SELECT trace_id,service,instance,root_span_id FROM traces r
            WHERE {root_predicate} {trace_predicate}{seed_limit}
          ), {subset} ranked AS (
            SELECT t.*,count(DISTINCT t.service) OVER (PARTITION BY t.trace_id) service_count,
              row_number() OVER (PARTITION BY t.trace_id ORDER BY
                CASE WHEN coalesce(s.parent_id,'')='' THEN 0 ELSE 1 END,
                t.start_micros,t.service,t.instance,t.root_span_id) rn
            FROM (SELECT * FROM traces WHERE trace_id IN (SELECT trace_id FROM seed)) t
            LEFT JOIN {span_source} s ON s.trace_id=t.trace_id AND s.service=t.service
              AND s.instance=t.instance AND s.span_id=t.root_span_id
          ), page AS MATERIALIZED (
            SELECT r.* FROM ranked r SEMI JOIN seed USING(trace_id,service,instance,root_span_id)
            WHERE r.rn=1
            ORDER BY r.start_micros DESC,r.trace_id DESC LIMIT ?
          ), stats AS (
            SELECT trace_id,count(*) span_count,bool_or(error) has_error FROM {span_source}
            SEMI JOIN page USING(trace_id) GROUP BY trace_id
          )
          SELECT payload FROM (
            SELECT r.start_micros,r.trace_id,to_json(struct_pack(traceId:=r.trace_id,service:=r.service,instance:=r.instance,
            rootName:=r.root_name,startMicros:=r.start_micros,durationMicros:=r.duration_micros,rootSpanId:=r.root_span_id,
            spanCount:=coalesce(st.span_count,0),serviceCount:=r.service_count,error:=coalesce(st.has_error,false)))::VARCHAR payload
            FROM page r LEFT JOIN stats st USING(trace_id)
            {marker}
          ) ORDER BY start_micros DESC NULLS LAST,trace_id DESC
        "#,
            root_predicate = self.root_predicate,
            trace_predicate = self.trace_predicate
        );
        let mut items = db.json(&sql, &params)?;
        // Only a full seed can hide another root. A trailing JSON null (never
        // a trace object) carries this bit even when no winner was in seed.
        let full = items.last().is_some_and(Value::is_null);
        if full {
            items.pop();
        }
        Ok((items, full))
    }
}

pub fn traces(db: Db<'_>, filter: TraceQuery) -> Result<Value> {
    let (mut items, full) = filter.fetch(db, true)?;
    if full && items.len() <= filter.limit {
        items = filter.fetch(db, false)?.0;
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
    // Each validated fragment writes its root and children atomically.
    // Reconstruct complete traces from one indexed lookup. Incomplete
    // fragments (e.g. after retention) and Quack use the summary tables.
    if !db.remote
        && let Some(detail) = indexed_trace(db, id)?
    {
        return Ok(Some(detail));
    }
    summary_trace(db, id)
}

fn indexed_trace(db: Db<'_>, id: &str) -> Result<Option<Value>> {
    let mut statement = db.conn.prepare_cached(
        r#"
        WITH selected AS MATERIALIZED (
            SELECT * FROM spans WHERE trace_id=?
        )
        SELECT s.service, s.instance, span_id, parent_id, kind, component, name,
               start_micros, duration_micros, error, tags_json, root_span_id, p.language
        FROM selected s LEFT JOIN processes p ON p.service=s.service AND p.instance=s.instance"#,
    )?;
    let mut rows = statement.query([id])?;
    let mut spans = Vec::new();
    while let Some(row) = rows.next()? {
        // Only tags contain JSON. Avoid formatting the entire span in DuckDB
        // just to parse it again here, especially for single-span lookups.
        let tags: String = row.get(10)?;
        let tags: Value = serde_json::from_str(&tags).context("invalid trace tags")?;
        spans.push(json!({
            "service": row.get::<_, String>(0)?,
            "instance": row.get::<_, String>(1)?,
            "spanId": row.get::<_, String>(2)?,
            "parentId": row.get::<_, Option<String>>(3)?,
            "kind": row.get::<_, String>(4)?,
            "component": row.get::<_, String>(5)?,
            "name": row.get::<_, String>(6)?,
            "startMicros": row.get::<_, i64>(7)?,
            "durationMicros": row.get::<_, i64>(8)?,
            "error": row.get::<_, bool>(9)?,
            "tags": tags,
            "root": row.get::<_, String>(11)?,
            "lang": row.get::<_, Option<String>>(12)?.as_deref().unwrap_or("unknown")
        }));
    }
    if spans.is_empty() {
        return Ok(None);
    }
    // Match summary_trace's SQL order on the materialized response without
    // allocating a DuckDB sort buffer on every cache miss.
    spans.sort_unstable_by(|a, b| {
        a["startMicros"]
            .as_i64()
            .cmp(&b["startMicros"].as_i64())
            .then_with(|| {
                let keys = ["service", "instance", "spanId"];
                keys.map(|k| a[k].as_str())
                    .cmp(&keys.map(|k| b[k].as_str()))
            })
    });
    let mut roots = Vec::new();
    let mut services = std::collections::BTreeMap::new();
    let mut fragments = std::collections::BTreeMap::new();
    // Input is sorted by time and identity. A parentless fragment
    // takes precedence even if clocks disagree between services.
    let mut first = None;
    let mut parentless = None;
    for span in &mut spans {
        let service = span["service"]
            .as_str()
            .context("missing span service")?
            .to_owned();
        let instance = span["instance"]
            .as_str()
            .context("missing span instance")?
            .to_owned();
        let fields = span.as_object_mut().context("invalid span")?;
        let root = fields.remove("root").context("missing fragment root")?;
        let language = fields.remove("lang").context("missing language")?;
        services
            .entry((service.clone(), instance.clone()))
            .or_insert(language);
        let found = fragments
            .entry((
                service,
                instance,
                root.as_str().context("invalid root")?.to_owned(),
            ))
            .or_insert(false);
        if root == span["spanId"] {
            *found = true;
            first.get_or_insert_with(|| span["service"].clone());
            if span["parentId"].as_str().is_none_or(str::is_empty) {
                parentless.get_or_insert_with(|| span["service"].clone());
            }
        }
        crate::slow_sql::hide_legacy(span);
    }
    for ((service, instance, root), found) in fragments {
        if !found {
            return Ok(None);
        }
        roots.push(json!({"service":service,"instance":instance,"rootSpanId":root}));
    }
    let services=services.into_iter().map(|((service,instance),language)|
        json!({"service":service,"instance":instance,"language":language})).collect();
    Ok(Some(trace_detail(
        id,
        parentless.or(first).context("missing root")?,
        spans,
        services,
        roots,
    )))
}

fn summary_trace(db: Db<'_>, id: &str) -> Result<Option<Value>> {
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
    let mut spans=db.json(r#"
        SELECT to_json(struct_pack(service:=service,instance:=instance,spanId:=span_id,parentId:=parent_id,kind:=kind,
          component:=component,name:=name,startMicros:=start_micros,durationMicros:=duration_micros,error:=error,
          tags:=tags_json::JSON))::VARCHAR FROM spans WHERE trace_id=? ORDER BY start_micros,service,instance,span_id
    "#,&params)?;
    for span in &mut spans {
        crate::slow_sql::hide_legacy(span);
    }
    let services=db.json(r#"
        SELECT to_json(struct_pack(service:=service,instance:=instance,language:=language))::VARCHAR FROM (
          SELECT DISTINCT s.service,s.instance,coalesce(p.language,'unknown') language
          FROM spans s LEFT JOIN processes p ON p.service=s.service AND p.instance=s.instance
          WHERE s.trace_id=? ORDER BY s.service,s.instance
        )
    "#,&params)?;
    Ok(Some(trace_detail(id, service, spans, services, roots)))
}

fn trace_detail(
    id: &str,
    service: Value,
    spans: Vec<Value>,
    services: Vec<Value>,
    roots: Vec<Value>,
) -> Value {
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
    json!({"traceId":id,"service":service,"spans":spans,"services":services,"roots":roots,
                    "podMetricsSupported":true,"requestLogsSupported":true,"applicationErrorsSupported":true,
                    "startMicros":start,"durationMicros":end.saturating_sub(start).max(0),
                    "error":spans.iter().any(|s|s["error"]==true)})
}

pub fn span_pod(
    db: Db<'_>,
    trace: &str,
    span: &str,
    service: &str,
    instance: &str,
) -> Result<Option<Value>> {
    let rows=db.json("SELECT to_json(struct_pack(t:=start_micros,d:=duration_micros,tags:=tags_json::JSON))::VARCHAR
        FROM spans WHERE trace_id=? AND span_id=? AND service=? AND instance=?",
        &[text(trace),text(span),text(service),text(instance)])?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let tags = &row["tags"];
    let Some(uid) = tags["k8s.pod.uid"]
        .as_str()
        .filter(|uid| !uid.is_empty() && !uid.contains('/'))
    else {
        return Ok(Some(json!({"status":"missing_uid"})));
    };
    let start = row["t"].as_i64().context("span start")?;
    let duration = row["d"].as_i64().context("span duration")?;
    let from = (start / 1000).saturating_sub(300_000).max(0);
    let to = start.saturating_add(duration).saturating_add(999) / 1000 + 300_000;
    // The deployed kubelet profile encodes UID/namespace/pod/cluster/node.
    let mut sql = String::from(
        "SELECT DISTINCT instance FROM otlp_metric_points
        WHERE service='infra.kubernetes' AND timestamp_ms BETWEEN ? AND ?
        AND metric_name IN ('k8s.pod.cpu.usage','k8s.pod.memory.working_set')
        AND starts_with(instance,?) AND len(string_split(instance,'/'))=5",
    );
    let mut params = vec![int(from), int(to), text(format!("{uid}/"))];
    for (field, index) in [
        ("k8s.namespace.name", 2),
        ("k8s.pod.name", 3),
        ("k8s.cluster.name", 4),
        ("k8s.node.name", 5),
    ] {
        if let Some(value) = tags[field].as_str() {
            sql.push_str(&format!(" AND split_part(instance,'/',{index})=?"));
            params.push(text(value));
        }
    }
    sql.push_str(" LIMIT 2");
    let targets = db.strings(&sql, &params)?;
    Ok(Some(match targets.as_slice() {
        [target] => {
            json!({"status":"matched","service":"infra.kubernetes","instance":target,"fromMs":from,"toMs":to})
        }
        [] => json!({"status":"no_samples"}),
        _ => json!({"status":"ambiguous"}),
    }))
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
            timestamp:=l.timestamp_ms,level:=l.level,logger:=l.logger,message:=l.message))::VARCHAR
        FROM (SELECT *, 'ERROR' AS level FROM application_errors UNION ALL
              SELECT trace_id,span_id,event_id,timestamp_ms,logger,message,level FROM application_logs
              WHERE level IN ('ERROR','FATAL')) l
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
    let base = if option(query, "view") == Some("hostOverview") {
        ensure!(service == "infra.host", "hostOverview requires infra.host");
        "WHERE metric_name IN ('system.cpu.utilization','system.memory.usage','system.filesystem.usage')"
    } else {
        ""
    };
    let mut sql = r#"
        WITH points AS NOT MATERIALIZED (
          SELECT service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,
                 labels_hash AS series_hash, NULL::VARCHAR AS metadata_json, 0::BIGINT AS time_nanos
          FROM metrics {base}
          UNION ALL
          SELECT service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,
                 series_hash,metadata_json,time_nanos
          FROM otlp_metric_points {base}
        ), selected AS (
          SELECT service,instance,coalesce(language,'') lang,timestamp_ms
          FROM points WHERE service=?
    "#
    .replace("{base}", base);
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

pub fn encode_metrics(
    service: String,
    mut snapshots: Vec<String>,
    limit: usize,
) -> Result<Vec<u8>> {
    let truncated = snapshots.len() > limit;
    snapshots.truncate(limit);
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
pub fn process_filter(query: &Query) -> Result<Statement> {
    let limit = limit(query, 50, 1, 100)?;
    let mut sql = match option(query, "view") {
        Some("directory") => String::from(
            "SELECT json_object('service',service,'instance',instance,'lastSeen',last_seen_ms,
             'language',language,'pid',pid,'host',host,'runtime',runtime)::VARCHAR
             FROM processes WHERE true"),
        Some("instances") => String::from(
            "SELECT json_object('service',service,'instance',instance)::VARCHAR FROM processes WHERE true"),
        _ => String::from(
            "SELECT json_object('service',service,'instance',instance,'lastSeen',last_seen_ms)::VARCHAR
             FROM processes WHERE service IN ('infra.host','infra.kubernetes','infra.redis','infra.kafka',
             'infra.postgresql','infra.mysql','infra.nginx')"),
    };
    let mut params = Vec::new();
    add(
        &mut sql,
        &mut params,
        " AND service=?",
        option(query, "service").map(text),
    );
    add(
        &mut sql,
        &mut params,
        " AND contains(lower(instance),lower(?))",
        option(query, "q").map(text),
    );
    match (query.get("afterService"), query.get("afterInstance")) {
        (Some(service), Some(instance)) => {
            sql.push_str(" AND (service,instance)>(?,?)");
            params.extend([text(service), text(instance)]);
        }
        (None, None) => {}
        _ => anyhow::bail!("afterService and afterInstance must be supplied together"),
    }
    sql.push_str(" ORDER BY service,instance LIMIT ?");
    params.push(int(limit as i64 + 1));
    Ok(Statement { sql, params, limit })
}

pub fn process_page(db: Db<'_>, filter: Statement) -> Result<Value> {
    let mut rows = db.json(&filter.sql, &filter.params)?;
    let has_more = rows.len() > filter.limit;
    rows.truncate(filter.limit);
    Ok(json!({"targets":rows,"hasMore":has_more}))
}

pub fn process_detail(db: Db<'_>, service: &str, instance: Option<&str>) -> Result<Value> {
    let mut sql = String::from("SELECT json_object('service',service,'instance',instance,'lastSeen',last_seen_ms,
        'language',language,'pid',pid,'host',host,'startedAt',started_at_ms,'source',payload_json::JSON->'source',
        'environment',payload_json::JSON->'environment','agentVersion',payload_json::JSON->'agentVersion',
        'maxHeapBytes',payload_json::JSON->'maxHeapBytes','vmOptions',payload_json::JSON->'vmOptions')::VARCHAR
        FROM processes WHERE service=?");
    let mut params = vec![text(service)];
    add(&mut sql, &mut params, " AND instance=?", instance.map(text));
    sql.push_str(" ORDER BY last_seen_ms DESC,instance LIMIT 1");
    Ok(json!({"process":db.json(&sql,&params)?.pop()}))
}

pub fn service_names(db: Db<'_>) -> Result<Value> {
    Ok(
        json!({"services":db.strings("SELECT DISTINCT service FROM processes ORDER BY service", &[])?}),
    )
}

pub fn processes(db: Db<'_>) -> Result<Value> {
    Ok(json!({"processes":db.json(
        "SELECT json_merge_patch(payload_json,json_object('lastSeen',last_seen_ms))::VARCHAR FROM processes ORDER BY service,instance", &[])?}))
}
pub fn events(db: Db<'_>, limit: i64) -> Result<Value> {
    Ok(json!({"events":db.json(
        "SELECT payload_json FROM events ORDER BY timestamp_ms DESC,event_id DESC LIMIT ?", &[int(limit.max(0))])?}))
}
pub fn database_blocks(db: Db<'_>) -> Result<Value> {
    Ok(db.conn.query_row(
        "SELECT block_size, total_blocks, used_blocks, free_blocks FROM pragma_database_size()
         WHERE database_name = current_database()",
        [],
        |row| {
            Ok(json!({
                "blockSize":row.get::<_,i64>(0)?, "totalBlocks":row.get::<_,i64>(1)?,
                "usedBlocks":row.get::<_,i64>(2)?, "freeBlocks":row.get::<_,i64>(3)?
            }))
        },
    )?)
}

pub fn counts(db: Db<'_>) -> Result<Value> {
    Ok(db.json(r#"
        SELECT to_json(struct_pack(traces:=(SELECT count(DISTINCT trace_id) FROM traces),spans:=(SELECT count(*) FROM spans),
          metrics:=(SELECT count(*) FROM metrics)+(SELECT count(*) FROM otlp_metric_points),events:=(SELECT count(*) FROM events),processes:=(SELECT count(*) FROM processes),
          alertRules:=(SELECT count(*) FROM alert_rules),alertEvents:=(SELECT count(*) FROM alert_events),
          requestLogs:=(SELECT count(*) FROM request_logs),
          applicationLogs:=(SELECT count(*) FROM application_logs),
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
    fn infrastructure_pages_across_services_without_using_process_payloads() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec(
            "INSERT INTO processes(service, instance, last_seen_ms, payload_json)
            VALUES ('orders','cache',1,'{}'),('infra.host','Cache_1',3,'{}'),
                   ('infra.redis','Cache_1',2,'{}'),('infra.redis','cacheX1',4,'{}')",
        )?;
        let mut q = Query::from([("limit".into(), "1".into()), ("q".into(), "CACHE_".into())]);
        let read = |q: &Query| process_page(db, process_filter(q)?);
        let first = read(&q)?;
        assert_eq!(
            first,
            json!({"targets":[{"service":"infra.host","instance":"Cache_1","lastSeen":3}],"hasMore":true})
        );
        q.insert("afterService".into(), "infra.host".into());
        assert!(process_filter(&q).is_err());
        q.insert("afterInstance".into(), "Cache_1".into());
        assert_eq!(
            read(&q)?,
            json!({"targets":[{"service":"infra.redis","instance":"Cache_1","lastSeen":2}],"hasMore":false})
        );
        q.insert("service".into(), "orders".into());
        assert_eq!(read(&q)?["targets"], json!([]));
        Ok(())
    }

    #[test]
    fn directory_and_picker_keep_registration_details_out_of_pages() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec(r#"INSERT INTO processes(service,instance,last_seen_ms,payload_json)
            VALUES ('orders','first',1,'{"agentVersion":"1.0","vmOptions":"-Xmx256m","extra":"private"}'),
                   ('orders','second',2,'{}'), ('worker','first',3,'{}')"#)?;
        assert_eq!(service_names(db)?["services"], json!(["orders", "worker"]));
        let mut q = Query::from([
            ("view".into(), "instances".into()),
            ("service".into(), "orders".into()),
            ("limit".into(), "1".into()),
        ]);
        let page = process_page(db, process_filter(&q)?)?;
        assert_eq!(
            page,
            json!({"targets":[{"service":"orders","instance":"first"}],"hasMore":true})
        );
        q.insert("view".into(), "directory".into());
        let rows = process_page(db, process_filter(&q)?)?;
        assert_eq!(rows["targets"][0]["lastSeen"], 1);
        assert!(rows["targets"][0].get("vmOptions").is_none());
        let detail = process_detail(db, "orders", Some("first"))?;
        assert_eq!(detail["process"]["vmOptions"], "-Xmx256m");
        assert!(detail["process"].get("extra").is_none());
        assert_eq!(
            process_detail(db, "orders", None)?["process"]["instance"],
            "second"
        );
        assert!(process_detail(db, "worker", Some("second"))?["process"].is_null());
        Ok(())
    }

    #[test]
    fn pod_link_requires_identity_and_window() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec(r#"INSERT INTO spans VALUES
            ('trace','orders','one','span','span',NULL,'ENTRY','http','/slow',1000000000,850000,false,'{}')"#)?;
        let lookup = || span_pod(db, "trace", "span", "orders", "one").map(Option::unwrap);
        assert_eq!(lookup()?["status"], "missing_uid");
        db.exec(r#"UPDATE spans SET tags_json='{"k8s.pod.uid":"old"}';
            INSERT INTO otlp_metric_points
            SELECT 'infra.kubernetes',target,'unknown',t,t::BIGINT*1000000,'k8s.pod.cpu.usage','gauge',1,'{}','s','{}'
            FROM (VALUES ('new/ns/orders/c/node',1000000),('old/ns/orders/c/node',1600000)) fixture(target,t)"#)?;
        assert_eq!(lookup()?["status"], "no_samples");
        db.exec("INSERT INTO otlp_metric_points SELECT 'infra.kubernetes',target,'unknown',1000000,1000000000000,
            'k8s.pod.cpu.usage','gauge',1,'{}','s','{}' FROM (VALUES ('old/ns/orders/c/node'),
            ('old/ns/orders/d/node')) fixture(target)")?;
        assert_eq!(lookup()?["status"], "ambiguous");
        db.exec(r#"UPDATE spans SET tags_json='{"k8s.pod.uid":"old","k8s.cluster.name":"c"}'"#)?;
        let target = lookup()?;
        assert_eq!(target["instance"], "old/ns/orders/c/node");
        assert_eq!(target["fromMs"], 700000);
        assert_eq!(target["toMs"], 1300850);
        assert!(span_pod(db, "trace", "span", "orders", "another")?.is_none());
        Ok(())
    }

    #[test]
    fn indexed_trace_matches_summary_for_reordered_fragments() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec("INSERT INTO traces VALUES
            ('t','web','a','r','request',100,30,false,1,0),
            ('t','app','b','s','stock',90,20,true,2,0),
            ('t','app','b','x','async',120,20,false,1,0);
            INSERT INTO spans SELECT trace_id,service,instance,root_span_id,root_span_id,
                CASE WHEN root_name='request' THEN NULL ELSE 'r' END,
                'ENTRY','http',root_name,start_micros,duration_micros,error,'{}' FROM traces;
            INSERT INTO spans VALUES ('t','app','b','s','j','s','EXIT','jdbc','sensitive',115,5,false,'{}');
            INSERT INTO processes(service,instance,language,last_seen_ms,payload_json) VALUES ('web','a','java',1,'{}')")?;
        let indexed = indexed_trace(db, "t")?.unwrap();
        assert_eq!(indexed, summary_trace(db, "t")?.unwrap());
        assert_eq!(indexed["service"], "web");
        assert_eq!(indexed["durationMicros"], 50);
        assert!(!indexed.to_string().contains("sensitive"));
        db.exec(r#"UPDATE spans SET start_micros=100, tags_json='{"unicode":"订单","nested":[true,3]}';
            UPDATE traces SET start_micros=100;
            INSERT INTO spans VALUES ('t','app','b','s','a','s','EXIT','http','other',100,1,false,'{}')"#)?;
        let tied = indexed_trace(db, "t")?.unwrap();
        assert_eq!(tied, summary_trace(db, "t")?.unwrap());
        assert_eq!(tied["spans"][0]["spanId"], "a");
        assert_eq!(tied["spans"][1]["spanId"], "j");
        assert_eq!(tied["spans"][1]["tags"], json!({"db.type": "jdbc"}));
        assert_eq!(tied["spans"][2]["spanId"], "s");
        assert_eq!(tied["spans"][2]["tags"]["unicode"], "订单");
        assert_eq!(tied["spans"][2]["tags"]["nested"], json!([true, 3]));
        db.exec("DELETE FROM spans WHERE span_id='s'")?;
        assert!(indexed_trace(db, "t")?.is_none());
        assert_eq!(trace(db, "t")?, summary_trace(db, "t")?);
        assert!(trace(db, "absent")?.is_none());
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
        let (rows, full) = trace_filter(&q)?.fetch(db, true)?;
        assert!(full && rows.is_empty());
        let page = traces(db, trace_filter(&q)?)?;
        assert_eq!(page["traces"][0]["traceId"], "b");
        assert_eq!(page["hasMore"], true);
        q.insert("cursor".into(), page["nextCursor"].as_str().unwrap().into());
        let (rows, full) = trace_filter(&q)?.fetch(db, true)?;
        assert!(!full);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows, trace_filter(&q)?.fetch(db, false)?.0);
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
        assert_eq!(matched["traces"][0]["serviceCount"], 2);
        assert_eq!(matched["traces"][0]["error"], true);
        Ok(())
    }

    #[test]
    fn candidate_stats_include_spans_outside_root_window() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.exec(include_str!("schema.sql"))?;
        db.exec(
            "INSERT INTO traces VALUES ('x','orders','a','r','order',10,50,false,1,0),
                    ('x','orders','b','s','retry',20,20,false,1,0);
                 INSERT INTO spans VALUES
                    ('x','orders','a','r','r',NULL,'ENTRY','http','order',10,50,false,'{}'),
                    ('x','orders','b','s','s','r','ENTRY','http','retry',20,20,false,'{}'),
                    ('x','orders','b','s','sql','s','EXIT','jdbc','db',22,5,true,'{}')",
        )?;
        let q = Query::from([("toMicros".into(), "15".into())]);
        let filter = trace_filter(&q)?;
        let (rows, full) = filter.fetch(db, true)?;
        assert!(!full);
        assert_eq!(rows, filter.fetch(db, false)?.0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["spanCount"], 3);
        assert_eq!(rows[0]["serviceCount"], 1);
        assert_eq!(rows[0]["error"], true);
        let q = Query::from([("toMicros".into(), "5".into())]);
        assert_eq!(trace_filter(&q)?.fetch(db, true)?, (vec![], false));
        Ok(())
    }
}
