//! Normalize SQL before enqueueing. Never store the input text, identifiers or bind values
//! in the display label. Identifiers distinguish otherwise identical statement shapes.
use crate::db::{Db, int, text};
use crate::queries::{self, Query};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use duckdb::types::Value as D;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

fn system(raw: &str) -> Option<&'static str> {
    if raw.len() > 32 {
        return None;
    }
    match raw.to_ascii_lowercase().as_str() {
        "postgresql" | "postgres" => Some("postgresql"),
        "mysql" => Some("mysql"),
        "mariadb" => Some("mariadb"),
        "h2" => Some("h2"),
        "sqlite" => Some("sqlite"),
        "oracle" => Some("oracle"),
        "mssql" | "microsoft.sql_server" => Some("mssql"),
        "duckdb" => Some("duckdb"),
        "db2" | "ibm.db2" => Some("db2"),
        "clickhouse" => Some("clickhouse"),
        "cockroachdb" => Some("cockroachdb"),
        _ => None,
    }
}

// All branches consume input. Handle PostgreSQL dollar quotes separately (variable delimiter).
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?isx)\A(?:
    \s+ | --[^\n]* | \x23[^\n]* | /\*.*?(?:\*/|\z)
    | [enbx]?'(?:''|\\.|[^'\\])*(?:'|\z)
    | "(?:""|\\.|[^"\\])*(?:"|\z) | `(?:``|[^`])*(?:`|\z)
    | \$(?:[a-z_]\w*)?\$ | \$[0-9]+ | [:@][a-z_]\w* | \?[0-9]*
    | 0x[0-9a-f]+ | (?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:e[+-]?[0-9]+)?
    | [a-z_]\w* | <> | != | >= | <= | :: | .
)"#,
    )
    .unwrap()
});

fn normalize(system: &str, source: &str) -> (String, String) {
    let mut digest = Sha256::new();
    digest.update(system.as_bytes());
    let mut shape = String::new();
    let mut rest = &source[..source.floor_char_boundary(4096)];
    while !rest.is_empty() {
        let raw = TOKEN.find(rest).unwrap().as_str();
        rest = &rest[raw.len()..];
        if raw.trim().is_empty()
            || raw.starts_with("--")
            || raw.starts_with("/*")
            || raw.starts_with('#')
            || raw == ";"
        {
            continue;
        }
        if raw.starts_with('$') && raw.ends_with('$') && raw.len() > 1 {
            rest = rest.split_once(raw).map_or("", |(_, tail)| tail);
        }
        let keyword = raw.to_ascii_uppercase();
        let (token, display) = match keyword.as_str() {
            s @ ("SELECT" | "FROM" | "WHERE" | "AND" | "OR" | "IN" | "JOIN" | "LEFT" | "RIGHT"
            | "INNER" | "OUTER" | "ON" | "ORDER" | "BY" | "GROUP" | "LIMIT" | "OFFSET"
            | "HAVING" | "ASC" | "DESC" | "AS" | "WITH" | "DISTINCT" | "COUNT" | "SUM"
            | "AVG" | "MAX" | "MIN" | "BETWEEN" | "IS" | "NOT" | "LIKE" | "UNION" | "ALL"
            | "EXISTS" | "CREATE" | "ALTER" | "DROP" | "TABLE" | "INSERT" | "INTO"
            | "VALUES" | "UPDATE" | "SET" | "DELETE" | "MERGE" | "RETURNING" | "CALL"
            | "BEGIN" | "COMMIT" | "ROLLBACK" | "EXPLAIN" | "(" | ")" | "," | "=" | "<>"
            | "!=" | "<" | ">" | ">=" | "<=" | "*" | "+" | "-" | "/" | "." | "::") => (s, s),
            "TRUE" | "FALSE" | "NULL" => ("?", "?"),
            s if !s.contains('\'')
                && (s.starts_with('_') || s.as_bytes()[0].is_ascii_alphabetic()) =>
            {
                (s, "…")
            }
            _ => ("?", "?"),
        };
        digest.update([0]);
        digest.update(token.as_bytes());
        if shape.len() < 180 {
            if !shape.is_empty() {
                shape.push(' ');
            }
            shape.push_str(display);
        }
    }
    if shape.is_empty() || shape == "…" {
        shape = "SQL".into();
    }
    if source.len() > 4096 {
        digest.update(b"\0truncated");
        shape.push_str(" …");
    }
    (shape, hex::encode(digest.finalize()))
}

pub const TARGET: &str = "mini_apm.db.instance";

fn valid_target(s: &str) -> bool {
    let bytes = s.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
}

pub fn sanitize(name: &str, tags: &mut Map<String, Value>, jdbc: bool) -> Option<String> {
    let db = tags
        .get("db.system")
        .and_then(Value::as_str)
        .and_then(system)
        .or_else(|| {
            if jdbc {
                tags.get("db.url")
                    .and_then(Value::as_str)
                    .and_then(|url| url.strip_prefix("jdbc:"))
                    .and_then(|url| url.split(':').next())
                    .and_then(system)
                    .or(Some("jdbc"))
            } else {
                None
            }
        })?;
    let (shape, key) = normalize(db, name);
    // Drivers sometimes repeat the complete query and parameters in exception messages.
    tags.retain(|k, v| {
        (k == "db.rows" && v.is_number())
            || (!jdbc && k.starts_with("k8s."))
            || (k == TARGET
                && matches!(db, "mysql" | "postgresql")
                && v.as_str().is_some_and(valid_target))
    });
    if jdbc {
        tags.insert("db.type".into(), json!("jdbc"));
    }
    tags.insert("db.system".into(), json!(db));
    tags.insert("mini.sql.fingerprint".into(), json!(key));
    Some(shape)
}

// On upgrade, old JDBC rows may contain the rendered query and driver URL.
// Hide these at read time without changing stored data or exposing bindings.
pub fn hide_legacy(span: &mut Value) {
    if span["component"] == "jdbc" && !span["tags"]["mini.sql.fingerprint"].is_string() {
        span["name"] = json!("JDBC");
        let rows = span["tags"]["db.rows"].as_i64();
        span["tags"] = json!({"db.type":"jdbc"});
        if let Some(n) = rows {
            span["tags"]["db.rows"] = json!(n);
        }
    }
}

pub fn prepare(node: &mut Value) -> bool {
    let mut changed = false;
    for span in node["spans"].as_array_mut().unwrap() {
        if span["component"] == "jdbc" {
            changed = true;
            let name = span["name"].take();
            span["name"] = json!(sanitize(
                name.as_str().unwrap(),
                span["tags"].as_object_mut().unwrap(),
                true
            ));
        }
    }
    changed
}

// No schema migration. Older JDBC rows can still be ranked by exact name without
// exposing the text on the overview. Only normalized SQL client spans count for OTLP.
const SOURCE: &str = r#"
WITH sql_spans AS (
 SELECT service,instance,trace_id,span_id,start_micros,duration_micros,error,component,
   CASE WHEN fingerprint IS NOT NULL THEN tags_json END AS detail_tags,
   CASE WHEN fingerprint IS NULL THEN 'JDBC' ELSE name END AS shape,
   coalesce(fingerprint,sha256('legacy:'||name)) AS fingerprint,
   coalesce(engine,'jdbc') AS engine
 FROM (
   SELECT *,meta[1] AS fingerprint,meta[2] AS engine FROM (
     SELECT service,instance,trace_id,span_id,start_micros,duration_micros,error,component,name,tags_json,
       json_extract_string(tags_json,['$."mini.sql.fingerprint"','$."db.system"'{target_path}]) AS meta
     FROM spans WHERE start_micros BETWEEN ? AND ? AND duration_micros>=0
       AND (component='jdbc' OR (component='db' AND kind='EXIT')) {filter}
   )
 ) WHERE {include}
)
"#;
pub fn source(filter: &str) -> String {
    SOURCE
        .replace("{filter}", filter)
        .replace("{target_path}", "")
        .replace("{include}", "component='jdbc' OR fingerprint IS NOT NULL")
}

// The target comes from the client span, never from the application instance.
// Apply the same predicate before ranking and before paging individual calls.
struct Target {
    system: String,
    instance: String,
}

impl Target {
    fn parse(q: &Query) -> Result<Self> {
        let system = queries::option(q, "dbSystem").context("dbSystem required")?;
        let instance = queries::option(q, "dbInstance").context("dbInstance required")?;
        ensure!(matches!(system, "mysql" | "postgresql"), "invalid dbSystem");
        ensure!(valid_target(instance), "invalid dbInstance");
        Ok(Self {
            system: system.into(),
            instance: instance.into(),
        })
    }

    fn source(&self, filter: &str, params: &mut Vec<D>) -> String {
        // Aliases cannot contain escapes. Prefilter the quoted value before parsing JSON.
        // Then verify the engine and the alias in the same extraction as the fingerprint.
        params.extend([
            text(format!(r#""{}""#, self.instance)),
            text(&self.system),
            text(&self.instance),
        ]);
        SOURCE
            .replace(
                "{filter}",
                &format!("{filter} AND kind='EXIT' AND contains(tags_json,?)"),
            )
            .replace("{target_path}", r#",'$."mini_apm.db.instance"'"#)
            .replace(
                "{include}",
                "fingerprint IS NOT NULL AND engine=? AND meta[3]=?",
            )
    }
}

const RANKED: &str = r#", ranked AS (
        SELECT service,engine,fingerprint,any_value(shape) AS label,count(*) AS calls,count(*) FILTER(WHERE error) AS errors,
          avg(duration_micros) AS mean,quantile_cont(duration_micros,0.95) AS p95,max(duration_micros) AS peak,
          arg_max(struct_pack(traceId:=trace_id,instance:=instance,spanId:=span_id),
              (duration_micros,start_micros,trace_id,instance,span_id)) AS sample
        FROM sql_spans GROUP BY service,engine,fingerprint
)"#;
const GROUP_ROW: &str = r#"json_object('service',service,'system',engine,'sql',label,'fingerprint',fingerprint,
      'calls',calls,'errors',errors,'avgMs',round(mean/1000,2),'p95Ms',round(p95/1000,2),'maxMs',round(peak/1000,2),
      'sampleTraceId',sample.traceId,'sampleInstance',sample.instance,'sampleSpanId',sample.spanId)"#;
const ORDER: &str = "ORDER BY p95 DESC,calls DESC,service,fingerprint";

pub fn overview(db: Db<'_>, filter: &str, params: &[D]) -> Result<Vec<Value>> {
    let prefix = source(filter);
    db.json(
        &format!("{prefix}{RANKED} SELECT {GROUP_ROW}::VARCHAR FROM ranked {ORDER} LIMIT 12"),
        params,
    )
}

// Preserve DuckDB's unrounded DOUBLE as text across cursor serialization.
// Multiple P95s can round to the same display value.
type RankCursor = (String, i64, String, String);
pub struct Groups {
    target: Target,
    from: i64,
    to: i64,
    service: Option<String>,
    after: Option<RankCursor>,
    limit: usize,
}

impl Groups {
    pub fn parse(q: &Query) -> Result<Self> {
        let target = Target::parse(q)?;
        let (from, to) = queries::time_window(q)?;
        let after = queries::option(q, "cursor")
            .map(|s| -> Result<RankCursor> {
                ensure!(s.len() <= 8192, "invalid cursor");
                let c: RankCursor = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?;
                let p95 = c.0.parse::<f64>()?;
                ensure!(
                    p95.is_finite() && p95 >= 0.0 && c.1 > 0 && crate::ingest::hex_id(&c.3, 64),
                    "invalid cursor"
                );
                Ok(c)
            })
            .transpose()
            .context("invalid cursor")?;
        Ok(Self {
            target,
            from,
            to,
            service: queries::option(q, "service").map(str::to_owned),
            after,
            limit: queries::limit(q, 12, 1, 50)?,
        })
    }

    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let mut params = vec![
            int(self.from.saturating_mul(1000)),
            int(self.to.saturating_mul(1000)),
        ];
        let mut filter = String::new();
        if let Some(service) = self.service {
            filter.push_str(" AND service=?");
            params.push(text(service));
        }
        let prefix = self.target.source(&filter, &mut params);
        let after = if let Some((p95, calls, service, key)) = self.after {
            params.extend([text(p95), int(calls), text(service), text(key)]);
            "WHERE (-p95,-calls,service,fingerprint) > (-CAST(? AS DOUBLE),-CAST(? AS BIGINT),?,?)"
        } else {
            ""
        };
        params.push(int(self.limit as i64 + 1));
        let mut rows = db.json(&format!(r#"{prefix}{RANKED}, page AS (
              SELECT * FROM ranked {after} {ORDER} LIMIT ?
            ) SELECT json_object('group',{GROUP_ROW},'p95',p95::VARCHAR)::VARCHAR FROM page {ORDER}"#),&params)?;
        let more = rows.len() > self.limit;
        rows.truncate(self.limit);
        let next = if more {
            let last = &rows[self.limit - 1];
            let group = &last["group"];
            Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&[
                &last["p95"],
                &group["calls"],
                &group["service"],
                &group["fingerprint"],
            ])?))
        } else {
            None
        };
        let groups: Vec<_> = rows
            .into_iter()
            .map(|mut row| row["group"].take())
            .collect();
        Ok(
            json!({"fromMs":self.from,"toMs":self.to,"dbSystem":self.target.system,
            "dbInstance":self.target.instance,"slowSql":groups,"hasMore":more,"nextCursor":next}),
        )
    }
}

type Cursor = (i64, i64, String, String, String);
pub struct Calls {
    target: Option<Target>,
    from: i64,
    to: i64,
    service: String,
    key: String,
    min: i64,
    errors: bool,
    after: Option<Cursor>,
    limit: usize,
}
impl Calls {
    pub fn parse(q: &Query) -> Result<Self> {
        let (from, to) = queries::time_window(q)?;
        let service = queries::option(q, "service")
            .context("service required")?
            .to_owned();
        let key = queries::option(q, "fingerprint")
            .context("fingerprint required")?
            .to_owned();
        ensure!(crate::ingest::hex_id(&key, 64), "invalid fingerprint");
        let min = queries::number(q, "minMs")?.unwrap_or(0);
        ensure!((0..=604800000).contains(&min), "invalid minMs");
        let errors = queries::option(q, "errors")
            .unwrap_or("false")
            .parse()
            .context("invalid errors")?;
        let after = queries::option(q, "cursor")
            .map(|s| -> Result<Cursor> {
                ensure!(s.len() <= 8192, "invalid cursor");
                let c: Cursor = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(s)?)?;
                ensure!(
                    crate::ingest::hex_id(&c.2, 32) && crate::ingest::hex_id(&c.4, 16),
                    "invalid cursor"
                );
                Ok(c)
            })
            .transpose()
            .context("invalid cursor")?;
        let target = (q.contains_key("dbSystem") || q.contains_key("dbInstance"))
            .then(|| Target::parse(q))
            .transpose()?;
        Ok(Self {
            target,
            from,
            to,
            service,
            key: key.to_ascii_lowercase(),
            min,
            errors,
            after,
            limit: queries::limit(q, 25, 1, 100)?,
        })
    }
    pub fn load(self, db: Db<'_>) -> Result<Value> {
        let mut params = vec![
            int(self.from.saturating_mul(1000)),
            int(self.to.saturating_mul(1000)),
            text(self.service),
            int(self.min * 1000),
        ];
        let mut filter = String::from(" AND service=? AND duration_micros>=?");
        if self.errors {
            filter.push_str(" AND error");
        }
        if let Some((duration, start, trace, instance, span)) = self.after {
            filter.push_str(
                " AND (duration_micros,start_micros,trace_id,instance,span_id)<(?,?,?,?,?)",
            );
            params.extend([
                int(duration),
                int(start),
                text(trace),
                text(instance),
                text(span),
            ]);
        }
        // Skip JSON parsing for unrelated fingerprints, retaining pre-upgrade JDBC rows.
        // Canonical JSON carries lowercase hex verbatim. The outer equality is authoritative.
        params.push(text(&self.key));
        let prefix = if let Some(target) = self.target {
            filter.push_str(" AND contains(tags_json,?)");
            target.source(&filter, &mut params)
        } else {
            filter.push_str(" AND (contains(tags_json,?) OR (component='jdbc' AND NOT contains(tags_json,'mini.sql.fingerprint')))");
            source(&filter)
        };
        params.extend([text(self.key), int(self.limit as i64 + 1)]);
        let sql = format!(
            r#"{} SELECT json_object('traceId',trace_id,'spanId',span_id,'service',service,
            'instance',instance,'dbInstance',json_extract_string(detail_tags,'$."mini_apm.db.instance"'),
            'startMicros',start_micros,'durationMicros',duration_micros,'error',error)::VARCHAR
            FROM sql_spans WHERE fingerprint=? ORDER BY duration_micros DESC,start_micros DESC,trace_id DESC,instance DESC,span_id DESC LIMIT ?"#,
            prefix
        );
        let mut calls = db.json(&sql, &params)?;
        let more = calls.len() > self.limit;
        calls.truncate(self.limit);
        let next = if more {
            let last = &calls[self.limit - 1];
            Some(
                URL_SAFE_NO_PAD.encode(serde_json::to_vec(
                    &[
                        "durationMicros",
                        "startMicros",
                        "traceId",
                        "instance",
                        "spanId",
                    ]
                    .map(|k| &last[k]),
                )?),
            )
        } else {
            None
        };
        Ok(json!({"calls":calls,"nextCursor":next,"hasMore":more}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sql_target_is_an_explicit_alias() {
        for (db, target, allowed) in [
            ("postgres", "orders-eu.1", true),
            ("mysql", "orders_2", true),
            ("mysql", "user:password@host", false),
            ("postgresql", "", false),
            ("mysql", &"x".repeat(129), false),
            ("sqlite", "orders", false),
        ] {
            let mut tags =
                json!({"db.system":db, TARGET:target, "db.url":"jdbc:mysql://localhost/db"});
            sanitize("select 1", tags.as_object_mut().unwrap(), true);
            assert_eq!(tags[TARGET].as_str(), allowed.then_some(target));
            assert!(tags.get("db.url").is_none());
        }
    }

    #[test]
    fn scoped_ranking_pages_ties_and_filters_before_aggregation() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec(r#"INSERT INTO spans
            SELECT printf('%032x',i),svc,'app-1','root',printf('%016x',i),NULL,'EXIT',component,'SELECT ?',
            1000,us,err,json_object('db.system',engine,'mini_apm.db.instance',target,
            'mini.sql.fingerprint',sha256(key_id),'other','orders')
            FROM (VALUES
            (1,'a','postgresql','orders','a',1001,true,'jdbc'),
            (2,'a','postgresql','orders','a',1002,false,'jdbc'),
            (3,'a','postgresql','orders','b',1002,true,'db'),
            (4,'b','postgresql','orders','a',1002,false,'jdbc'),
            (5,'a','postgresql','orders-replica','a',999999,true,'jdbc'),
            (6,'a','mysql','orders','a',999999,true,'jdbc'),
            (7,'a','postgresql','orders','c',1000,true,'jdbc'),
            (8,'a','postgresql','orders','d',1000,false,'db')
            ) v(i,svc,engine,target,key_id,us,err,component)"#)?;
        let mut q = Query::from([
            ("dbSystem".into(), "postgresql".into()),
            ("dbInstance".into(), "orders".into()),
            ("toMs".into(), "2".into()),
            ("limit".into(), "1".into()),
        ]);
        let mut groups = Vec::new();
        loop {
            let page = Groups::parse(&q)?.load(db)?;
            assert_eq!(page["slowSql"].as_array().unwrap().len(), 1);
            groups.push(page["slowSql"][0].clone());
            assert!(groups.len() <= 5);
            if !page["hasMore"].as_bool().unwrap() {
                break;
            }
            q.insert("cursor".into(), page["nextCursor"].as_str().unwrap().into());
        }
        assert_eq!(groups.len(), 5);
        for (group, id) in groups.iter().zip([3, 4, 2]) {
            assert_eq!(group["sampleSpanId"], format!("{id:016x}"));
            assert_eq!(group["p95Ms"], 1.0);
        }
        assert!(groups[3]["fingerprint"].as_str() < groups[4]["fingerprint"].as_str());
        assert_eq!(groups[2]["calls"], 2);
        assert_eq!(groups[2]["errors"], 1);
        q.remove("cursor");
        q.insert(
            "fingerprint".into(),
            groups[2]["fingerprint"].as_str().unwrap().to_owned(),
        );
        q.insert("service".into(), "a".into());
        q.insert("errors".into(), "true".into());
        let page = Calls::parse(&q)?.load(db)?;
        assert_eq!(page["calls"][0]["spanId"], "0000000000000001");
        assert_eq!(page["hasMore"], false);
        Ok(())
    }

    #[test]
    fn legacy_calls_remain_navigable_without_exposing_parameters() -> Result<()> {
        let conn = duckdb::Connection::open_in_memory()?;
        let db = Db {
            conn: &conn,
            remote: false,
        };
        db.initialize()?;
        db.exec(r#"INSERT INTO traces VALUES ('t','shop','app','s','GET /',1000,10,true,2,1);
          INSERT INTO spans VALUES ('t','shop','app','s','s',NULL,'ENTRY','http-server','GET /',1000,10,false,'{}'),
          ('t','shop','app','s','x','s','EXIT','jdbc','select secret',1001,5,true,'{"db.url":"secret","error":"secret","db.rows":3}')"#)?;
        let overview = crate::analytics::overview(db, 0, 2, None)?;
        assert!(!overview.to_string().contains("secret"));
        let group = &overview["slowSql"][0];
        assert_eq!(group["sql"], "JDBC");
        let q = Query::from([
            ("service".into(), "shop".into()),
            (
                "fingerprint".into(),
                group["fingerprint"].as_str().unwrap().into(),
            ),
            ("toMs".into(), "2".into()),
        ]);
        assert_eq!(Calls::parse(&q)?.load(db)?["calls"][0]["spanId"], "x");
        let detail = queries::trace(db, "t")?.unwrap();
        assert!(!detail.to_string().contains("secret"));
        assert_eq!(detail["spans"][1]["tags"]["db.rows"], 3);
        assert_eq!(
            db.strings("SELECT name FROM spans WHERE component='jdbc'", &[])?,
            ["select secret"]
        );
        Ok(())
    }

    #[test]
    fn values_are_not_part_of_sql_identity() {
        let base = normalize("postgresql", "Select * from orders where id=1 and name='a'");
        for raw in [
            "SELECT * FROM orders WHERE id = $1 AND name = $2",
            "select * from orders where id=123.0e-3 and name='s''ecret' -- sample",
            "/* comment */select * from Orders where id=? and name=$tag$secret$tag$;",
            "select * from orders where id=:id and name=E'X\\'Y'",
        ] {
            assert_eq!(normalize("postgresql", raw), base, "{raw}");
        }
        assert_eq!(base.0, "SELECT * FROM … WHERE … = ? AND … = ?");
        assert_ne!(
            base.1,
            normalize("postgresql", "select * from users where id=1 and name='a'").1
        );
        assert_ne!(
            base.1,
            normalize("mysql", "select * from orders where id=1 and name='a'").1
        );
        for raw in [
            "select '秘密",
            "select $$秘密",
            "select /*秘密",
            "select 0xDEAD",
            "select \"秘密\"",
            "select `秘密`",
            &"秘密".repeat(2000),
        ] {
            let label = normalize("mysql", raw).0;
            assert!(label.len() < 210 && !label.contains("秘密") && !label.contains("DEAD"));
        }
    }
}
