//! Demand-driven detection on completed service minutes. No model state, writes or background job.
mod impact;
use crate::db::{Db, int, text};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub const LATENCY: &str = "adaptive_p95_ms";
pub const ERRORS: &str = "adaptive_error_rate";
pub const MINUTE: i64 = 60_000;
const PAGE: i64 = 30;

pub fn valid_service(service: &str) -> bool {
    !service.trim().is_empty()
        && service != "*"
        && service.chars().count() <= 256
        && !service.chars().any(char::is_control)
}

pub fn window(service: &str, at: Option<i64>, now: i64) -> Result<i64> {
    ensure!(valid_service(service), "choose one service");
    let at = at.unwrap_or(now);
    ensure!((90 * MINUTE..=now).contains(&at), "invalid endMs");
    Ok(at / MINUTE * MINUTE)
}

// Four bounded ranges, never a continuous 72-hour history. Roll up before
// matching peers. Include three leading observations so pagination, recovery
// and single-minute alert evaluation see the same causal confirmation window.
const SCORE: &str = r#"
WITH buckets AS MATERIALIZED (
    SELECT start_micros // 60000000 AS m, count(*) AS n,
           approx_quantile(duration_micros, 0.95)/1000.0 AS latency,
           100.0*countif(error)/count(*) AS rate
    FROM traces
    WHERE service=? AND span_count>0 AND (
        (start_micros>=? AND start_micros<?) OR (start_micros>=? AND start_micros<?) OR
        (start_micros>=? AND start_micros<?) OR (start_micros>=? AND start_micros<?))
    GROUP BY m
), observations AS (
    SELECT r.i AS t, coalesce(b.n,0) AS samples,b.latency,b.rate
    FROM range(?,?) r(i) LEFT JOIN buckets b ON r.i=b.m
), peers AS (
    SELECT a.t, b.m, b.latency, b.rate, (a.t-b.m+2)//1440 AS days_ago
    FROM observations a JOIN buckets b ON b.m<a.t AND b.n>=20 AND a.samples>=20
      AND b.n*2<=a.samples*3 AND b.n*3>=a.samples*2
      AND (a.t-b.m<=60 OR abs(a.t-b.m-1440)<=2 OR
           abs(a.t-b.m-2880)<=2 OR abs(a.t-b.m-4320)<=2)
), history AS (
    SELECT t,days_ago>0 AS daily,count(*) AS n,count(DISTINCT days_ago) AS days,
           median(latency) AS typical_ms, mad(latency) AS noise_ms,
           median(rate) AS typical_rate, mad(rate) AS noise_rate
    FROM peers GROUP BY t,daily
), chosen AS (
    SELECT a.*,coalesce(d.n,h.n,0) AS peers, d.n IS NOT NULL AS daily,
           coalesce(d.typical_ms,h.typical_ms) AS expected_ms,
           coalesce(d.typical_rate,h.typical_rate) AS expected_rate,
           coalesce(d.noise_ms,h.noise_ms) AS noise_ms,
           coalesce(d.noise_rate,h.noise_rate) AS noise_rate
    FROM observations a
    LEFT JOIN history h ON h.t=a.t AND NOT h.daily
    LEFT JOIN history d ON d.t=a.t AND d.daily AND d.n>=9 AND d.days=3
), limits AS (
    SELECT t,samples,latency,rate,peers,daily,
        CASE WHEN daily OR peers>=12 THEN expected_ms END AS base_ms,
        CASE WHEN daily OR peers>=12 THEN expected_rate END AS base_rate,
        sqrt(greatest(expected_rate*(100-expected_rate),100)/nullif(samples,0)) AS se,
        greatest(20,0.25*expected_ms,6*noise_ms) AS strong_ms,
        greatest(12,0.15*expected_ms,3*noise_ms) AS weak_ms,
        greatest(3,300.0/nullif(samples,0),6*noise_rate,3*se) AS strong_rate,
        greatest(2,250.0/nullif(samples,0),3*noise_rate,2.25*se) AS weak_rate
    FROM chosen
), confirmed AS (
    SELECT *,coalesce(bool_or(latency>base_ms+weak_ms) OVER recent,false) AS prior_ms,
             coalesce(bool_or(rate>base_rate+weak_rate) OVER recent,false) AS prior_rate,
             -- Two isolated low counts should not lower the error threshold for one another.
             (coalesce(bool_or(rate>base_rate+strong_rate) OVER recent,false)
               OR countif(rate>base_rate+weak_rate) OVER recent=2) AS sustained_rate
    FROM limits WINDOW recent AS (ORDER BY t ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING)
), scores AS (
    SELECT *,base_ms + IF(prior_ms,weak_ms,strong_ms) AS upper_ms,
           CASE WHEN base_rate IS NOT NULL THEN least(100,base_rate+
               IF(sustained_rate,weak_rate,strong_rate)) END AS upper_rate,
           latency>upper_ms AS high_ms, rate>upper_rate AS high_rate
    FROM confirmed
), signals AS (
    SELECT *,
        CASE WHEN high_ms AND (prior_ms OR latency-base_ms>=greatest(50,0.5*base_ms)) THEN 'fire'
             WHEN NOT high_ms AND NOT lag(high_ms) OVER w THEN 'clear' ELSE 'hold' END AS ms_action,
        CASE WHEN high_rate AND (prior_rate OR rate-base_rate>=greatest(12,600.0/samples)) THEN 'fire'
             WHEN NOT high_rate AND NOT lag(high_rate) OVER w THEN 'clear' ELSE 'hold' END AS rate_action
    FROM scores WINDOW w AS (ORDER BY t)
)
SELECT to_json(struct_pack(startMs:=t*60000,samples:=samples,peers:=peers,
    baseline:=IF(daily,'daily','hourly'),latencyMs:=latency,errorRate:=rate,
    expectedMs:=base_ms,expectedRate:=base_rate,upperMs:=upper_ms,upperRate:=upper_rate,
    latencyHigh:=high_ms,errorsHigh:=high_rate,latencyAction:=ms_action,errorAction:=rate_action,
    latencyWeak:=high_ms AND latency<=base_ms+strong_ms,
    errorsWeak:=high_rate AND rate<=base_rate+strong_rate))::VARCHAR
FROM signals WHERE t>=? ORDER BY t
"#;

fn score(db: Db<'_>, service: &str, end: i64, minutes: i64) -> Result<Vec<Value>> {
    let until = end / MINUTE;
    let start = until - minutes - 3;
    let mut params = vec![text(service)];
    let micros = |minute| int(minute * MINUTE * 1000);
    params.extend([micros(start - 60), micros(until)]);
    for day in 1..=3 {
        let offset = day * 1440;
        params.extend([micros(start - offset - 2), micros(until - offset + 2)]);
    }
    params.extend([int(start), int(until), int(start + 3)]);
    db.json(SCORE, &params)
}

pub fn latest(db: Db<'_>, service: &str, now: i64) -> Result<Value> {
    Ok(score(db, service, now, 1)?.pop().unwrap_or(Value::Null))
}

pub fn report(db: Db<'_>, service: &str, end: i64) -> Result<Value> {
    let points = score(db, service, end, PAGE)?;
    Ok(
        json!({"service":service,"fromMs":end-PAGE*MINUTE,"endMs":end,"points":points,
        "historyMinutes":60,"minSamples":20,"minPeers":12,"dailyDays":3,"dailyRadius":2,"minDailyPeers":9}),
    )
}

// Compare just the selected minute with its ten predecessors. A parent trace
// and its SQL can both regress: their estimated excess times are not additive.
fn causes(db: Db<'_>, service: &str, from: i64, end: i64) -> Result<Vec<Value>> {
    let since = (from - 10 * MINUTE) * 1000;
    let until = end * 1000 - 1;
    let source = crate::slow_sql::source(" AND service=?");
    db.json(&format!(r#"{source}, callers AS (
        -- Only a real EXIT -> ENTRY edge is evidence of a call. Keep one
        -- identity per caller; a reused span ID across instances is ambiguous.
        SELECT trace_id,span_id
        FROM spans WHERE service=? AND kind='EXIT' AND component NOT IN ('jdbc','db')
          AND start_micros BETWEEN ? AND ?
        GROUP BY trace_id,span_id HAVING count(*)=1
    ), observations AS (
        SELECT 'sql' AS dim, fingerprint AS id, shape AS label, service,instance,
               trace_id,span_id,start_micros,duration_micros,error
        FROM sql_spans
        UNION ALL
        SELECT 'instance',instance,instance,service,instance,trace_id,root_span_id,
               start_micros,duration_micros,error
        FROM traces WHERE start_micros BETWEEN ? AND ? AND service=? AND span_count>0
        UNION ALL
        SELECT 'downstream',c.service,c.service,c.service,c.instance,c.trace_id,c.span_id,
               c.start_micros,c.duration_micros,c.error
        FROM spans c SEMI JOIN callers p ON p.trace_id=c.trace_id AND p.span_id=c.parent_id
        WHERE c.kind='ENTRY' AND c.service<>? AND c.start_micros BETWEEN ? AND ?
    ), measured AS (
        SELECT *, start_micros>=? AS current_minute FROM observations
    ), by_target AS (
        SELECT dim,id,any_value(label) FILTER(current_minute) AS label,
            countif(current_minute) AS n,countif(NOT current_minute) AS history,
            avg(duration_micros) FILTER(current_minute)/1000 AS ms,
            avg(duration_micros) FILTER(NOT current_minute)/1000 AS previous_ms,
            avg(error::INT) FILTER(current_minute)*100 AS rate,
            avg(error::INT) FILTER(NOT current_minute)*100 AS previous_rate,
            arg_max(struct_pack(service:=service,instance:=instance,traceId:=trace_id,spanId:=span_id),
                    (error,duration_micros,trace_id,span_id)) FILTER(current_minute) AS sample
        FROM measured GROUP BY dim,id
    ), changes AS (
        SELECT *,greatest(0,ms-previous_ms)*n AS extra_ms,
            greatest(0,rate-previous_rate)*n/100 AS extra_errors
        FROM by_target WHERE n>=3 AND history>=10
    )
    SELECT to_json(struct_pack(kind:=dim,label:=label,samples:=n,history:=history,
        meanMs:=ms,previousMs:=previous_ms,errorRate:=rate,previousRate:=previous_rate,
        excessMs:=extra_ms,excessErrors:=extra_errors,sample:=sample))::VARCHAR
    FROM changes
    WHERE (ms-previous_ms>=greatest(5,previous_ms*0.2) OR extra_errors>=2)
    ORDER BY extra_errors DESC,extra_ms DESC,dim,id LIMIT 5"#),
    &[
        int(since),int(until),text(service),
        // Include callers near the boundary without joining all historical spans.
        text(service),int(since-MINUTE*1000),int(until+MINUTE*1000),
        int(since),int(until),text(service),
        text(service),int(since),int(until),
        int(from*1000),
    ])
}

// Evidence is a separate, user-selected minute. Reuse the masked SQL view.
pub fn evidence(db: Db<'_>, service: &str, end: i64) -> Result<Value> {
    let from = end - MINUTE;
    let params = [int(from * 1000), int(end * 1000 - 1), text(service)];
    // Bound both top-k sorts even when a service has a very busy minute.
    let traces = db.json(
        r#"WITH candidates AS NOT MATERIALIZED (
            SELECT trace_id,root_span_id,service,instance,duration_micros,error
            FROM traces WHERE start_micros BETWEEN ? AND ? AND service=? AND span_count>0
        ), samples AS (
            (SELECT * FROM candidates WHERE error ORDER BY duration_micros DESC,trace_id LIMIT 3)
            UNION ALL
            (SELECT * FROM candidates WHERE NOT error ORDER BY duration_micros DESC,trace_id LIMIT 3)
        )
        SELECT to_json(struct_pack(traceId:=trace_id,spanId:=root_span_id,service:=service,
            instance:=instance,durationMs:=duration_micros/1000.0,error:=error))::VARCHAR
        FROM samples ORDER BY duration_micros DESC,trace_id"#,
        &params,
    )?;
    let groups = crate::slow_sql::overview(db, " AND service=?", &params)?;
    Ok(
        json!({"service":service,"fromMs":from,"toMs":end-1,"traces":traces,"slowSql":groups,"causes":causes(db,service,from,end)?,"impact":impact::read(db,service,from,end)?}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_and_causality() -> Result<()> {
        let c = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &c,
            remote: false,
        };
        db.initialize()?;
        let end = 200 * MINUTE;
        assert!(window("*", None, end).is_err());
        assert!(window("a", Some(end + 1), end).is_err());
        db.exec("INSERT INTO traces SELECT i::VARCHAR,'a','one','root','get',(180+i//40)*60000000::BIGINT,100000,false,1,0 FROM range(800) t(i)")?;
        let point = latest(db, "a", end)?;
        assert_eq!(point["peers"], 19);
        assert_eq!(point["latencyHigh"], false);
        assert!(latest(db, "b", end)?["upperMs"].is_null());
        db.exec("UPDATE traces SET error=true,duration_micros=300000 WHERE start_micros>=199*60000000::BIGINT")?;
        let points = report(db, "a", end + MINUTE)?;
        let row = &points["points"][28];
        assert_eq!(row, &latest(db, "a", end)?);
        assert_eq!(row["latencyHigh"], true);
        assert_eq!(row["errorsHigh"], true);
        assert_eq!(row["expectedMs"], 100.0);
        assert_eq!(row["expectedRate"], 0.0);
        assert!(points["points"][29]["errorsHigh"].is_null());
        assert!(points["points"][20]["upperMs"].is_null());
        db.exec(
            "DELETE FROM traces WHERE start_micros>=199*60000000::BIGINT AND trace_id::INTEGER<780",
        )?;
        assert!(latest(db, "a", end)?["latencyHigh"].is_null());
        Ok(())
    }

    #[test]
    fn isolated_spikes_are_visible_but_do_not_page() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec("INSERT INTO traces SELECT i::VARCHAR,'a','one','root','get',(180+i//40)*60000000::BIGINT,
            IF(i>=760,130000,100000),i>=760 AND i%40<4,1,0 FROM range(800) t(i)")?;
        for timestamp in [200 * MINUTE, 200 * MINUTE + 30000] {
            let point = latest(db, "a", timestamp)?;
            assert_eq!(point["latencyHigh"], true);
            assert_eq!(point["errorsHigh"], true);
            assert_eq!(point["latencyAction"], "hold");
            assert_eq!(point["errorAction"], "hold");
        }
        Ok(())
    }

    #[test]
    fn daily_peers_confirm_weak_changes_without_looking_ahead() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        // A recurring 100 ms peak would be anomalous against the previous hour at 40 ms.
        db.exec(
            "INSERT INTO traces SELECT 'h'||i,'a','one','root','get',(4980+i//40)*60000000::BIGINT,
            40000,false,1,0 FROM range(800) t(i)",
        )?;
        db.exec(
            "INSERT INTO traces SELECT 'd'||d||'-'||i,'a','one','root','get',
            (4998+i//40-d*1440)*60000000::BIGINT,100000,false,1,0
            FROM range(1,4) days(d),range(320) t(i)",
        )?;
        db.exec(
            "INSERT INTO traces SELECT 'n'||i,'a','one','root','get',(5000+i//40)*60000000::BIGINT,
            CASE WHEN i<40 THEN 100000 WHEN i<120 THEN 118000 ELSE 130000 END,
            i>=40 AND i%40<IF(i<80,4,3),1,0 FROM range(160) t(i)",
        )?;
        let day = latest(db, "a", 5001 * MINUTE)?;
        assert_eq!(day["baseline"], "daily");
        assert_eq!(day["peers"], 15);
        assert_eq!(day["latencyHigh"], false);
        let first = latest(db, "a", 5002 * MINUTE)?;
        assert_eq!(first["latencyHigh"], false);
        let point = latest(db, "a", 5003 * MINUTE)?;
        assert_eq!(point["latencyWeak"], true);
        assert_eq!(point["errorsWeak"], true);
        assert_eq!(point["errorAction"], "fire");
        assert_eq!(point["latencyAction"], "fire");
        assert_eq!(point, report(db, "a", 5004 * MINUTE)?["points"][28]);
        db.exec("DELETE FROM traces WHERE starts_with(trace_id,'d3-')")?;
        assert_eq!(latest(db, "a", 5001 * MINUTE)?["baseline"], "hourly");
        Ok(())
    }
}
