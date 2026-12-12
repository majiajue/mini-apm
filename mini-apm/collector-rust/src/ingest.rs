use crate::db::{Db, expression, int, text};
use anyhow::{Result, ensure};
use duckdb::{appender_params_from_iter, types::Value as D};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub enum Kind {
    Trace,
    OtlpSpan,
    Metric,
    OtlpMetric,
    Event,
    Process,
    RequestLogs,
    ApplicationErrors,
}

impl Kind {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "traces" => Self::Trace,
            "metrics" => Self::Metric,
            "events" => Self::Event,
            "processes" => Self::Process,
            "request-logs" => Self::RequestLogs,
            "application-errors" => Self::ApplicationErrors,
            _ => return None,
        })
    }
}

fn required<'a>(node: &'a Value, key: &str) -> Result<&'a str> {
    node[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("invalid {key}"))
}

fn integer(node: &Value, key: &str) -> Result<i64> {
    node[key]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("invalid {key}"))
}

pub fn hex_id(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn validate(kind: Kind, node: &Value) -> Result<()> {
    match kind {
        Kind::RequestLogs => return validate_request_logs(node),
        Kind::ApplicationErrors => return validate_application_errors(node),
        _ => {}
    }
    required(node, "service")?;
    required(node, "instance")?;
    match kind {
        Kind::Trace | Kind::OtlpSpan => {
            let root = required(node, "rootSpanId")?;
            ensure!(
                hex_id(root, 16) && hex_id(required(node, "traceId")?, 32),
                "invalid trace ID"
            );
            let spans = node["spans"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("invalid spans"))?;
            ensure!(
                spans.iter().any(|span| span["spanId"] == root),
                "missing root span"
            );
            for span in spans {
                ensure!(hex_id(required(span, "spanId")?, 16), "invalid span ID");
                ensure!(
                    span["parentId"].as_str().is_none_or(|s| hex_id(s, 16)),
                    "invalid parent ID"
                );
                for name in ["kind", "component", "name"] {
                    required(span, name)?;
                }
                for name in ["startMicros", "durationMicros"] {
                    integer(span, name)?;
                }
                ensure!(span["tags"].is_object(), "invalid tags");
            }
        }
        Kind::OtlpMetric => unreachable!("OTLP metrics are normalized before the writer"),
        Kind::Metric => {
            integer(node, "timestamp")?;
            for metric in node["metrics"]
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("invalid metrics"))?
            {
                required(metric, "name")?;
                required(metric, "type")?;
                ensure!(
                    metric["value"].as_f64().is_some() && metric["labels"].is_object(),
                    "invalid metric"
                );
            }
        }
        Kind::Event => {
            integer(node, "timestamp")?;
            required(node, "type")?;
        }
        Kind::Process => {}
        Kind::RequestLogs | Kind::ApplicationErrors => unreachable!(),
    }
    Ok(())
}

fn log_entries(node: &Value) -> Result<&Vec<Value>> {
    let entries = node["entries"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid entries"))?;
    ensure!((1..=128).contains(&entries.len()), "invalid log batch size");
    for row in entries {
        ensure!(
            hex_id(required(row, "traceId")?, 32) && hex_id(required(row, "spanId")?, 16),
            "invalid correlation IDs"
        );
        ensure!(
            (1..=253402300799999).contains(&integer(row, "timestamp")?),
            "invalid log timestamp"
        );
    }
    Ok(entries)
}

fn validate_request_logs(node: &Value) -> Result<()> {
    for row in log_entries(node)? {
        ensure!(
            (100..=599).contains(&integer(row, "status")?),
            "invalid HTTP status"
        );
        let method = required(row, "method")?;
        ensure!(
            method.len() <= 16 && method.bytes().all(|b| b.is_ascii_uppercase() || b == b'-'),
            "invalid HTTP method"
        );
        let path = required(row, "path")?;
        ensure!(
            path.len() <= 2048
                && (path.starts_with('/') || path == "*")
                && !path.chars().any(|c| c.is_control() || c == '?' || c == '#'),
            "invalid HTTP path"
        );
    }
    Ok(())
}

fn validate_application_errors(node: &Value) -> Result<()> {
    for row in log_entries(node)? {
        ensure!(hex_id(required(row, "eventId")?, 64), "invalid event ID");
        ensure!(row["level"] == "ERROR", "invalid log level");
        let logger = required(row, "logger")?;
        ensure!(
            logger.len() <= 256 && !logger.chars().any(char::is_control),
            "invalid logger"
        );
        let message = required(row, "message")?;
        ensure!(
            message.len() <= 8192
                && !message
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'),
            "invalid message"
        );
    }
    Ok(())
}

type Row = Vec<D>;
type Key = Vec<String>;

struct Table {
    name: &'static str,
    columns: &'static str,
    keys: &'static [usize],
    ignored: Option<&'static str>,
    json: Option<&'static str>,
}

const TRACES: Table = Table {
    name: "traces",
    columns: "trace_id,service,instance,root_span_id,root_name,start_micros,duration_micros,error,span_count,ingested_at_ms",
    keys: &[0, 1, 2, 3],
    ignored: Some("ingested_at_ms"),
    json: None,
};
const SPANS: Table = Table {
    name: "spans",
    columns: "trace_id,service,instance,root_span_id,span_id,parent_id,kind,component,name,start_micros,duration_micros,error,tags_json",
    keys: &[0, 1, 2, 4],
    ignored: None,
    json: Some("tags_json"),
};
const METRICS: Table = Table {
    name: "metrics",
    columns: "service,instance,language,timestamp_ms,metric_name,metric_type,value,labels_json,labels_hash",
    keys: &[0, 1, 3, 4, 8],
    ignored: None,
    json: Some("labels_json"),
};
const OTLP_METRICS: Table = Table {
    name: "otlp_metric_points",
    columns: "service,instance,language,timestamp_ms,time_nanos,metric_name,metric_type,value,labels_json,series_hash,metadata_json",
    keys: &[0, 1, 4, 5, 9],
    ignored: None,
    json: None,
};
const EVENTS: Table = Table {
    name: "events",
    columns: "event_id,service,instance,timestamp_ms,event_type,message,payload_json",
    keys: &[0],
    ignored: None,
    json: Some("payload_json"),
};
const REQUEST_LOGS: Table = Table {
    name: "request_logs",
    columns: "trace_id,span_id,timestamp_ms,method,path,status",
    keys: &[0, 1, 2, 3, 4, 5],
    ignored: None,
    json: None,
};
const APPLICATION_ERRORS: Table = Table {
    name: "application_errors",
    columns: "trace_id,span_id,event_id,timestamp_ms,logger,message",
    keys: &[0, 1, 2],
    ignored: None,
    json: None,
};
const PROCESSES: Table = Table {
    name: "processes",
    columns: "service,instance,language,pid,host,runtime,started_at_ms,last_seen_ms,payload_json",
    keys: &[0, 1],
    ignored: None,
    json: None,
};
const SEEN: Table = Table {
    name: "seen",
    columns: "service,instance,last_seen_ms",
    keys: &[0, 1],
    ignored: None,
    json: None,
};

pub fn init_writer(db: Db<'_>) -> Result<()> {
    if db.remote {
        return Ok(());
    }
    for table in [
        &TRACES,
        &SPANS,
        &METRICS,
        &OTLP_METRICS,
        &EVENTS,
        &PROCESSES,
        &REQUEST_LOGS,
        &APPLICATION_ERRORS,
    ] {
        db.exec(&format!(
            "CREATE TEMP TABLE batch_{} AS SELECT {} FROM {} WHERE false",
            table.name, table.columns, table.name
        ))?;
    }
    db.exec("CREATE TEMP TABLE batch_seen (service VARCHAR,instance VARCHAR,last_seen_ms BIGINT)")
}

fn value(node: &Value, key: &str) -> D {
    node[key].as_str().map(text).unwrap_or(D::Null)
}

fn optional_int(node: &Value, key: &str) -> D {
    node[key].as_i64().map(int).unwrap_or(D::Null)
}

fn number(node: &Value, key: &str) -> D {
    int(node[key].as_i64().unwrap())
}

fn boolean(node: &Value, key: &str) -> bool {
    match &node[key] {
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_i64().is_some_and(|n| n != 0),
        Value::String(value) => value == "true",
        _ => false,
    }
}

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

// Format floating values with Java's plain/scientific boundaries for the persisted hash keys.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            format!(
                "{{{}}}",
                fields
                    .into_iter()
                    .map(|(key, value)| { format!("{}:{}", quoted(key), canonical(value)) })
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        Value::Array(values) => format!(
            "[{}]",
            values.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::String(s) => quoted(s),
        Value::Number(n) if n.is_f64() => {
            let value = n.as_f64().unwrap();
            if value == 0.0 || (1e-3..1e7).contains(&value.abs()) {
                let mut result = value.to_string();
                if !result.contains('.') {
                    result.push_str(".0");
                }
                result
            } else {
                let scientific = format!("{value:e}");
                let (mantissa, exponent) = scientific.split_once('e').unwrap();
                let decimal = if mantissa.contains('.') { "" } else { ".0" };
                format!("{mantissa}{decimal}E{exponent}")
            }
        }
        _ => value.to_string(),
    }
}

fn quoted(value: &str) -> String {
    // Jackson emits uppercase hex escapes for control characters.
    let mut output = String::with_capacity(value.len() + 2);
    output.push('"');
    for c in value.chars() {
        match c {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{8}' => output.push_str("\\b"),
            '\u{c}' => output.push_str("\\f"),
            '\0'..='\u{1f}' => output.push_str(&format!("\\u{:04X}", c as u32)),
            _ => output.push(c),
        }
    }
    output.push('"');
    output
}

fn insert(rows: &mut BTreeMap<Key, Row>, table: &Table, row: Row) -> Result<()> {
    let key = table
        .keys
        .iter()
        .map(|&i| match &row[i] {
            D::Text(v) => v.clone(),
            D::BigInt(n) => n.to_string(),
            _ => unreachable!(),
        })
        .collect();
    if let Some(previous) = rows.get(&key) {
        ensure!(previous == &row, "conflicting {} content", table.name);
    } else {
        rows.insert(key, row);
    }
    Ok(())
}

pub fn write<'a>(db: Db<'_>, tasks: impl Iterator<Item = (Kind, &'a Value)>) -> Result<()> {
    let now = crate::now();
    let mut traces = BTreeMap::new();
    let mut spans = BTreeMap::new();
    let mut metrics = BTreeMap::new();
    let mut otlp_metrics = BTreeMap::new();
    let mut otlp_processes = BTreeMap::new();
    let mut events = BTreeMap::new();
    let mut request_logs = BTreeMap::new();
    let mut application_errors = BTreeMap::new();
    let mut processes = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (kind, node) in tasks {
        if let Kind::RequestLogs = kind {
            for row in node["entries"].as_array().unwrap() {
                insert(
                    &mut request_logs,
                    &REQUEST_LOGS,
                    vec![
                        value(row, "traceId"),
                        value(row, "spanId"),
                        number(row, "timestamp"),
                        value(row, "method"),
                        value(row, "path"),
                        number(row, "status"),
                    ],
                )?;
            }
            continue;
        }
        if let Kind::ApplicationErrors = kind {
            for row in node["entries"].as_array().unwrap() {
                insert(
                    &mut application_errors,
                    &APPLICATION_ERRORS,
                    vec![
                        value(row, "traceId"),
                        value(row, "spanId"),
                        value(row, "eventId"),
                        number(row, "timestamp"),
                        value(row, "logger"),
                        value(row, "message"),
                    ],
                )?;
            }
            continue;
        }
        let service = node["service"].as_str().unwrap();
        let instance = node["instance"].as_str().unwrap();
        seen.insert((service, instance));
        match kind {
            Kind::Trace | Kind::OtlpSpan => {
                let id = value(node, "traceId");
                let root_id = value(node, "rootSpanId");
                let children = node["spans"].as_array().unwrap();
                let root = children
                    .iter()
                    .find(|span| span["spanId"] == node["rootSpanId"])
                    .unwrap();
                // Linked OTLP fragments must remain searchable, but client and internal child
                // spans do not represent additional requests in overview and alert aggregates.
                let summary_count = if matches!(kind, Kind::OtlpSpan)
                    && root["parentId"].is_string()
                    && root["kind"] != "ENTRY"
                {
                    0
                } else {
                    children.len() as i64
                };
                insert(
                    &mut traces,
                    &TRACES,
                    vec![
                        id.clone(),
                        text(service),
                        text(instance),
                        root_id.clone(),
                        value(root, "name"),
                        number(root, "startMicros"),
                        number(root, "durationMicros"),
                        D::Boolean(children.iter().any(|s| boolean(s, "error"))),
                        int(summary_count),
                        int(now),
                    ],
                )?;
                for span in children {
                    insert(
                        &mut spans,
                        &SPANS,
                        vec![
                            id.clone(),
                            text(service),
                            text(instance),
                            root_id.clone(),
                            value(span, "spanId"),
                            value(span, "parentId"),
                            value(span, "kind"),
                            value(span, "component"),
                            value(span, "name"),
                            number(span, "startMicros"),
                            number(span, "durationMicros"),
                            D::Boolean(boolean(span, "error")),
                            text(canonical(&span["tags"])),
                        ],
                    )?;
                }
            }
            Kind::Metric => {
                for metric in node["metrics"].as_array().unwrap() {
                    let labels = canonical(&metric["labels"]);
                    let key = hash(&labels);
                    insert(
                        &mut metrics,
                        &METRICS,
                        vec![
                            text(service),
                            text(instance),
                            value(node, "language"),
                            number(node, "timestamp"),
                            value(metric, "name"),
                            value(metric, "type"),
                            D::Double(metric["value"].as_f64().unwrap()),
                            text(labels),
                            text(key),
                        ],
                    )?;
                }
            }
            Kind::OtlpMetric => {
                let labels = canonical(&node["labels"]);
                let identity = serde_json::json!([
                    node["labels"],
                    node["type"],
                    node["otlp"]["unit"],
                    node["otlp"]["scope"]
                ]);
                insert(
                    &mut otlp_metrics,
                    &OTLP_METRICS,
                    vec![
                        text(service),
                        text(instance),
                        value(node, "language"),
                        number(node, "timestamp"),
                        number(node, "timeNanos"),
                        value(node, "name"),
                        value(node, "type"),
                        node["value"].as_f64().map(D::Double).unwrap_or(D::Null),
                        text(labels),
                        text(hash(&canonical(&identity))),
                        text(canonical(&node["otlp"])),
                    ],
                )?;
                otlp_processes
                    .entry((service, instance))
                    .or_insert_with(|| {
                        vec![
                    text(service), text(instance), value(node, "language"),
                    D::Null, D::Null, D::Null, D::Null, int(now),
                    text(serde_json::json!({
                        "service": service, "instance": instance, "language": node["language"],
                        "source": "otlp"
                    }).to_string()),
                ]
                    });
            }
            Kind::Event => {
                let payload = canonical(node);
                insert(
                    &mut events,
                    &EVENTS,
                    vec![
                        text(hash(&payload)),
                        text(service),
                        text(instance),
                        number(node, "timestamp"),
                        value(node, "type"),
                        value(node, "message"),
                        text(payload),
                    ],
                )?;
            }
            Kind::Process => {
                processes.insert(
                    (service, instance),
                    vec![
                        text(service),
                        text(instance),
                        value(node, "language"),
                        optional_int(node, "pid"),
                        value(node, "host"),
                        value(node, "runtime"),
                        optional_int(node, "startedAt"),
                        int(now),
                        text(node.to_string()),
                    ],
                );
            }
            Kind::RequestLogs | Kind::ApplicationErrors => unreachable!(),
        }
    }
    for (table, rows) in [
        (&TRACES, traces),
        (&SPANS, spans),
        (&METRICS, metrics),
        (&OTLP_METRICS, otlp_metrics),
        (&EVENTS, events),
        (&APPLICATION_ERRORS, application_errors),
    ] {
        flush(db, table, rows.into_values(), |db, source| {
            write_rows(db, table, source)
        })?;
    }
    flush(
        db,
        &REQUEST_LOGS,
        request_logs.into_values(),
        |db, source| {
            db.exec(&format!(
                "INSERT INTO request_logs SELECT * FROM {source} ON CONFLICT DO NOTHING"
            ))
        },
    )?;
    flush(db, &PROCESSES, processes.into_values(), |db, source| {
        db.exec(&format!(
        "INSERT INTO processes SELECT * FROM {source} ON CONFLICT (service,instance) DO UPDATE SET
         language=excluded.language,pid=excluded.pid,host=excluded.host,runtime=excluded.runtime,
         started_at_ms=excluded.started_at_ms,last_seen_ms=excluded.last_seen_ms,payload_json=excluded.payload_json"
    ))
    })?;
    flush(
        db,
        &PROCESSES,
        otlp_processes.into_values(),
        |db, source| {
            db.exec(&format!(
                "INSERT INTO processes SELECT * FROM {source} ON CONFLICT DO NOTHING"
            ))
        },
    )?;
    flush(
        db,
        &SEEN,
        seen.into_iter()
            .map(|(s, i)| vec![text(s), text(i), int(now)]),
        |db, source| {
            db.exec(&format!(
        "UPDATE processes p SET last_seen_ms=s.last_seen_ms FROM {source} WHERE p.service=s.service AND p.instance=s.instance"
    ))
        },
    )?;
    Ok(())
}

fn write_rows(db: Db<'_>, table: &Table, source: &str) -> Result<()> {
    let columns: Vec<_> = table.columns.split(',').collect();
    let join = table
        .keys
        .iter()
        .map(|&i| format!("t.{0}=s.{0}", columns[i]))
        .collect::<Vec<_>>()
        .join(" AND ");
    let differs = columns.iter().enumerate()
        .filter(|(i,c)| !table.keys.contains(i) && Some(**c)!=table.ignored && Some(**c)!=table.json)
        .map(|(_,c)| if *c=="value" {
            "(t.value IS DISTINCT FROM s.value OR signbit(t.value) IS DISTINCT FROM signbit(s.value))".into()
        } else { format!("t.{c} IS DISTINCT FROM s.{c}") }).collect::<Vec<_>>().join(" OR ");
    let differs = if differs.is_empty() {
        "false"
    } else {
        &differs
    };
    let projection = table.json.map_or_else(
        || "json_array(true)".into(),
        |c| format!("json_array(({differs}),t.{c},s.{c})"),
    );
    let json_difference = table
        .json
        .map_or_else(String::new, |c| format!(" OR t.{c} IS DISTINCT FROM s.{c}"));
    let existing = db.json(&format!(
        "SELECT {projection}::VARCHAR FROM {} t JOIN {source} ON {join} WHERE ({differs}){json_difference}",table.name
    ), &[])?;
    for duplicate in existing {
        ensure!(
            duplicate[0] == false
                && serde_json::from_str::<Value>(duplicate[1].as_str().unwrap())?
                    == serde_json::from_str::<Value>(duplicate[2].as_str().unwrap())?,
            "conflicting {} content",
            table.name
        );
    }
    db.exec(&format!(
        "INSERT INTO {0} ({1}) SELECT s.* FROM {source} WHERE NOT EXISTS
                      (SELECT 1 FROM {0} t WHERE {join})",
        table.name, table.columns
    ))
}

fn flush(
    db: Db<'_>,
    table: &Table,
    rows: impl Iterator<Item = Row>,
    work: impl Fn(Db<'_>, &str) -> Result<()>,
) -> Result<()> {
    let mut rows = rows.peekable();
    if rows.peek().is_none() {
        return Ok(());
    }
    if !db.remote {
        let stage = format!("batch_{}", table.name);
        db.exec(&format!("DELETE FROM {stage}"))?;
        {
            let mut appender = db.conn.appender(&stage)?;
            for row in rows {
                appender.append_row(appender_params_from_iter(row.iter()))?;
            }
            appender.flush()?;
        }
        return work(db, &format!("{stage} s"));
    }
    let mut tuples = Vec::new();
    let mut bytes = 0;
    for row in rows {
        let values = row
            .iter()
            .zip(table.columns.split(','))
            .map(|(value, column)| {
                if *value == D::Null {
                    Ok(match column {
                        "pid" | "started_at_ms" => "NULL::BIGINT",
                        "value" => "NULL::DOUBLE",
                        _ => "NULL::VARCHAR",
                    }
                    .into())
                } else {
                    expression(value)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let tuple = format!("({})", values.join(","));
        if !tuples.is_empty() && (tuples.len() == 1000 || bytes + tuple.len() > 256 * 1024) {
            work(
                db,
                &format!("(VALUES {}) s({})", tuples.join(","), table.columns),
            )?;
            tuples.clear();
            bytes = 0;
        }
        bytes += tuple.len() + 1;
        tuples.push(tuple);
    }
    work(
        db,
        &format!("(VALUES {}) s({})", tuples.join(","), table.columns),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canonical_event_values_are_stable_across_object_order_and_escaping() {
        let value = json!({"z":"\u{1f}☕", "a":[1.0,1e-4,1e7,"'?\""]});
        assert_eq!(
            canonical(&value),
            r#"{"a":[1.0,1.0E-4,1.0E7,"'?\""],"z":"\u001F☕"}"#
        );
    }
}
