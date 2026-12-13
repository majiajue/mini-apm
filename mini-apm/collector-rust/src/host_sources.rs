//! Classify source samples consistently for both the diagnostic view and missing-data rules.
use crate::db::{Db, int, text};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub const HOST: &str = "infra_host_missing";
pub const PROCESS: &str = "infra_process_missing";

// Match the shipped Contrib host profile and the Linux sampler's mandatory RSS gauge.
// A process registration is deliberately not required for source health.
pub const CLASSIFY: &str = r#"
CASE WHEN service='infra.host' AND value>=0 THEN
  CASE
    WHEN metric_name='process.memory.usage' AND metric_type='gauge'
      AND json_extract_string(metadata_json,'$.scope[0]')='mini-apm.linux'
      AND json_extract_string(metadata_json,'$.unit')='By'
      AND regexp_full_match(json_extract_string(labels_json,'$."mini.process.id"'),'[0-9a-f]{64}')
      AND regexp_full_match(json_extract_string(labels_json,'$."process.pid"'),'[1-9][0-9]{0,9}')
      THEN 'process'
    WHEN metric_name IN ('system.cpu.utilization','system.memory.usage','system.filesystem.usage',
      'system.disk.io','system.disk.operations','system.disk.operation_time',
      'system.network.io','system.network.errors','system.network.dropped')
      AND metric_type=IF(metric_name='system.cpu.utilization','gauge','sum')
      AND json_extract_string(metadata_json,'$.scope[0]')=
        'github.com/open-telemetry/opentelemetry-collector-contrib/receiver/hostmetricsreceiver/internal/scraper/'
        || split_part(metric_name,'.',2) || 'scraper'
      THEN 'host'
  END
END
"#;

pub fn window(db: Db<'_>, instance: &str, from: i64, to: i64, now: i64) -> Result<Value> {
    ensure!(from >= 0 && from <= to, "invalid source window");
    let slots = ((to - from) / 30_000).clamp(1, 30);
    let width = (to - from) / slots + 1;
    let buckets=db.json(&format!(r#"
        WITH points AS (
            SELECT timestamp_ms,(timestamp_ms-?)//? AS slot,{CLASSIFY} AS origin FROM otlp_metric_points
            WHERE service='infra.host' AND instance=? AND timestamp_ms BETWEEN ? AND ?
        )
        SELECT json_object('source',origin,'slot',slot,
            'lastMs',max(timestamp_ms),'points',count(*))::VARCHAR
        FROM points WHERE origin IS NOT NULL
        GROUP BY origin,slot ORDER BY origin,max(timestamp_ms)
    "#), &[int(from),int(width),text(instance),int(from),int(to.min(now))])?;
    Ok(json!({"fromMs":from,"toMs":to,"widthMs":width,"buckets":buckets}))
}
