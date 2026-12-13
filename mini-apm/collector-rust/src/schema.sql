CREATE TABLE IF NOT EXISTS schema_meta (id INTEGER PRIMARY KEY, schema_version INTEGER NOT NULL, updated_at_ms BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS traces (trace_id VARCHAR NOT NULL, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,root_span_id VARCHAR NOT NULL, root_name VARCHAR NOT NULL,start_micros BIGINT NOT NULL, duration_micros BIGINT NOT NULL,error BOOLEAN NOT NULL, span_count INTEGER NOT NULL, ingested_at_ms BIGINT NOT NULL,PRIMARY KEY (trace_id, service, instance, root_span_id));
CREATE TABLE IF NOT EXISTS spans (trace_id VARCHAR NOT NULL, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,root_span_id VARCHAR NOT NULL, span_id VARCHAR NOT NULL, parent_id VARCHAR,kind VARCHAR NOT NULL, component VARCHAR NOT NULL, name VARCHAR NOT NULL,start_micros BIGINT NOT NULL, duration_micros BIGINT NOT NULL,error BOOLEAN NOT NULL, tags_json VARCHAR NOT NULL,PRIMARY KEY (trace_id, service, instance, span_id));
CREATE TABLE IF NOT EXISTS metrics (service VARCHAR NOT NULL, instance VARCHAR NOT NULL, language VARCHAR,timestamp_ms BIGINT NOT NULL, metric_name VARCHAR NOT NULL, metric_type VARCHAR NOT NULL,value DOUBLE NOT NULL, labels_json VARCHAR NOT NULL, labels_hash VARCHAR NOT NULL,PRIMARY KEY (service, instance, timestamp_ms, metric_name, labels_hash));
CREATE TABLE IF NOT EXISTS otlp_metric_points (
  service VARCHAR NOT NULL, instance VARCHAR NOT NULL, language VARCHAR,
  timestamp_ms BIGINT NOT NULL, time_nanos BIGINT NOT NULL, metric_name VARCHAR NOT NULL,
  metric_type VARCHAR NOT NULL, value DOUBLE, labels_json VARCHAR NOT NULL,
  series_hash VARCHAR NOT NULL, metadata_json VARCHAR NOT NULL,
  PRIMARY KEY (service, instance, time_nanos, metric_name, series_hash)
);
CREATE TABLE IF NOT EXISTS events (event_id VARCHAR PRIMARY KEY, service VARCHAR NOT NULL, instance VARCHAR NOT NULL,timestamp_ms BIGINT NOT NULL, event_type VARCHAR NOT NULL, message VARCHAR,payload_json VARCHAR NOT NULL);
CREATE TABLE IF NOT EXISTS processes (service VARCHAR NOT NULL, instance VARCHAR NOT NULL, language VARCHAR,pid BIGINT, host VARCHAR, runtime VARCHAR, started_at_ms BIGINT,last_seen_ms BIGINT NOT NULL, payload_json VARCHAR NOT NULL,PRIMARY KEY (service, instance));
CREATE TABLE IF NOT EXISTS migration_state (source_file VARCHAR PRIMARY KEY, committed_offset BIGINT NOT NULL,imported_count BIGINT NOT NULL, completed_at_ms BIGINT, source_fingerprint VARCHAR);
CREATE TABLE IF NOT EXISTS alert_rules (id VARCHAR PRIMARY KEY, name VARCHAR NOT NULL, service VARCHAR NOT NULL,metric VARCHAR NOT NULL, operator VARCHAR NOT NULL, threshold DOUBLE NOT NULL,window_minutes INTEGER NOT NULL, severity VARCHAR NOT NULL, enabled BOOLEAN NOT NULL,created_at_ms BIGINT NOT NULL, updated_at_ms BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS alert_events (id VARCHAR PRIMARY KEY, rule_id VARCHAR NOT NULL, rule_name VARCHAR NOT NULL,service VARCHAR NOT NULL, metric VARCHAR NOT NULL, actual_value DOUBLE NOT NULL,threshold DOUBLE NOT NULL, severity VARCHAR NOT NULL, status VARCHAR NOT NULL,message VARCHAR NOT NULL, triggered_at_ms BIGINT NOT NULL, acked_at_ms BIGINT);
CREATE INDEX IF NOT EXISTS idx_traces_start ON traces(start_micros, trace_id);
CREATE INDEX IF NOT EXISTS idx_spans_trace ON spans(trace_id);
CREATE INDEX IF NOT EXISTS idx_metrics_query ON metrics(service, metric_name, timestamp_ms);
CREATE TABLE IF NOT EXISTS request_logs (
    trace_id VARCHAR NOT NULL, span_id VARCHAR NOT NULL, timestamp_ms BIGINT NOT NULL,
    method VARCHAR NOT NULL, path VARCHAR NOT NULL, status INTEGER NOT NULL,
    PRIMARY KEY (trace_id, span_id, timestamp_ms, method, path, status)
);
CREATE TABLE IF NOT EXISTS application_errors (
    trace_id VARCHAR NOT NULL, span_id VARCHAR NOT NULL, event_id VARCHAR NOT NULL,
    timestamp_ms BIGINT NOT NULL, logger VARCHAR NOT NULL, message VARCHAR NOT NULL,
    PRIMARY KEY (trace_id, span_id, event_id)
);
CREATE INDEX IF NOT EXISTS idx_otlp_metrics_query ON otlp_metric_points(service, instance, timestamp_ms);
CREATE TABLE IF NOT EXISTS alert_silences (
    id VARCHAR PRIMARY KEY, service VARCHAR NOT NULL, instance VARCHAR,
    reason VARCHAR NOT NULL, starts_ms BIGINT NOT NULL, ends_ms BIGINT NOT NULL,
    created_ms BIGINT NOT NULL, cancelled_ms BIGINT
);
CREATE TABLE IF NOT EXISTS application_logs (
    event_id VARCHAR PRIMARY KEY, timestamp_ms BIGINT NOT NULL, level VARCHAR NOT NULL,
    service VARCHAR NOT NULL, instance VARCHAR NOT NULL, logger VARCHAR NOT NULL,
    message VARCHAR NOT NULL, trace_id VARCHAR NOT NULL, span_id VARCHAR NOT NULL
);
