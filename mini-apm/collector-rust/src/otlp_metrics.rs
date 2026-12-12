//! Map OTLP scalar and explicit histogram points to the Collector's bounded writer.
use crate::{
    ApiError,
    ingest::Kind,
    otlp::{Item, MAX_RECORDS, label, string},
    redaction,
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{KeyValue, any_value::Value as Attribute},
    metrics::v1::{
        AggregationTemporality, HistogramDataPoint, NumberDataPoint, metric::Data,
        number_data_point::Value as Number,
    },
};
use serde_json::{Map, Value, json};

fn labels(attributes: Vec<KeyValue>) -> Option<Map<String, Value>> {
    if attributes.len() > 64 {
        return None;
    }
    let mut labels = Map::new();
    for attr in attributes {
        let key = attr.key;
        if key.is_empty()
            || key.len() > 128
            || key.chars().any(char::is_control)
            || redaction::sensitive_key(&key)
            || key.split(['.', '/']).any(redaction::sensitive_key)
            || key.starts_with("http.request.header.")
            || key.starts_with("http.response.header.")
            || matches!(key.as_str(), "url.full" | "url.query" | "http.target")
        {
            continue;
        }
        let value = match attr.value?.value? {
            Attribute::StringValue(value) => {
                let input = if key == "http.route" {
                    value.split(['?', '#']).next().unwrap_or("")
                } else {
                    value.as_str()
                };
                json!(redaction::span_text(input, 256))
            }
            Attribute::BoolValue(value) => json!(value),
            Attribute::IntValue(value) => json!(value),
            Attribute::DoubleValue(value) if value.is_finite() => json!(value),
            _ => return None,
        };
        if labels.insert(key, value).is_some() {
            return None;
        }
    }
    Some(labels)
}

struct Series<'a> {
    service: &'a str,
    instance: &'a str,
    language: &'a str,
    scope: &'a [String; 2],
    name: &'a str,
    unit: &'a str,
}

impl Series<'_> {
    fn point(
        &self,
        kind: &str,
        time: u64,
        start: u64,
        attributes: Vec<KeyValue>,
        value: Option<f64>,
        details: Value,
    ) -> Option<Item> {
        let time = i64::try_from(time).ok()?;
        if time < 1_000_000 || start > time as u64 || self.name.trim().is_empty() {
            return None;
        }
        let mut metadata = details.as_object()?.clone();
        metadata.insert("unit".into(), json!(self.unit));
        metadata.insert("scope".into(), json!(self.scope));
        metadata.insert("timeUnixNano".into(), json!(time.to_string()));
        metadata.insert("startTimeUnixNano".into(), json!(start.to_string()));
        Some((
            Kind::OtlpMetric,
            json!({
                "service": self.service, "instance": self.instance, "language": self.language,
                "timeNanos": time, "timestamp": time / 1_000_000, "name": self.name, "type": kind,
                "value": value, "labels": labels(attributes)?, "otlp": metadata
            }),
        ))
    }

    fn number(
        &self,
        kind: &str,
        point: NumberDataPoint,
        temporality: Option<&str>,
        monotonic: bool,
    ) -> Option<Item> {
        if point.flags & 1 != 0 || (kind == "sum" && temporality.is_none()) {
            return None;
        }
        let (value, integer) = match point.value? {
            Number::AsInt(n) => (n as f64, Some(n.to_string())),
            Number::AsDouble(n) if n.is_finite() => (n, None),
            _ => return None,
        };
        let mut details = Map::new();
        if let Some(integer) = integer {
            details.insert("asInt".into(), json!(integer));
        }
        if let Some(temporality) = temporality {
            details.insert("aggregationTemporality".into(), json!(temporality));
            details.insert("monotonic".into(), json!(monotonic));
        }
        self.point(
            kind,
            point.time_unix_nano,
            point.start_time_unix_nano,
            point.attributes,
            Some(value),
            Value::Object(details),
        )
    }

    fn histogram(&self, point: HistogramDataPoint, temporality: Option<&str>) -> Option<Item> {
        let temporality = temporality?;
        let bounds = &point.explicit_bounds;
        let buckets = &point.bucket_counts;
        if point.flags & 1 != 0
            || bounds.len() > 256
            || bounds.iter().any(|bound| !bound.is_finite())
            || bounds.windows(2).any(|bounds| bounds[0] >= bounds[1])
            || point.sum.is_some_and(|sum| !sum.is_finite())
            || (!(buckets.is_empty() && bounds.is_empty())
                && (buckets.len() != bounds.len() + 1
                    || buckets.iter().try_fold(0_u64, |sum, &n| sum.checked_add(n))
                        != Some(point.count)))
        {
            return None;
        }
        let details = json!({
            "aggregationTemporality": temporality,
            "histogram": {
                "count": point.count.to_string(), "sum": point.sum, "explicitBounds": bounds,
                "bucketCounts": buckets.iter().map(u64::to_string).collect::<Vec<_>>(),
                "min": point.min.filter(|n| n.is_finite()), "max": point.max.filter(|n| n.is_finite())
            }
        });
        self.point(
            "histogram",
            point.time_unix_nano,
            point.start_time_unix_nano,
            point.attributes,
            None,
            details,
        )
    }
}

fn temporality(value: i32) -> Option<&'static str> {
    match AggregationTemporality::try_from(value).ok()? {
        AggregationTemporality::Cumulative => Some("cumulative"),
        AggregationTemporality::Delta => Some("delta"),
        AggregationTemporality::Unspecified => None,
    }
}

#[derive(Default)]
struct Batch {
    items: Vec<Item>,
    rejected: usize,
}
impl Batch {
    fn extend(
        &mut self,
        count: usize,
        points: impl IntoIterator<Item = Option<Item>>,
    ) -> Result<(), ApiError> {
        if self.items.len() + self.rejected + count > MAX_RECORDS {
            return Err(ApiError::Limit);
        }
        for point in points {
            match point {
                Some(point) => self.items.push(point),
                None => self.rejected += 1,
            }
        }
        Ok(())
    }
}

pub(super) fn metrics(request: ExportMetricsServiceRequest) -> Result<(Vec<Item>, i64), ApiError> {
    let mut batch = Batch::default();
    for resource in request.resource_metrics {
        let attrs = resource
            .resource
            .map(|resource| resource.attributes)
            .unwrap_or_default();
        let service = label(string(&attrs, &["service.name"]), "unknown_service");
        let instance = label(
            string(&attrs, &["service.instance.id", "host.name"]),
            "otlp",
        );
        let language = label(string(&attrs, &["telemetry.sdk.language"]), "unknown");
        for scope in resource.scope_metrics {
            let scope_id = scope.scope.map_or_else(
                || [String::new(), String::new()],
                |scope| {
                    [
                        label(Some(&scope.name), ""),
                        label(Some(&scope.version), ""),
                    ]
                },
            );
            for metric in scope.metrics {
                let name = label(Some(&metric.name), "");
                let unit = label(Some(&metric.unit), "");
                let series = Series {
                    service: &service,
                    instance: &instance,
                    language: &language,
                    scope: &scope_id,
                    name: &name,
                    unit: &unit,
                };
                match metric.data {
                    Some(Data::Gauge(gauge)) => batch.extend(
                        gauge.data_points.len(),
                        gauge
                            .data_points
                            .into_iter()
                            .map(|point| series.number("gauge", point, None, false)),
                    )?,
                    Some(Data::Sum(sum)) => {
                        let aggregation = temporality(sum.aggregation_temporality);
                        batch.extend(
                            sum.data_points.len(),
                            sum.data_points.into_iter().map(|point| {
                                series.number("sum", point, aggregation, sum.is_monotonic)
                            }),
                        )?;
                    }
                    Some(Data::Histogram(histogram)) => {
                        let aggregation = temporality(histogram.aggregation_temporality);
                        batch.extend(
                            histogram.data_points.len(),
                            histogram
                                .data_points
                                .into_iter()
                                .map(|point| series.histogram(point, aggregation)),
                        )?;
                    }
                    Some(Data::ExponentialHistogram(data)) => {
                        batch.extend(
                            data.data_points.len(),
                            data.data_points.into_iter().map(|_| None),
                        )?;
                    }
                    Some(Data::Summary(data)) => {
                        batch.extend(
                            data.data_points.len(),
                            data.data_points.into_iter().map(|_| None),
                        )?;
                    }
                    None => {}
                }
            }
        }
    }
    Ok((batch.items, batch.rejected as i64))
}
