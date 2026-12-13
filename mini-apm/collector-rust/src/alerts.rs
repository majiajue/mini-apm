use crate::anomalies;
use crate::db::{Db, int, text};
use crate::{database_alerts, host_sources, kafka, redis};
use anyhow::{Context, Result, ensure};
use duckdb::types::Value as D;
use serde_json::{Value, json};
use std::collections::BTreeSet;

const RULE_SELECT: &str = r#"
    SELECT to_json(struct_pack(id:=id,name:=name,service:=service,instance:=instance,consumerGroup:=consumer_group,topic:=topic,device:=device,metric:=metric,operator:=operator,threshold:=threshold,
        windowMinutes:=window_minutes,severity:=severity,enabled:=enabled,createdAtMs:=created_at_ms,updatedAtMs:=updated_at_ms))::VARCHAR
    FROM alert_rules
"#;
const METRICS: &[&str] = &[
    anomalies::LATENCY,
    anomalies::ERRORS,
    "error_rate",
    "p95_ms",
    "p99_ms",
    "error_count",
    "deadlock_threads",
    crate::pools::TIMEOUTS,
    "infra_missing",
    host_sources::HOST,
    host_sources::PROCESS,
    kafka::LAG,
    kafka::MISSING,
    redis::HIT_RATE,
    redis::EVICTIONS,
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
            QUALIFY row_number() OVER (PARTITION BY rule_id,service,instance,consumer_group,topic ORDER BY triggered_at_ms DESC,id DESC)>1))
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
                "INSERT INTO alert_rules (id,name,service,metric,operator,threshold,window_minutes,severity,enabled,created_at_ms,updated_at_ms,instance) VALUES (?,?,'*',?,'>',?,5,?,true,?,?,NULL)",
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

struct Watch {
    service: String,
    instance: String,
    kafka: Option<(String, String)>,
    metric: String,
}

pub struct RulePage {
    limit: usize,
    search: Option<String>,
    before: Option<(i64, String)>,
    watch: Option<Watch>,
}

impl RulePage {
    pub fn parse(q: &crate::queries::Query) -> Result<Option<Self>> {
        use crate::queries::{number, option};
        if !q.contains_key("ruleLimit") {
            return Ok(None);
        }
        let before = match (number(q, "ruleBeforeMs")?, option(q, "ruleBeforeId")) {
            (Some(ms), Some(id)) => Some((ms, id.to_owned())),
            (None, None) => None,
            _ => anyhow::bail!("both rule cursor fields required"),
        };
        let kafka = match (option(q, "watchGroup"), option(q, "watchTopic")) {
            (Some(group), Some(topic)) if option(q, "watchService") == Some("infra.kafka") => {
                Some((group.to_owned(), topic.to_owned()))
            }
            (None, None) => None,
            _ => anyhow::bail!("Kafka watches require a group and topic on infra.kafka"),
        };
        let metric = option(q, "watchMetric").unwrap_or("infra_missing");
        let target = (option(q, "watchService"), option(q, "watchInstance"));
        ensure!(
            metric == "infra_missing"
                || (matches!(metric, host_sources::HOST | host_sources::PROCESS)
                    && target.0 == Some("infra.host"))
                || (target.0.is_some() && target.0 == database_alerts::service(metric)),
            "invalid rule watch"
        );
        let watch = match target {
            (Some(service), Some(instance)) => Some(Watch {
                service: service.to_owned(),
                instance: instance.to_owned(),
                kafka,
                metric: metric.into(),
            }),
            (None, None) if kafka.is_none() => None,
            _ => anyhow::bail!("both watch fields required"),
        };
        Ok(Some(Self {
            limit: number(q, "ruleLimit")?.unwrap_or(25).clamp(1, 100) as usize,
            search: option(q, "ruleQ").map(str::to_owned),
            before,
            watch,
        }))
    }

    fn load(&self, db: Db<'_>, reply: &mut Value) -> Result<()> {
        let mut sql = format!("{RULE_SELECT} WHERE true");
        let mut params = Vec::new();
        if let Some(q) = &self.search {
            sql.push_str(" AND (contains(lower(name),lower(?)) OR contains(lower(service),lower(?)) OR contains(lower(instance),lower(?)) OR contains(lower(metric),lower(?)) OR contains(lower(consumer_group),lower(?)) OR contains(lower(topic),lower(?)) OR contains(lower(device),lower(?)))");
            params.extend([
                text(q),
                text(q),
                text(q),
                text(q),
                text(q),
                text(q),
                text(q),
            ]);
        }
        if let Some((time, id)) = &self.before {
            sql.push_str(" AND (created_at_ms,id)<(?,?)");
            params.extend([int(*time), text(id)]);
        }
        sql.push_str(" ORDER BY created_at_ms DESC,id DESC LIMIT ?");
        params.push(int(self.limit as i64 + 1));
        let mut rules = db.json(&sql, &params)?;
        let more = rules.len() > self.limit;
        rules.truncate(self.limit);
        reply["nextRuleCursor"] = if more {
            let last = &rules[self.limit - 1];
            json!({"ms":last["createdAtMs"],"id":last["id"]})
        } else {
            Value::Null
        };
        reply["rules"] = Value::Array(rules);
        // Infrastructure shortcuts must find a rule even on a different page.
        if let Some(watch) = &self.watch {
            let mut keys = vec![text(&watch.service), text(&watch.instance)];
            let predicate = if let Some((group, topic)) = &watch.kafka {
                keys.extend([text(group), text(topic)]);
                "metric='kafka_missing' AND consumer_group=? AND topic=?"
            } else {
                keys.push(text(&watch.metric));
                "metric=?"
            };
            reply["watchRule"]=db.json(&format!("{RULE_SELECT} WHERE service=? AND instance=? AND {predicate} ORDER BY enabled DESC,created_at_ms DESC,id DESC LIMIT 1"),
                &keys)?.pop().unwrap_or(Value::Null);
        }
        Ok(())
    }
}

#[cfg(test)]
pub fn list(db: Db<'_>, limit: usize, status: Option<&str>, before: Option<&str>) -> Result<Value> {
    list_page(db, limit, status, before, None)
}

pub fn list_page(
    db: Db<'_>,
    limit: usize,
    status: Option<&str>,
    before: Option<&str>,
    page: Option<RulePage>,
) -> Result<Value> {
    let mut sql=r#"
        SELECT to_json(struct_pack(id:=e.id,ruleId:=e.rule_id,ruleName:=e.rule_name,service:=e.service,instance:=e.instance,metric:=e.metric,
            consumerGroup:=e.consumer_group,topic:=e.topic,device:=e.device,actualValue:=e.actual_value,threshold:=e.threshold,severity:=e.severity,status:=e.status,message:=e.message,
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
    let mut reply = badge(db)?;
    reply["silencesSupported"] = Value::Bool(true);
    if let Some(page) = page {
        page.load(db, &mut reply)?;
    } else {
        reply["rules"] =
            Value::Array(db.json(&format!("{RULE_SELECT} ORDER BY created_at_ms,id"), &[])?);
    }
    reply["nextCursor"] = json!(next);
    reply["events"] = Value::Array(events);
    Ok(reply)
}

pub fn badge(db: Db<'_>) -> Result<Value> {
    let firing = db.strings(
        "SELECT count(*)::VARCHAR FROM alert_events WHERE status='firing'",
        &[],
    )?[0]
        .parse::<u64>()?;
    Ok(
        json!({"databaseAlertsSupported":true,"hikariSupported":true,"hostSourcesSupported":true,"hostIoSupported":true,"kafkaMissingSupported":true,"kafkaSupported":true,"redisSupported":true,"missingSupported":true,"firingCount":firing}),
    )
}

// Reconstruct immutable transitions even if a short incident resolved between polls.
pub fn changes(
    db: Db<'_>,
    tenant: &str,
    from: i64,
    to: i64,
    after: &str,
    limit: usize,
) -> Result<Value> {
    let mut events=db.json(r#"
        WITH timeline AS (
          SELECT *, triggered_at_ms AS changed, 'firing' AS phase, '0:'||id AS marker
          FROM alert_events WHERE triggered_at_ms BETWEEN ? AND ?
          UNION ALL
          SELECT *, closed_at_ms AS changed, status AS phase, '1:'||id AS marker
          FROM alert_events WHERE closed_at_ms BETWEEN ? AND ? AND status IN ('resolved','closed')
        )
        SELECT json_object('id',id,'ruleId',rule_id,'ruleName',rule_name,'severity',severity,
          'service',service,'instance',instance,'consumerGroup',consumer_group,'topic',topic,'device',device,'metric',metric,'threshold',threshold,
          'triggerValue',actual_value,'triggeredAtMs',triggered_at_ms,'windowMinutes',window_minutes,
          'changedAtMs',changed,'status',phase,'marker',marker)::VARCHAR
        FROM timeline WHERE (changed,marker)>(?,?) ORDER BY changed,marker LIMIT ?
    "#,&[int(from),int(to),int(from),int(to),int(from),text(after),int(limit as i64+1)])?;
    let more = events.len() > limit;
    events.truncate(limit);
    Ok(json!({"tenant":tenant,"changes":events,"hasMore":more,"toMs":to}))
}

pub struct Rule {
    id: String,
    name: String,
    service: String,
    instance: String,
    group: String,
    topic: String,
    device: String,
    metric: String,
    op: String,
    threshold: f64,
    minutes: i64,
    severity: String,
    enabled: bool,
}

impl Rule {
    pub fn adaptive(&self) -> bool {
        matches!(self.metric.as_str(), anomalies::LATENCY | anomalies::ERRORS)
    }

    pub fn parse(body: &Value) -> Result<Self> {
        let get = |k| body[k].as_str().unwrap_or("").trim();
        let name = get("name");
        let metric = get("metric");
        ensure!(!name.is_empty(), "name required");
        ensure!(
            METRICS.contains(&metric)
                || crate::host_io::METRICS.contains(&metric)
                || database_alerts::service(metric).is_some(),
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
        if matches!(metric, redis::HIT_RATE | redis::EVICTIONS) {
            ensure!(service == "infra.redis", "Redis rules require infra.redis");
            ensure!(
                metric != redis::HIT_RATE || threshold <= 100.0,
                "hit rate must be at most 100"
            );
        }
        let op = get("operator");
        if matches!(metric, anomalies::LATENCY | anomalies::ERRORS) {
            ensure!(
                anomalies::valid_service(service)
                    && op == ">"
                    && threshold == 0.0
                    && body["windowMinutes"].as_i64() == Some(1),
                "adaptive rule needs one service, one minute, operator > and threshold 0"
            );
        }
        let instance = get("instance");
        if metric == kafka::LAG {
            ensure!(
                service == "infra.kafka" && matches!(op, ">" | ">="),
                "Kafka lag requires infra.kafka and > or >="
            );
        }
        let group = body["consumerGroup"].as_str().unwrap_or_default();
        let topic = body["topic"].as_str().unwrap_or_default();
        if metric == kafka::MISSING {
            ensure!(
                service == "infra.kafka",
                "Kafka missing data requires infra.kafka"
            );
            for key in [group, topic] {
                ensure!(
                    !key.trim().is_empty()
                        && key.chars().count() <= 256
                        && !key.chars().any(char::is_control),
                    "one Kafka consumer group and topic required"
                );
            }
        } else {
            ensure!(
                group.is_empty() && topic.is_empty(),
                "only Kafka missing data accepts a group and topic"
            );
        }
        let device = get("device");
        let host = crate::host_io::METRICS.contains(&metric);
        if host {
            ensure!(
                service == "infra.host"
                    && matches!(op, ">" | ">=")
                    && !device.is_empty()
                    && device.chars().count() <= 256
                    && !device.chars().any(char::is_control),
                "host I/O requires infra.host, a device and > or >="
            );
        } else {
            ensure!(device.is_empty(), "device only valid for host I/O");
        }
        let source = matches!(metric, host_sources::HOST | host_sources::PROCESS);
        ensure!(
            !source || service == "infra.host",
            "host sources require infra.host"
        );
        let database = database_alerts::service(metric);
        if let Some(expected) = database {
            ensure!(
                service == expected && matches!(op, ">" | ">=") && threshold.fract() == 0.0,
                "database alert requires the matching service, integer count and > or >="
            );
        }
        if database.is_some()
            || host
            || source
            || matches!(metric, "infra_missing" | kafka::MISSING)
        {
            ensure!(
                matches!(
                    service,
                    "infra.host"
                        | "infra.kubernetes"
                        | "infra.redis"
                        | "infra.kafka"
                        | "infra.postgresql"
                        | "infra.mysql"
                        | "infra.nginx"
                ),
                "infrastructure service required"
            );
            ensure!(
                !instance.is_empty()
                    && instance.len() <= 1024
                    && !instance.chars().any(char::is_control),
                "one infrastructure instance required"
            );
            ensure!(
                database.is_some() || host || (threshold == 1.0 && op == "<"),
                "missing data requires sample count < 1"
            );
            ensure!(
                matches!(body["windowMinutes"].as_i64(), Some(1..=1440)),
                "invalid alert window"
            );
        } else {
            ensure!(instance.is_empty(), "unexpected instance for this metric");
        }
        if metric == crate::pools::TIMEOUTS {
            ensure!(
                matches!(op, ">" | ">=") && threshold.fract() == 0.0,
                "expected timeout count and > or >="
            );
        }
        let severity = get("severity").to_lowercase();
        Ok(Self {
            id: get("id").into(),
            name: name.into(),
            service: if service.is_empty() { "*" } else { service }.into(),
            metric: metric.into(),
            instance: instance.into(),
            group: group.into(),
            topic: topic.into(),
            device: device.into(),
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
        text(rule.instance),
        text(rule.group),
        text(rule.topic),
        text(rule.device),
    ];
    db.update(
        r#"
        UPDATE alert_events SET status='closed',closed_at_ms=?
        WHERE rule_id=? AND status IN ('firing','acknowledged') AND EXISTS (
          SELECT 1 FROM alert_rules WHERE id=? AND
            (NOT ? OR service<>? OR metric<>? OR operator<>? OR threshold<>? OR window_minutes<>? OR coalesce(instance,'')<>?
             OR coalesce(consumer_group,'')<>? OR coalesce(topic,'')<>? OR coalesce(device,'')<>?))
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
            params[11].clone(),
            params[12].clone(),
            params[13].clone(),
            params[14].clone(),
        ],
    )?;
    db.update(r#"
        INSERT INTO alert_rules (id,name,service,metric,operator,threshold,window_minutes,severity,enabled,
          created_at_ms,updated_at_ms,instance,consumer_group,topic,device)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,nullif(?,''),nullif(?,''),nullif(?,''),nullif(?,''))
        ON CONFLICT(id) DO UPDATE SET instance=excluded.instance,consumer_group=excluded.consumer_group,topic=excluded.topic,device=excluded.device,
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

// The registry can be refreshed by traces and by replay. Check actual metric timestamps
// for explicitly watched targets only. Batch all windows into one scan per evaluation.
fn evaluate_missing(db: Db<'_>, now: i64) -> Result<usize> {
    const WATCHES: &str =
        "enabled AND metric IN ('infra_missing','infra_host_missing','infra_process_missing')";
    let limits=db.json(&format!("SELECT json_object('minutes',max(window_minutes),'sources',bool_or(metric<>'infra_missing'))::VARCHAR FROM alert_rules WHERE {WATCHES} HAVING count(*)>0"),&[])?;
    let Some(limit) = limits.first() else {
        return Ok(0);
    };
    let from = now - limit["minutes"].as_i64().context("missing alert window")? * 60_000;
    // When only ordinary watches exist, avoid reading metadata and label columns.
    let classify = if limit["sources"] == true {
        host_sources::CLASSIFY
    } else {
        "NULL::VARCHAR"
    };
    let changes = db.strings(&format!(r#"
        MERGE INTO alert_events e USING (
            WITH watches AS (
                SELECT * FROM alert_rules WHERE {WATCHES}
            ), points AS (
                SELECT service,instance,timestamp_ms,{classify} AS origin
                FROM otlp_metric_points SEMI JOIN watches USING(service,instance)
                WHERE timestamp_ms BETWEEN ? AND ?
            ), latest AS (
                SELECT service,instance,max(timestamp_ms) AS stamp,
                    max(timestamp_ms) FILTER (origin='host') AS host_stamp,
                    max(timestamp_ms) FILTER (origin='process') AS process_stamp
                FROM points GROUP BY service,instance
            )
            SELECT w.*, coalesce(CASE w.metric
                WHEN 'infra_host_missing' THEN l.host_stamp
                WHEN 'infra_process_missing' THEN l.process_stamp
                ELSE l.stamp END >= ? - w.window_minutes * 60000, false) AS reporting
            FROM watches w LEFT JOIN latest l USING(service,instance)
        ) r ON e.rule_id=r.id AND e.service=r.service AND e.instance=r.instance
            AND e.status IN ('firing','acknowledged')
        WHEN MATCHED AND r.reporting THEN UPDATE SET status='resolved',closed_at_ms=?
        WHEN NOT MATCHED AND NOT r.reporting THEN
            INSERT (id,rule_id,rule_name,service,instance,metric,actual_value,threshold,severity,
                    status,message,triggered_at_ms,window_minutes)
            VALUES ('evt-'||uuid()::VARCHAR,r.id,r.name,r.service,r.instance,r.metric,0,1,r.severity,
                'firing',r.instance||' 最近 '||r.window_minutes||' 分钟没有'||CASE r.metric
                  WHEN 'infra_host_missing' THEN '主机采集'
                  WHEN 'infra_process_missing' THEN '进程采集'
                  ELSE '指标' END||'样本',?,r.window_minutes)
        RETURNING merge_action
    "#), &[int(from),int(now),int(now),int(now),int(now)])?;
    Ok(changes.iter().filter(|action| *action == "INSERT").count())
}

pub fn evaluate(db: Db<'_>) -> Result<Value> {
    evaluate_at(db, crate::now())
}

fn evaluate_at(db: Db<'_>, now: i64) -> Result<Value> {
    let rules = db.json(
        &format!(
            "{RULE_SELECT} WHERE enabled AND NOT starts_with(metric,'host_') AND NOT starts_with(metric,'db_') AND metric NOT IN ('infra_missing','infra_host_missing','infra_process_missing','kafka_lag','kafka_missing') ORDER BY window_minutes,id"
        ),
        &[],
    )?;
    // Reuse a single aggregate for Redis rules with the same window.
    let mut baselines = std::collections::HashMap::new();
    let mut redis_window = None;
    let mut redis_values = Vec::new();
    let mut triggered = evaluate_missing(db, now)?
        + kafka::evaluate(db, now)?
        + kafka::evaluate_missing(db, now)?
        + database_alerts::evaluate(db, now)?
        + crate::host_io::evaluate(db, now)?;
    for rule in rules {
        let rule = Rule::parse(&rule)?;
        let from = now - rule.minutes * 60_000;
        let regular;
        let (values, field) = if rule.adaptive() {
            if db.remote {
                continue;
            }
            let point = match baselines.entry(rule.service.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(anomalies::latest(db, &rule.service, now)?)
                }
            };
            let (actual, limit, action) = if rule.metric == anomalies::LATENCY {
                ("latencyMs", "upperMs", "latencyAction")
            } else {
                ("errorRate", "upperRate", "errorAction")
            };
            // The SQL window counts distinct completed minutes, not scheduler ticks.
            if point[action] == "hold" {
                continue;
            }
            let Some(upper) = point[limit].as_f64() else {
                continue;
            };
            regular = vec![json!({"service":rule.service,"actual":point[actual],"upper":upper})];
            (&regular, "actual")
        } else if matches!(rule.metric.as_str(), redis::HIT_RATE | redis::EVICTIONS) {
            if redis_window != Some(from) {
                redis_values = redis::measurements(db, from, now)?;
                redis_window = Some(from);
            }
            (&redis_values, rule.metric.as_str())
        } else {
            regular = measurements(db, &rule, from, now)?;
            (&regular, "actual")
        };
        // Two applications can legitimately use the same instance label.
        let events = db.json(
            "SELECT json_array(service,coalesce(instance,''))::VARCHAR FROM alert_events WHERE rule_id=? AND status IN ('firing','acknowledged')",
            &[text(&rule.id)])?;
        let open: BTreeSet<_> = events
            .iter()
            .map(|e| (e[0].as_str().unwrap_or(""), e[1].as_str().unwrap_or("")))
            .collect();
        for value in values {
            let service = value["service"].as_str().context("alert service")?;
            let Some(actual) = value[field].as_f64() else {
                continue;
            };
            let instance = value["instance"].as_str().unwrap_or("");
            let target = if instance.is_empty() {
                service
            } else {
                instance
            };
            let is_open = open.contains(&(service, instance));
            let threshold = value["upper"].as_f64().unwrap_or(rule.threshold);
            let matches = match rule.op.as_str() {
                ">=" => actual >= threshold,
                "<" => actual < threshold,
                "<=" => actual <= threshold,
                _ => actual > threshold,
            };
            if matches && !is_open {
                let unit = match rule.metric.as_str() {
                    "error_rate" | anomalies::ERRORS | redis::HIT_RATE => "%",
                    "deadlock_threads" => " 线程",
                    "p95_ms" | "p99_ms" | anomalies::LATENCY => " ms",
                    _ => " 次",
                };
                let msg = if rule.adaptive() {
                    format!(
                        "{target} 上一完整分钟 {} = {actual:.2}{unit}，动态上限 {threshold:.2}{unit}",
                        rule.metric
                    )
                } else {
                    format!(
                        "{target} 在最近 {} 分钟内 {} = {actual:.2}{unit}（阈值 {} {threshold:.2}{unit}）",
                        rule.minutes, rule.metric, rule.op
                    )
                };
                db.update(r#"
                    INSERT INTO alert_events (id,rule_id,rule_name,service,metric,actual_value,threshold,severity,
                      status,message,triggered_at_ms,window_minutes,instance) VALUES ('evt-'||left(uuid()::VARCHAR,10),?,?,?,?,?,?,?,'firing',?,?,?,nullif(?,''))
                "#,&[text(&rule.id),text(&rule.name),text(service),text(&rule.metric),D::Double(actual),
                      D::Double(threshold),text(&rule.severity),text(msg),int(now),int(rule.minutes),text(instance)])?;
                triggered += 1;
            } else if !matches && is_open {
                db.update("UPDATE alert_events SET status='resolved',closed_at_ms=? WHERE rule_id=? AND service=? AND coalesce(instance,'')=? AND status IN ('firing','acknowledged')",
                          &[int(now),text(&rule.id),text(service),text(instance)])?;
            }
        }
    }
    Ok(json!({"triggered":triggered}))
}

fn measurements(db: Db<'_>, rule: &Rule, from: i64, now: i64) -> Result<Vec<Value>> {
    if rule.metric == crate::pools::TIMEOUTS {
        return db.json(r#"SELECT json_object('service',service,'instance',instance,'actual',sum(value))::VARCHAR
            FROM metrics WHERE timestamp_ms BETWEEN ? AND ?
              AND metric_name='hikari.acquire.timeouts' AND language='java' AND value>=0
              AND json_extract_string(labels_json,'$.pool') IS NOT NULL
              AND (?='*' OR service=?) GROUP BY service,instance"#,
            &[int(from),int(now),text(&rule.service),text(&rule.service)]);
    }
    let (source, time, extra, expr) = match rule.metric.as_str() {
        "deadlock_threads" => (
            "metrics",
            "timestamp_ms",
            " AND metric_name='jvm.threads.deadlocked'",
            "max(value)",
        ),
        "p95_ms" => (
            "traces",
            "start_micros",
            " AND span_count>0",
            "quantile_cont(duration_micros,0.95)/1000",
        ),
        "p99_ms" => (
            "traces",
            "start_micros",
            " AND span_count>0",
            "quantile_cont(duration_micros,0.99)/1000",
        ),
        "error_rate" => (
            "traces",
            "start_micros",
            " AND span_count>0",
            "100.0*count(*) FILTER(WHERE error)/count(*)",
        ),
        _ => ("traces", "start_micros", "", "count(*) FILTER(WHERE error)"),
    };
    let multiplier = if source == "traces" { 1000 } else { 1 };
    let mut params = vec![int(from * multiplier), int(now * multiplier)];
    let mut filter = String::new();
    if rule.service != "*" {
        filter.push_str(" AND service=?");
        params.push(text(&rule.service));
    }
    db.json(
        &format!(
            "SELECT to_json(struct_pack(service:=service,actual:={expr}))::VARCHAR
             FROM {source} WHERE {time} BETWEEN ? AND ?{extra}{filter} GROUP BY service"
        ),
        &params,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use duckdb::Connection;

    #[test]
    fn adaptive_events_require_a_scored_minute_to_recover() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec("UPDATE alert_rules SET enabled=false")?;
        for metric in [anomalies::LATENCY, anomalies::ERRORS] {
            let rule = Rule::parse(&json!({"name":metric,"metric":metric,"service":"one",
                "operator":">","threshold":0,"windowMinutes":1,"severity":"warning","enabled":true}))?;
            upsert(db, rule)?;
        }
        db.exec("INSERT INTO traces SELECT i::VARCHAR,'one','app','root','get',(180+i//40)*60000000::BIGINT,
            IF(i>=760,300000,100000),i>=760,1,0 FROM range(800) t(i)")?;
        let minute = anomalies::MINUTE;
        assert_eq!(evaluate_at(db, 200 * minute)?["triggered"], 2);
        assert_eq!(evaluate_at(db, 200 * minute + 1000)?["triggered"], 0);
        evaluate_at(db, 201 * minute)?;
        assert_eq!(
            db.strings("SELECT status FROM alert_events WHERE threshold>0", &[])?,
            ["firing", "firing"]
        );
        db.exec(
            "INSERT INTO traces SELECT i::VARCHAR,'one','app','root','get',201*60000000::BIGINT,
            100000,false,1,0 FROM range(800,840) t(i)",
        )?;
        evaluate_at(db, 202 * minute)?;
        assert_eq!(
            db.strings("SELECT status FROM alert_events", &[])?,
            ["firing", "firing"]
        );
        db.exec(
            "INSERT INTO traces SELECT i::VARCHAR,'one','app','root','get',202*60000000::BIGINT,
            100000,false,1,0 FROM range(840,880) t(i)",
        )?;
        evaluate_at(db, 203 * minute)?;
        assert_eq!(
            db.strings("SELECT status FROM alert_events", &[])?,
            ["resolved", "resolved"]
        );
        Ok(())
    }

    #[test]
    fn hikari_events_split_services_with_same_instance_and_keep_missing_open() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec("INSERT INTO alert_rules (id,name,service,metric,operator,threshold,window_minutes,severity,enabled,created_at_ms,updated_at_ms)
            VALUES ('pool','pool','*','hikari_timeouts','>',0,1,'warning',true,1,1)")?;
        let sample = |service: &str, count: i64| {
            db.update(r#"INSERT INTO metrics VALUES (?,'same','java',?,'hikari.acquire.timeouts','gauge',?,'{"pool":"orders"}','p')"#,
            &[text(service),int(crate::now()),int(count)])
        };
        sample("one", 1)?;
        assert_eq!(evaluate(db)?["triggered"], 1);
        sample("two", 2)?;
        assert_eq!(evaluate(db)?["triggered"], 1);
        assert_eq!(evaluate(db)?["triggered"], 0);
        db.exec("UPDATE metrics SET timestamp_ms=0")?;
        sample("two", 0)?;
        evaluate(db)?;
        assert_eq!(db.strings("SELECT service||':'||status FROM alert_events WHERE rule_id='pool' ORDER BY service",&[])?,["one:firing","two:resolved"]);
        Ok(())
    }

    #[test]
    fn rules_page_handles_ties_literal_search_and_deleted_cursor() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec("INSERT INTO alert_rules SELECT 'w'||i,'target','infra.host','infra_missing','<',1,3,'warning',true,1,1,'Node_%'||i,NULL,NULL,NULL FROM range(3) t(i)")?;
        let mut q = crate::queries::Query::from([
            ("ruleLimit".into(), "2".into()),
            ("ruleQ".into(), "nOdE_%".into()),
            ("watchService".into(), "infra.host".into()),
            ("watchInstance".into(), "Node_%0".into()),
        ]);
        let first = list_page(db, 1, None, None, RulePage::parse(&q)?)?;
        assert_eq!(first["rules"][0]["id"], "w2");
        assert_eq!(first["nextRuleCursor"], json!({"ms":1,"id":"w1"}));
        assert_eq!(first["watchRule"]["id"], "w0");
        delete(db, "w1")?;
        q.insert("ruleBeforeMs".into(), "1".into());
        assert!(RulePage::parse(&q).is_err());
        q.insert("ruleBeforeId".into(), "w1".into());
        let rest = list_page(db, 1, None, None, RulePage::parse(&q)?)?;
        assert_eq!(rest["rules"].as_array().unwrap().len(), 1);
        assert_eq!(rest["rules"][0]["id"], "w0");
        assert!(rest["nextRuleCursor"].is_null());
        assert_eq!(
            list(db, 1, None, None)?["rules"].as_array().unwrap().len(),
            5
        );
        Ok(())
    }

    #[test]
    fn source_watches_use_their_own_time_windows_and_verified_samples() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let mut watch = json!({"name":"source","service":"infra.host","instance":"a",
            "threshold":1,"operator":"<","windowMinutes":1});
        for (id, metric, minutes) in [
            ("general", "infra_missing", 1),
            ("process", host_sources::PROCESS, 1),
            ("host", host_sources::HOST, 1),
            ("long", host_sources::HOST, 2),
        ] {
            watch["id"] = json!(id);
            watch["metric"] = json!(metric);
            watch["windowMinutes"] = json!(minutes);
            upsert(db, Rule::parse(&watch)?)?;
        }
        let host = "github.com/open-telemetry/opentelemetry-collector-contrib/receiver/hostmetricsreceiver/internal/scraper/cpuscraper";
        let insert = |name: &str,
                      scope: &str,
                      instance: &str,
                      labels: &str,
                      ms: i64|
         -> Result<()> {
            db.update("INSERT INTO otlp_metric_points VALUES ('infra.host',?,'unknown',?,?,?,'gauge',0,?, 's',?)",
                &[text(instance),int(ms),int(ms*1000000),text(name),text(labels),text(json!({"scope":[scope,""],"unit":"By"}).to_string())])?;
            Ok(())
        };
        let labels = json!({"process.pid":"1","mini.process.id":"a".repeat(64)}).to_string();
        insert("system.cpu.utilization", host, "a", "{}", 940000)?;
        insert("system.cpu.utilization", host, "a", "{}", 1000100)?;
        insert("system.cpu.utilization", host, "A", "{}", 999901)?;
        insert("system.cpu.utilization", "unknown", "a", "{}", 999902)?;
        insert("process.memory.usage", "mini-apm.linux", "a", "{}", 999903)?;
        insert("process.memory.usage", "different", "a", &labels, 999904)?;
        assert_eq!(evaluate_missing(db, 1000000)?, 1);
        assert_eq!(
            list(db, 5, Some("firing"), None)?["events"][0]["ruleId"],
            "process"
        );
        assert_eq!(evaluate_missing(db, 1000001)?, 1);
        assert_eq!(badge(db)?["firingCount"], 2);
        let view = host_sources::window(db, "a", 940001, 1000200, 1000001)?;
        assert_eq!(view["buckets"], json!([]));
        insert(
            "process.memory.usage",
            "mini-apm.linux",
            "a",
            &labels,
            1000002,
        )?;
        assert_eq!(evaluate_missing(db, 1000002)?, 0);
        assert_eq!(
            list(db, 5, Some("resolved"), None)?["events"][0]["ruleId"],
            "process"
        );
        let view = host_sources::window(db, "a", 940002, 1000002, 1000002)?;
        assert_eq!(view["buckets"].as_array().unwrap().len(), 1);
        assert_eq!(view["buckets"][0]["source"], "process");
        assert_eq!(view["buckets"][0]["points"], 1);
        assert_eq!(evaluate_missing(db, 1000100)?, 0);
        assert_eq!(badge(db)?["firingCount"], 0);
        assert_eq!(evaluate_missing(db, 1200000)?, 4);
        watch["metric"] = json!(host_sources::PROCESS);
        upsert(db, Rule::parse(&watch)?)?;
        assert_eq!(
            list(db, 5, Some("closed"), None)?["events"][0]["ruleId"],
            "long"
        );
        Ok(())
    }

    #[test]
    fn missing_data_uses_metric_time_and_exact_target() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        let mut rule = json!({"id":"watch","name":"host","service":"infra.host","instance":"node",
            "metric":"infra_missing","threshold":1,"operator":"<","windowMinutes":1});
        for (key, value) in [
            ("service", json!("*")),
            ("instance", json!("")),
            ("threshold", json!(0)),
            ("operator", json!(">")),
            ("windowMinutes", json!(0)),
        ] {
            let mut invalid = rule.clone();
            invalid[key] = value;
            assert!(Rule::parse(&invalid).is_err());
        }
        upsert(db, Rule::parse(&rule)?)?;
        rule["id"] = json!("long");
        rule["windowMinutes"] = json!(5);
        upsert(db, Rule::parse(&rule)?)?;
        db.exec(
            r#"
            INSERT INTO otlp_metric_points
            SELECT service,instance,'unknown',t,t::BIGINT*1000000,'cpu','gauge',0,'{}','s','{}'
            FROM (VALUES ('infra.host','node',940000), ('infra.host','node',1000100),
                         ('infra.host','Node',1000000), ('infra.redis','node',1000000))
            AS sample(service,instance,t)
        "#,
        )?;
        assert_eq!(evaluate_missing(db, 1000000)?, 0);
        assert_eq!(evaluate_missing(db, 1000001)?, 1);
        let events = list(db, 10, Some("firing"), None)?;
        assert_eq!(events["events"][0]["ruleId"], "watch");
        acknowledge(db, events["events"][0]["id"].as_str().unwrap())?;
        assert_eq!(evaluate_missing(db, 1000002)?, 0);
        assert_eq!(evaluate_missing(db, 1000100)?, 0);
        assert_eq!(
            list(db, 10, Some("resolved"), None)?["events"][0]["closedAtMs"],
            1000100
        );
        assert_eq!(evaluate_missing(db, 1400100)?, 2);
        rule["instance"] = json!("node-b");
        upsert(db, Rule::parse(&rule)?)?;
        assert_eq!(
            list(db, 10, Some("closed"), None)?["events"][0]["instance"],
            "node"
        );
        assert_eq!(badge(db)?["firingCount"], 1);
        assert!(badge(db)?.get("rules").is_none());
        assert_eq!(evaluate_missing(db, 1400101)?, 1);
        assert_eq!(badge(db)?["firingCount"], 2);
        Ok(())
    }
}
