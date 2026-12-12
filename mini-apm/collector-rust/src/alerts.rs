use crate::db::{Db, int, text};
use anyhow::{Context, Result, ensure};
use duckdb::types::Value as D;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const RULE_SELECT: &str = r#"
    SELECT to_json(struct_pack(id:=id,name:=name,service:=service,metric:=metric,operator:=operator,threshold:=threshold,
        windowMinutes:=window_minutes,severity:=severity,enabled:=enabled,createdAtMs:=created_at_ms,updatedAtMs:=updated_at_ms))::VARCHAR
    FROM alert_rules
"#;
const METRICS: &[&str] = &[
    "error_rate",
    "p95_ms",
    "p99_ms",
    "error_count",
    "deadlock_threads",
];
const STATUSES: &[&str] = &["firing", "acknowledged", "resolved", "closed"];

pub fn upgrade(db: Db<'_>, had_rules: bool) -> Result<()> {
    db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS closed_at_ms BIGINT")?;
    db.exec("ALTER TABLE alert_events ADD COLUMN IF NOT EXISTS window_minutes INTEGER")?;
    db.update(r#"
        UPDATE alert_events SET status='closed',closed_at_ms=?
        WHERE status IN ('firing','acknowledged') AND (
          NOT EXISTS (SELECT 1 FROM alert_rules r WHERE r.id=alert_events.rule_id AND r.enabled
            AND r.metric=alert_events.metric AND r.threshold=alert_events.threshold
            AND (r.service='*' OR r.service=alert_events.service))
          OR id IN (SELECT id FROM alert_events WHERE status IN ('firing','acknowledged')
            QUALIFY row_number() OVER (PARTITION BY rule_id,service ORDER BY triggered_at_ms DESC,id DESC)>1))
    "#,&[int(crate::now())])?;
    if !had_rules {
        let now = int(crate::now());
        for (id, name, metric, value, severity) in [
            (
                "rule-error-rate",
                "服务错误率过高",
                "error_rate",
                5.0,
                "critical",
            ),
            (
                "rule-p99-slow",
                "接口 P99 响应过慢",
                "p99_ms",
                800.0,
                "warning",
            ),
            (
                "rule-jvm-deadlock",
                "JVM 检测到死锁线程",
                "deadlock_threads",
                0.0,
                "critical",
            ),
        ] {
            db.update(
                "INSERT INTO alert_rules VALUES (?,?,'*',?,'>',?,5,?,true,?,?)",
                &[
                    text(id),
                    text(name),
                    text(metric),
                    D::Double(value),
                    text(severity),
                    now.clone(),
                    now.clone(),
                ],
            )?;
        }
    }
    Ok(())
}

pub fn validate_status(status: Option<&str>) -> Result<()> {
    ensure!(
        status.is_none_or(|s| STATUSES.contains(&s)),
        "unsupported alert status"
    );
    Ok(())
}

pub fn list(db: Db<'_>, limit: usize, status: Option<&str>, before: Option<&str>) -> Result<Value> {
    let rules = db.json(&format!("{RULE_SELECT} ORDER BY created_at_ms,id"), &[])?;
    let mut sql=r#"
        SELECT to_json(struct_pack(id:=e.id,ruleId:=e.rule_id,ruleName:=e.rule_name,service:=e.service,metric:=e.metric,
            actualValue:=e.actual_value,threshold:=e.threshold,severity:=e.severity,status:=e.status,message:=e.message,
            triggeredAtMs:=e.triggered_at_ms,ackedAtMs:=e.acked_at_ms,closedAtMs:=e.closed_at_ms,windowMinutes:=e.window_minutes))::VARCHAR
        FROM alert_events e WHERE true
    "#.to_owned();
    let mut params = Vec::new();
    if let Some(status) = status {
        sql.push_str(" AND e.status=?");
        params.push(text(status));
    }
    if let Some(before) = before {
        sql.push_str(" AND EXISTS (SELECT 1 FROM alert_events b WHERE b.id=? AND (e.triggered_at_ms,e.id)<(b.triggered_at_ms,b.id))");
        params.push(text(before));
    }
    sql.push_str(" ORDER BY e.triggered_at_ms DESC,e.id DESC LIMIT ?");
    params.push(int(limit as i64 + 1));
    let mut events = db.json(&sql, &params)?;
    let has_more = events.len() > limit;
    events.truncate(limit);
    let next = events.last().filter(|_| has_more).map(|e| e["id"].clone());
    let firing = db.strings(
        "SELECT count(*)::VARCHAR FROM alert_events WHERE status='firing'",
        &[],
    )?[0]
        .parse::<u64>()?;
    Ok(json!({"rules":rules,"events":events,"nextCursor":next,"firingCount":firing}))
}

pub struct Rule {
    id: String,
    name: String,
    service: String,
    metric: String,
    op: String,
    threshold: f64,
    minutes: i64,
    severity: String,
    enabled: bool,
}

impl Rule {
    pub fn parse(body: &Value) -> Result<Self> {
        let get = |k| body[k].as_str().unwrap_or("").trim();
        let name = get("name");
        let metric = get("metric");
        ensure!(!name.is_empty(), "name required");
        ensure!(
            METRICS.contains(&metric),
            "unsupported alert metric: {metric}"
        );
        let threshold = body["threshold"]
            .as_f64()
            .or_else(|| get("threshold").parse().ok())
            .context("threshold must be a non-negative number")?;
        ensure!(
            threshold >= 0.0 && threshold.is_finite(),
            "threshold must be a non-negative number"
        );
        let service = get("service");
        let op = get("operator");
        let severity = get("severity").to_lowercase();
        Ok(Self {
            id: get("id").into(),
            name: name.into(),
            service: if service.is_empty() { "*" } else { service }.into(),
            metric: metric.into(),
            op: if [">", ">=", "<", "<="].contains(&op) {
                op
            } else {
                ">"
            }
            .into(),
            threshold,
            minutes: body["windowMinutes"].as_i64().unwrap_or(5).clamp(1, 1440),
            severity: if ["warning", "critical", "info"].contains(&severity.as_str()) {
                severity
            } else {
                "warning".into()
            },
            enabled: body["enabled"].as_bool().unwrap_or(true),
        })
    }
}

pub fn upsert(db: Db<'_>, rule: Rule) -> Result<Value> {
    let now = int(crate::now());
    let id = if rule.id.is_empty() {
        db.strings("SELECT 'rule-'||left(uuid()::VARCHAR,8)", &[])?
            .pop()
            .unwrap()
    } else {
        rule.id
    };
    let params = [
        text(&id),
        text(rule.name),
        text(rule.service),
        text(rule.metric),
        text(rule.op),
        D::Double(rule.threshold),
        int(rule.minutes),
        text(rule.severity),
        D::Boolean(rule.enabled),
        now.clone(),
        now.clone(),
    ];
    db.update(
        r#"
        UPDATE alert_events SET status='closed',closed_at_ms=?
        WHERE rule_id=? AND status IN ('firing','acknowledged') AND EXISTS (
          SELECT 1 FROM alert_rules WHERE id=? AND
            (NOT ? OR service<>? OR metric<>? OR operator<>? OR threshold<>? OR window_minutes<>?))
    "#,
        &[
            now,
            params[0].clone(),
            params[0].clone(),
            params[8].clone(),
            params[2].clone(),
            params[3].clone(),
            params[4].clone(),
            params[5].clone(),
            params[6].clone(),
        ],
    )?;
    db.update(r#"
        INSERT INTO alert_rules VALUES (?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
          name=excluded.name,service=excluded.service,metric=excluded.metric,operator=excluded.operator,threshold=excluded.threshold,
          window_minutes=excluded.window_minutes,severity=excluded.severity,enabled=excluded.enabled,updated_at_ms=excluded.updated_at_ms
    "#,&params)?;
    Ok(json!({"id":id}))
}
pub fn delete(db: Db<'_>, id: &str) -> Result<Value> {
    db.update("UPDATE alert_events SET status='closed',closed_at_ms=? WHERE rule_id=? AND status IN ('firing','acknowledged')",
              &[int(crate::now()),text(id)])?;
    Ok(json!({"deleted":db.update("DELETE FROM alert_rules WHERE id=?",&[text(id)])?>0}))
}
pub fn acknowledge(db: Db<'_>, id: &str) -> Result<Value> {
    Ok(json!({"acknowledged":db.update(
        "UPDATE alert_events SET status='acknowledged',acked_at_ms=coalesce(acked_at_ms,?) WHERE id=? AND status IN ('firing','acknowledged')",
        &[int(crate::now()),text(id)])?>0}))
}

pub fn evaluate(db: Db<'_>) -> Result<Value> {
    let rules = db.json(&format!("{RULE_SELECT} WHERE enabled"), &[])?;
    let now = crate::now();
    let mut triggered = 0;
    for rule in rules {
        let rule = Rule::parse(&rule)?;
        let from = now - rule.minutes * 60_000;
        let (source, time, extra, expr, unit) = match rule.metric.as_str() {
            "deadlock_threads" => (
                "metrics",
                "timestamp_ms",
                " AND metric_name='jvm.threads.deadlocked'",
                "max(value)",
                " 线程",
            ),
            "p95_ms" => (
                "traces",
                "start_micros",
                " AND span_count>0",
                "quantile_cont(duration_micros,0.95)/1000",
                " ms",
            ),
            "p99_ms" => (
                "traces",
                "start_micros",
                " AND span_count>0",
                "quantile_cont(duration_micros,0.99)/1000",
                " ms",
            ),
            "error_rate" => (
                "traces",
                "start_micros",
                " AND span_count>0",
                "100.0*count(*) FILTER(WHERE error)/count(*)",
                "%",
            ),
            _ => (
                "traces",
                "start_micros",
                "",
                "count(*) FILTER(WHERE error)",
                " 次",
            ),
        };
        let multiplier = if source == "traces" { 1000 } else { 1 };
        let mut params = vec![int(from * multiplier), int(now * multiplier)];
        let mut filter = String::new();
        if rule.service != "*" {
            filter.push_str(" AND service=?");
            params.push(text(&rule.service));
        }
        let values = db.json(
            &format!(
                "SELECT to_json(struct_pack(service:=service,actual:={expr}))::VARCHAR
             FROM {source} WHERE {time} BETWEEN ? AND ?{extra}{filter} GROUP BY service"
            ),
            &params,
        )?;
        let open:BTreeSet<_>=db.strings("SELECT service FROM alert_events WHERE rule_id=? AND status IN ('firing','acknowledged')",
                                      &[text(&rule.id)])?.into_iter().collect();
        for value in values {
            let service = value["service"].as_str().unwrap();
            let Some(actual) = value["actual"].as_f64() else {
                continue;
            };
            let threshold = rule.threshold;
            let matches = match rule.op.as_str() {
                ">=" => actual >= threshold,
                "<" => actual < threshold,
                "<=" => actual <= threshold,
                _ => actual > threshold,
            };
            if matches && !open.contains(service) {
                let msg = format!(
                    "{service} 在最近 {} 分钟内 {} = {actual:.2}{unit}（阈值 {} {threshold:.2}{unit}）",
                    rule.minutes, rule.metric, rule.op
                );
                db.update(r#"
                    INSERT INTO alert_events (id,rule_id,rule_name,service,metric,actual_value,threshold,severity,
                      status,message,triggered_at_ms,window_minutes) VALUES ('evt-'||left(uuid()::VARCHAR,10),?,?,?,?,?,?,?,'firing',?,?,?)
                "#,&[text(&rule.id),text(&rule.name),text(service),text(&rule.metric),D::Double(actual),
                      D::Double(threshold),text(&rule.severity),text(msg),int(now),int(rule.minutes)])?;
                triggered += 1;
            } else if !matches && open.contains(service) {
                db.update("UPDATE alert_events SET status='resolved',closed_at_ms=? WHERE rule_id=? AND service=? AND status IN ('firing','acknowledged')",
                          &[int(now),text(&rule.id),text(service)])?;
            }
        }
    }
    Ok(json!({"triggered":triggered}))
}
