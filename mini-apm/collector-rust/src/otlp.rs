use crate::{
    Api, ApiError, App, auth, decode_body, ingest::Kind, observe_intake, redaction, storage,
    wire_body,
};
use axum::{
    Extension, Router,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use opentelemetry_proto::tonic::{
    collector::{
        logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse},
        metrics::v1::{ExportMetricsPartialSuccess, ExportMetricsServiceResponse},
        trace::v1::{
            ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse,
        },
    },
    common::v1::{AnyValue, KeyValue, any_value},
    logs::v1::LogRecord,
    trace::v1::{Span, span::SpanKind, status::StatusCode as SpanStatus},
};
use prost::Message;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(super) const MAX_RECORDS: usize = 4096;
const PROTOBUF: &str = "application/x-protobuf";
const JSON: &str = "application/json";

pub(super) type Item = (Kind, Value);

#[derive(Clone, Copy)]
enum Format {
    Protobuf,
    Json,
}
impl Format {
    fn content_type(self) -> &'static str {
        match self {
            Self::Protobuf => PROTOBUF,
            Self::Json => JSON,
        }
    }

    fn decode<T: Default + Message + DeserializeOwned>(self, body: &[u8]) -> Result<T, ApiError> {
        let invalid = || ApiError::Bad("invalid OTLP request".into());
        match self {
            Self::Protobuf => T::decode(body).map_err(|_| invalid()),
            Self::Json => serde_json::from_slice(body).map_err(|_| invalid()),
        }
    }

    fn success(self, message: impl Message + Serialize) -> Response {
        let body = match self {
            Self::Protobuf => message.encode_to_vec(),
            Self::Json => serde_json::to_vec(&message).expect("OTLP response is serializable"),
        };
        ([(header::CONTENT_TYPE, self.content_type())], body).into_response()
    }

    fn error(self, error: ApiError) -> Response {
        let (status, message) = match error {
            ApiError::Bad(_) => (StatusCode::BAD_REQUEST, "invalid OTLP request"),
            ApiError::Limit => (StatusCode::PAYLOAD_TOO_LARGE, "OTLP request too large"),
            ApiError::Busy => (StatusCode::SERVICE_UNAVAILABLE, "ingestion unavailable"),
            ApiError::Missing => (StatusCode::NOT_FOUND, "not found"),
        };
        #[derive(Message)]
        struct RpcStatus {
            #[prost(string, tag = "2")]
            message: String,
        }
        let body = match self {
            Self::Protobuf => RpcStatus {
                message: message.into(),
            }
            .encode_to_vec(),
            Self::Json => json!({ "message": message }).to_string().into_bytes(),
        };
        let mut response =
            (status, [(header::CONTENT_TYPE, self.content_type())], body).into_response();
        if status == StatusCode::SERVICE_UNAVAILABLE {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, "1".parse().unwrap());
        }
        response
    }
}

#[derive(Clone, Copy)]
enum Signal {
    Traces,
    Logs,
    Metrics,
}
impl Signal {
    fn success(self, format: Format, rejected: i64) -> Response {
        let warning = || "some records could not be represented by this receiver".to_owned();
        match self {
            Self::Traces => format.success(ExportTraceServiceResponse {
                partial_success: (rejected > 0).then(|| ExportTracePartialSuccess {
                    rejected_spans: rejected,
                    error_message: warning(),
                }),
            }),
            Self::Metrics => format.success(ExportMetricsServiceResponse {
                partial_success: (rejected > 0).then(|| ExportMetricsPartialSuccess {
                    rejected_data_points: rejected,
                    error_message: warning(),
                }),
            }),
            Self::Logs => format.success(ExportLogsServiceResponse {
                partial_success: (rejected > 0).then(|| ExportLogsPartialSuccess {
                    rejected_log_records: rejected,
                    error_message: warning(),
                }),
            }),
        }
    }
}

pub fn router(runtime: Arc<auth::Runtime>) -> Router {
    Router::new()
        .route(
            "/v1/traces",
            post(|Extension(app): Extension<App>, req| receive(app, req, Signal::Traces)),
        )
        .route(
            "/v1/logs",
            post(|Extension(app): Extension<App>, req| receive(app, req, Signal::Logs)),
        )
        .route(
            "/v1/metrics",
            post(|Extension(app): Extension<App>, req| receive(app, req, Signal::Metrics)),
        )
        .layer(axum::middleware::from_fn_with_state(runtime, auth::enforce))
}

async fn receive(app: App, request: Request, signal: Signal) -> Response {
    let format = match request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
    {
        Some(value) if value.eq_ignore_ascii_case(PROTOBUF) => Format::Protobuf,
        Some(value) if value.eq_ignore_ascii_case(JSON) => Format::Json,
        _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
    };
    let gzip = match request.headers().get(header::CONTENT_ENCODING) {
        None => false,
        Some(value) if value.as_bytes().eq_ignore_ascii_case(b"identity") => false,
        Some(value) if value.as_bytes().eq_ignore_ascii_case(b"gzip") => true,
        _ => return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response(),
    };
    let result = store(&app, request, signal, format, gzip).await;
    observe_intake(&app, &result);
    result.unwrap_or_else(|error| format.error(error))
}

async fn store(app: &App, request: Request, signal: Signal, format: Format, gzip: bool) -> Api {
    app.check_disk()?;
    let permit = app.decode.acquire().await?;
    let max = app.max_body;
    let bytes = wire_body(request, gzip, max).await?;
    let (items, size, rejected) = tokio::task::spawn_blocking(move || {
        // The writer applies its own byte and queue limits after normalization.
        let _permit = permit;
        let body = decode_body(&bytes, gzip, max)?;
        let (items, rejected) = match signal {
            Signal::Traces => traces(format.decode(&body)?)?,
            Signal::Logs => logs(format.decode(&body)?)?,
            Signal::Metrics => crate::otlp_metrics::metrics(format.decode(&body)?)?,
        };
        let size = crate::ingest::normalized_size(body.len(), items.iter().map(|(_, item)| item))
            .map_err(storage)?;
        Ok((items, size, rejected))
    })
    .await
    .map_err(storage)??;
    if size > app.writer.bytes {
        return Err(ApiError::Limit);
    }
    if !items.is_empty() {
        app.check_disk()?;
        app.writer
            .submit_batch(items, size)
            .await
            .map_err(storage)?;
    }
    Ok(signal.success(format, rejected))
}

fn attr<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a any_value::Value> {
    attributes
        .iter()
        .find(|entry| entry.key == key)?
        .value
        .as_ref()?
        .value
        .as_ref()
}

pub(super) fn string<'a>(attributes: &'a [KeyValue], keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| match attr(attributes, key)? {
        any_value::Value::StringValue(value) if !value.trim().is_empty() => Some(value.as_str()),
        _ => None,
    })
}

fn http_status(attributes: &[KeyValue]) -> Option<i64> {
    ["http.response.status_code", "http.status_code"]
        .iter()
        .find_map(|key| {
            let code = match attr(attributes, key)? {
                any_value::Value::IntValue(value) => *value,
                any_value::Value::StringValue(value) => value.parse().ok()?,
                _ => return None,
            };
            (100..=599).contains(&code).then_some(code)
        })
}

fn http_method(attributes: &[KeyValue]) -> Option<&str> {
    let method = string(attributes, &["http.request.method", "http.method"])?;
    (method.len() <= 16 && method.bytes().all(|c| c.is_ascii_uppercase() || c == b'-'))
        .then_some(method)
}

fn http_path(attributes: &[KeyValue]) -> Option<String> {
    let value = string(attributes, &["url.path", "http.target", "http.route"])?
        .split(['?', '#'])
        .next()?;
    if value.chars().any(char::is_control) || !(value.starts_with('/') || value == "*") {
        return None;
    }
    Some(redaction::span_text(value, 2048))
}

fn id(bytes: &[u8], length: usize) -> Option<String> {
    (bytes.len() == length && bytes.iter().any(|b| *b != 0)).then(|| hex::encode(bytes))
}

pub(super) fn label(value: Option<&str>, fallback: &str) -> String {
    let Some(value) = value.filter(|v| !v.chars().any(char::is_control)) else {
        return fallback.to_owned();
    };
    redaction::logger(value)
}

fn traces(request: ExportTraceServiceRequest) -> Result<(Vec<Item>, i64), ApiError> {
    let mut items = Vec::new();
    let mut rejected = 0;
    for resource in request.resource_spans {
        let attrs = resource
            .resource
            .as_ref()
            .map(|r| r.attributes.as_slice())
            .unwrap_or_default();
        let service = label(string(attrs, &["service.name"]), "unknown_service");
        let instance = label(
            string(attrs, &["service.instance.id", "host.name"]),
            "unknown",
        );
        let mut identity = Map::new();
        for key in [
            "k8s.cluster.name",
            "k8s.namespace.name",
            "k8s.pod.name",
            "k8s.pod.uid",
            "k8s.node.name",
        ] {
            if let Some(value) = string(attrs, &[key])
                && !value.is_empty()
                && value.len() <= 253
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                identity.insert(key.into(), json!(value));
            }
        }
        for scope in resource.scope_spans {
            for span in scope.spans {
                if items.len() + rejected as usize == MAX_RECORDS {
                    return Err(ApiError::Limit);
                }
                if let Some(node) = trace_item(&span, &service, &instance, &identity) {
                    items.push((Kind::OtlpSpan, node));
                } else {
                    rejected += 1;
                }
            }
        }
    }
    Ok((items, rejected))
}

fn trace_item(
    span: &Span,
    service: &str,
    instance: &str,
    identity: &Map<String, Value>,
) -> Option<Value> {
    let trace = id(&span.trace_id, 16)?;
    let span_id = id(&span.span_id, 8)?;
    let parent = if span.parent_span_id.is_empty() {
        None
    } else {
        Some(id(&span.parent_span_id, 8)?)
    };
    let duration = span
        .end_time_unix_nano
        .checked_sub(span.start_time_unix_nano)?
        / 1_000;
    if span.start_time_unix_nano == 0 || parent.as_ref() == Some(&span_id) {
        return None;
    }
    let (kind, side) = match SpanKind::try_from(span.kind) {
        Ok(SpanKind::Server) => ("ENTRY", "http-server"),
        Ok(SpanKind::Consumer) => ("ENTRY", "otlp-consumer"),
        Ok(SpanKind::Client) => ("EXIT", "http-client"),
        Ok(SpanKind::Producer) => ("EXIT", "otlp-producer"),
        _ => ("INTERNAL", "otlp"),
    };
    let attrs = &span.attributes;
    let mut tags = identity.clone();
    let code = http_status(attrs);
    if let Some(code) = code {
        tags.insert("http.status_code".into(), json!(code));
    }
    if let Some(method) = http_method(attrs) {
        tags.insert("http.method".into(), json!(method));
    }
    if let Some(path) = http_path(attrs) {
        tags.insert("http.url".into(), json!(path));
    }
    let component = if let Some(db) = string(attrs, &["db.system.name", "db.system"]) {
        if kind == "EXIT"
            && db == "redis"
            && let Some(target) = string(attrs, &["mini_apm.redis.instance"])
            && !target.is_empty()
            && target.len() <= 256
            && target
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
        {
            tags.insert("mini_apm.redis.instance".into(), json!(target));
        }
        tags.insert("db.system".into(), json!(label(Some(db), "unknown")));
        "db"
    } else if side.starts_with("http-") && code.is_none() && http_method(attrs).is_none() {
        "otlp"
    } else {
        side
    };
    let mut error = span
        .status
        .as_ref()
        .is_some_and(|s| s.code == SpanStatus::Error as i32)
        || code.is_some_and(|code| code >= 500);
    if let Some(event) = span.events.iter().find(|e| e.name == "exception") {
        error = true;
        for (source, target, limit) in [
            ("exception.type", "error.type", 256),
            ("exception.message", "error", 512),
            ("exception.stacktrace", "error.stack", 4096),
        ] {
            if let Some(value) = string(&event.attributes, &[source]) {
                tags.insert(target.into(), json!(redaction::span_text(value, limit)));
            }
        }
    }
    if error
        && !tags.contains_key("error")
        && let Some(status) = &span.status
        && !status.message.is_empty()
    {
        tags.insert(
            "error".into(),
            json!(redaction::span_text(&status.message, 512)),
        );
    }
    let name = label(
        span.name
            .split(['?', '#'])
            .next()
            .filter(|v| !v.trim().is_empty()),
        "unnamed span",
    );
    let name = if component == "db" {
        let query = string(
            attrs,
            &[
                "db.query.text",
                "db.statement",
                "db.operation.name",
                "db.operation",
            ],
        )
        .unwrap_or(&span.name);
        if kind == "EXIT"
            && let Some(target) = string(attrs, &[crate::slow_sql::TARGET])
            && target.len() <= 128
            && matches!(
                tags["db.system"].as_str(),
                Some("postgresql" | "postgres" | "mysql")
            )
        {
            tags.insert(crate::slow_sql::TARGET.into(), json!(target));
        }
        crate::slow_sql::sanitize(query, &mut tags, false).unwrap_or(name)
    } else {
        name
    };
    // A stable one-span fragment keeps IDs and replay independent of exporter batch boundaries.
    // The existing query ranks valid parentless spans first after late fragments arrive.
    Some(json!({
        "service":service,"instance":instance,"traceId":trace,"rootSpanId":span_id,
        "spans":[{"spanId":span_id,"parentId":parent,"kind":kind,"component":component,
                 "name":name,"startMicros":span.start_time_unix_nano/1000,"durationMicros":duration,
                 "error":error,"tags":tags}]
    }))
}

fn log_level(log: &LogRecord) -> Option<&'static str> {
    let levels = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR", "FATAL"];
    match log.severity_number {
        1..=24 => Some(levels[((log.severity_number - 1) / 4) as usize]),
        0 if log.severity_text.eq_ignore_ascii_case("warning") => Some("WARN"),
        0 => levels
            .into_iter()
            .find(|v| v.eq_ignore_ascii_case(&log.severity_text)),
        _ => None,
    }
}

fn body_string(body: Option<AnyValue>) -> Option<String> {
    let body = body?;
    let body = match body.value? {
        any_value::Value::StringValue(s) => s,
        other => json_body(other, 16).to_string(),
    };
    let body: String = body
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    (!body.trim().is_empty()).then(|| redaction::message(body.trim()))
}

fn json_body(body: any_value::Value, depth: usize) -> Value {
    use any_value::Value as Otlp;
    if depth == 0 {
        return Value::Null;
    }
    match body {
        Otlp::StringValue(value) => Value::String(value),
        Otlp::BoolValue(value) => Value::Bool(value),
        Otlp::IntValue(value) => json!(value),
        Otlp::DoubleValue(value) => json!(value),
        Otlp::BytesValue(_) => json!("[binary data]"),
        Otlp::StringValueStrindex(_) => Value::Null,
        Otlp::ArrayValue(array) => Value::Array(
            array
                .values
                .into_iter()
                .map(|item| {
                    item.value
                        .map_or(Value::Null, |value| json_body(value, depth - 1))
                })
                .collect(),
        ),
        Otlp::KvlistValue(map) => Value::Object(
            map.values
                .into_iter()
                .map(|item| {
                    let value = item
                        .value
                        .and_then(|v| v.value)
                        .map_or(Value::Null, |value| json_body(value, depth - 1));
                    (item.key, value)
                })
                .collect(),
        ),
    }
}

fn log_item(
    log: LogRecord,
    scope: Option<&str>,
    service: &str,
    instance: &str,
) -> Option<(Kind, Value)> {
    let (trace, span) = if log.trace_id.is_empty() && log.span_id.is_empty() {
        (None, None)
    } else {
        (Some(id(&log.trace_id, 16)?), Some(id(&log.span_id, 8)?))
    };
    let time = if log.time_unix_nano != 0 {
        log.time_unix_nano
    } else {
        log.observed_time_unix_nano
    };
    let timestamp = time / 1_000_000;
    if timestamp == 0 {
        return None;
    }
    if trace.is_some()
        && let (Some(method), Some(path), Some(status)) = (
            http_method(&log.attributes),
            http_path(&log.attributes),
            http_status(&log.attributes),
        )
    {
        return Some((
            Kind::RequestLogs,
            json!({
                "traceId":trace,"spanId":span,"timestamp":timestamp,
                "method":method,"path":path,"status":status
            }),
        ));
    }
    let level = log_level(&log)?;
    let logger = label(
        string(&log.attributes, &["logger.name", "log.logger"]).or(scope),
        "otlp",
    );
    let message = body_string(log.body)?;
    // Keep the existing correlated ERROR identity stable across upgrades.
    if level != "ERROR" || trace.is_none() {
        let identity = json!([service, instance, trace, span, time, level, logger, message]);
        return Some((
            Kind::ApplicationLogs,
            json!({
                "service":service,"instance":instance,"traceId":trace,"spanId":span,
                "eventId":hex::encode(Sha256::digest(identity.to_string().as_bytes())),
                "timestamp":timestamp,"level":level,"logger":logger,"message":message
            }),
        ));
    }
    let identity = json!([trace, span, time, logger, message]);
    let event = hex::encode(Sha256::digest(identity.to_string().as_bytes()));
    Some((
        Kind::ApplicationErrors,
        json!({
            "traceId":trace,"spanId":span,"eventId":event,"timestamp":timestamp,
            "level":"ERROR","logger":logger,"message":message
        }),
    ))
}

fn logs(request: ExportLogsServiceRequest) -> Result<(Vec<Item>, i64), ApiError> {
    let mut requests = Vec::new();
    let mut errors = Vec::new();
    let mut application = Vec::new();
    let mut rejected = 0;
    for resource in request.resource_logs {
        let attrs = resource
            .resource
            .as_ref()
            .map(|r| r.attributes.as_slice())
            .unwrap_or_default();
        let service = label(string(attrs, &["service.name"]), "unknown_service");
        let instance = label(
            string(attrs, &["service.instance.id", "host.name"]),
            "unknown",
        );
        for scope in resource.scope_logs {
            let logger = scope
                .scope
                .as_ref()
                .map(|s| s.name.as_str())
                .filter(|s| !s.trim().is_empty());
            for log in scope.log_records {
                if requests.len() + errors.len() + application.len() + rejected as usize
                    == MAX_RECORDS
                {
                    return Err(ApiError::Limit);
                }
                match log_item(log, logger, &service, &instance) {
                    Some((Kind::ApplicationLogs, item)) => application.push(item),
                    Some((Kind::RequestLogs, item)) => requests.push(item),
                    Some((Kind::ApplicationErrors, item)) => errors.push(item),
                    None => rejected += 1,
                    _ => unreachable!(),
                }
            }
        }
    }
    let items = [
        (Kind::RequestLogs, requests),
        (Kind::ApplicationErrors, errors),
        (Kind::ApplicationLogs, application),
    ]
    .into_iter()
    .flat_map(|(kind, rows)| {
        rows.chunks(128)
            .map(move |entries| (kind, json!({"entries":entries})))
            .collect::<Vec<_>>()
    })
    .collect();
    Ok((items, rejected))
}
