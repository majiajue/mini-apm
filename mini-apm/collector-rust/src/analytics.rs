use crate::db::{Db, int, text};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn overview(db: Db<'_>, from: i64, to: i64, service: Option<&str>) -> Result<Value> {
    // Keep the Java overview's per-service-summary semantics, including its 500 ms Apdex threshold.
    let mut params = vec![int(from.saturating_mul(1000)), int(to.saturating_mul(1000))];
    if let Some(service) = service {
        params.push(text(service));
    }
    let filter = if service.is_some() {
        " AND service=?"
    } else {
        ""
    };
    let trace_sql = format!(
        "WITH windowed AS (SELECT * FROM traces WHERE span_count>0 AND start_micros BETWEEN ? AND ?{filter})"
    );
    let span_sql = format!(
        "WITH windowed AS (SELECT * FROM spans WHERE start_micros BETWEEN ? AND ?{filter})"
    );
    let minutes = (to.saturating_sub(from) as f64 / 60_000.0).max(1.0 / 60.0);
    let mut kpi=db.json(&format!(r#"{trace_sql}
        SELECT to_json(struct_pack(requests:=count(*),rpm:=round(count(*)/{minutes},2),
          errors:=count(*) FILTER(WHERE error),errorRate:=coalesce(round(100.0*count(*) FILTER(WHERE error)/nullif(count(*),0),2),0),
          slowRequests:=count(*) FILTER(WHERE duration_micros>=800000),activeServices:=count(DISTINCT service),
          avgMs:=coalesce(round(avg(duration_micros)/1000,2),0),
          p50Ms:=coalesce(round(quantile_cont(duration_micros,0.50)/1000,2),0),
          p95Ms:=coalesce(round(quantile_cont(duration_micros,0.95)/1000,2),0),
          p99Ms:=coalesce(round(quantile_cont(duration_micros,0.99)/1000,2),0),
          apdex:=coalesce(round((count(*) FILTER(WHERE NOT error AND duration_micros<=500000) +
            0.5*count(*) FILTER(WHERE NOT error AND duration_micros BETWEEN 500001 AND 2000000))/nullif(count(*),0),2),1)))::VARCHAR
        FROM windowed
    "#),&params)?.pop().unwrap();
    let mut process_params = vec![int(from.max(0))];
    if let Some(service) = service {
        process_params.push(text(service));
    }
    kpi["activeInstances"] = json!(
        db.strings(
            &format!("SELECT count(*)::VARCHAR FROM processes WHERE last_seen_ms>=?{filter}"),
            &process_params
        )?[0]
            .parse::<u64>()?
    );
    let bucket = match to.saturating_sub(from) {
        ..=1_200_000 => 30_000,
        1_200_001..=7_200_000 => 60_000,
        7_200_001..=43_200_000 => 300_000,
        _ => 900_000,
    };
    let timeseries=db.json(&format!(r#"{trace_sql}
        SELECT to_json(struct_pack(timestamp:=CAST(floor(start_micros/1000/{bucket})*{bucket} AS BIGINT),
          requests:=count(*),errors:=count(*) FILTER(WHERE error),
          errorRate:=round(100.0*count(*) FILTER(WHERE error)/count(*),2),avgMs:=round(avg(duration_micros)/1000,2),
          p95Ms:=round(quantile_cont(duration_micros,0.95)/1000,2),p99Ms:=round(quantile_cont(duration_micros,0.99)/1000,2)))::VARCHAR
        FROM windowed GROUP BY floor(start_micros/1000/{bucket}) ORDER BY floor(start_micros/1000/{bucket})
    "#),&params)?;
    let services=db.json(&format!(r#"{trace_sql}
        SELECT to_json(struct_pack(service:=t.service,language:=coalesce(max(p.language),'unknown'),
          instances:=count(DISTINCT t.instance),requests:=count(*),errors:=count(*) FILTER(WHERE t.error),
          errorRate:=round(100.0*count(*) FILTER(WHERE t.error)/count(*),2),avgMs:=round(avg(t.duration_micros)/1000,2),
          p95Ms:=round(quantile_cont(t.duration_micros,0.95)/1000,2),
          p99Ms:=round(quantile_cont(t.duration_micros,0.99)/1000,2),
          apdex:=round((count(*) FILTER(WHERE NOT t.error AND t.duration_micros<=500000) +
            0.5*count(*) FILTER(WHERE NOT t.error AND t.duration_micros BETWEEN 500001 AND 2000000))/count(*),2)))::VARCHAR
        FROM windowed t LEFT JOIN processes p ON t.service=p.service AND t.instance=p.instance
        GROUP BY t.service ORDER BY count(*) FILTER(WHERE t.error) DESC,count(*) DESC,t.service
    "#),&params)?;
    let endpoints=db.json(&format!(r#"{trace_sql}
        SELECT to_json(struct_pack(service:=service,endpoint:=root_name,requests:=count(*),errors:=count(*) FILTER(WHERE error),
          errorRate:=round(100.0*count(*) FILTER(WHERE error)/count(*),2),avgMs:=round(avg(duration_micros)/1000,2),
          p95Ms:=round(quantile_cont(duration_micros,0.95)/1000,2),maxMs:=round(max(duration_micros)/1000,2)))::VARCHAR
        FROM windowed GROUP BY service,root_name ORDER BY quantile_cont(duration_micros,0.95) DESC,count(*) DESC LIMIT 12
    "#),&params)?;
    let slow=db.json(&format!(r#"{span_sql}
        SELECT to_json(struct_pack(service:=service,sql:=name,calls:=count(*),errors:=count(*) FILTER(WHERE error),
          avgMs:=round(avg(duration_micros)/1000,2),maxMs:=round(max(duration_micros)/1000,2),
          sampleTraceId:=arg_max(trace_id,duration_micros)))::VARCHAR
        FROM windowed WHERE component='jdbc' GROUP BY service,name ORDER BY avg(duration_micros) DESC,count(*) DESC LIMIT 12
    "#),&params)?;
    let mut errors=db.json(&format!(r#"{span_sql}
        SELECT to_json(struct_pack(service:=service,name:=name,component:=component,count:=count(*),
          lastSeenMs:=max(start_micros)//1000,sampleTraceId:=arg_max(trace_id,start_micros),
          tags:=arg_max(tags_json,start_micros)::JSON))::VARCHAR
        FROM windowed WHERE error GROUP BY service,name,component ORDER BY count(*) DESC,max(start_micros) DESC LIMIT 15
    "#),&params)?;
    for error in &mut errors {
        let tags = error.as_object_mut().unwrap().remove("tags").unwrap();
        let message = tags["error"]
            .as_str()
            .map(|s| s.lines().next().unwrap_or(s).to_owned())
            .or_else(|| {
                tags.get("http.status_code").map(|s| {
                    format!(
                        "HTTP {}",
                        s.as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| s.to_string())
                    )
                })
            })
            .unwrap_or_else(|| "error=true".into());
        error["message"] = json!(message);
    }
    let mut result = json!({"fromMs":from,"toMs":to,"kpi":kpi,"timeseries":timeseries,
                          "services":services,"endpoints":endpoints,"slowSql":slow,"topErrors":errors});
    if let Some(service) = service {
        result["service"] = json!(service);
    }
    Ok(result)
}

pub fn topology(db: Db<'_>, from: i64, to: i64) -> Result<Value> {
    let params = [int(from.saturating_mul(1000)), int(to.saturating_mul(1000))];
    let services=db.json(r#"
        SELECT to_json(struct_pack(id:=t.service,name:=t.service,type:='service',language:=coalesce(max(p.language),'unknown'),
          requests:=count(*),errors:=count(*) FILTER(WHERE t.error),errorRate:=round(100.0*count(*) FILTER(WHERE t.error)/count(*),2),
          avgMs:=round(avg(t.duration_micros)/1000,2),p95Ms:=round(quantile_cont(t.duration_micros,0.95)/1000,2)))::VARCHAR
        FROM traces t LEFT JOIN processes p ON t.service=p.service AND t.instance=p.instance
        WHERE t.span_count>0 AND t.start_micros BETWEEN ? AND ? GROUP BY t.service ORDER BY count(*) DESC
    "#,&params)?;
    let mut nodes: BTreeMap<String, Value> = services
        .into_iter()
        .map(|s| (s["id"].as_str().unwrap().into(), s))
        .collect();
    let mut edges=db.json(r#"
        SELECT to_json(struct_pack(source:=p.service,target:=c.service,protocol:='HTTP',calls:=count(*),
          errors:=count(*) FILTER(WHERE c.error OR p.error),errorRate:=round(100.0*count(*) FILTER(WHERE c.error OR p.error)/count(*),2),
          avgMs:=round(avg(p.duration_micros)/1000,2),p95Ms:=round(quantile_cont(p.duration_micros,0.95)/1000,2)))::VARCHAR
        FROM spans c JOIN spans p ON c.trace_id=p.trace_id AND c.parent_id=p.span_id
        WHERE c.service<>p.service AND c.start_micros BETWEEN ? AND ?
        GROUP BY p.service,c.service ORDER BY count(*) DESC
    "#,&params)?;
    edges.extend(db.json(r#"
        SELECT to_json(struct_pack(source:=service,target:='db:'||service||'-h2',protocol:='JDBC',calls:=count(*),
          errors:=count(*) FILTER(WHERE error),errorRate:=round(100.0*count(*) FILTER(WHERE error)/count(*),2),
          avgMs:=round(avg(duration_micros)/1000,2),p95Ms:=round(quantile_cont(duration_micros,0.95)/1000,2)))::VARCHAR
        FROM spans WHERE component='jdbc' AND start_micros BETWEEN ? AND ? GROUP BY service
    "#,&params)?);
    for edge in &edges {
        let source = edge["source"].as_str().unwrap();
        let target = edge["target"].as_str().unwrap();
        let jdbc = edge["protocol"] == "JDBC";
        let node = |id: &str, lang: &str| {
            json!({"id":id,"name":id,"type":"service","language":lang,
            "requests":0,"errors":0,"errorRate":0,"avgMs":0,"p95Ms":0})
        };
        nodes
            .entry(source.into())
            .or_insert_with(|| node(source, if jdbc { "java" } else { "unknown" }));
        if jdbc {
            nodes.insert(target.into(),json!({"id":target,"name":format!("{source} DB"),"type":"database",
                "language":"SQL/JDBC","requests":edge["calls"],"errors":edge["errors"],"errorRate":edge["errorRate"],
                "avgMs":edge["avgMs"],"p95Ms":edge["p95Ms"]}));
        } else {
            nodes
                .entry(target.into())
                .or_insert_with(|| node(target, "unknown"));
        }
    }
    Ok(
        json!({"fromMs":from,"toMs":to,"nodes":nodes.into_values().collect::<Vec<_>>(),"edges":edges}),
    )
}
