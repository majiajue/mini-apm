//! Bounded error propagation for one service minute. Only walk ancestors
//! and descendants of the selected fragments, never siblings of an ancestor.
use super::{Db, MINUTE, Result, Value, int, json, text};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

const TRACES: usize = 128;
const SPANS: usize = 4096;
const EDGES: usize = 12;

struct Span {
    service: String,
    instance: String,
    root: String,
    id: String,
    parent: Option<String>,
    entry: bool,
    error: bool,
    at: i64,
}

#[derive(Default)]
struct Links {
    // Each trace contributes once per service pair, including retries.
    pairs: BTreeMap<(String, String), (usize, usize, Value)>,
    instances: HashSet<(String, String)>,
    services: HashSet<String>,
    linked: usize,
}

impl Links {
    fn add(&mut self, trace: &str, spans: &[Span], service: &str, from: i64, until: i64) {
        let mut exits = HashMap::new();
        let mut roots = HashMap::new();
        let mut anchors = Vec::new();
        for (i, s) in spans.iter().enumerate() {
            if !s.entry {
                // Span IDs reused by two instances cannot identify a caller.
                exits
                    .entry(&s.id)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(s));
            } else if s.error && s.root == s.id {
                roots.insert((&s.service, &s.instance, &s.id), i);
                if s.service == service && (from..until).contains(&s.at) {
                    anchors.push(i);
                }
            }
        }
        let mut parents = vec![None; spans.len()];
        let mut children = vec![Vec::new(); spans.len()];
        for (i, s) in spans.iter().enumerate() {
            if !s.entry || !s.error || s.root != s.id {
                continue;
            }
            let Some(exit) = s
                .parent
                .as_ref()
                .and_then(|id| exits.get(id))
                .copied()
                .flatten()
            else {
                continue;
            };
            if !exit.error || s.service == exit.service {
                continue;
            }
            if let Some(&caller) = roots.get(&(&exit.service, &exit.instance, &exit.root)) {
                parents[i] = Some(caller);
                children[caller].push(i);
            }
        }
        let mut counted = HashSet::new();
        for upstream in [true, false] {
            let mut queue: VecDeque<_> = anchors.iter().map(|&i| (i, 0)).collect();
            let mut seen = HashSet::new();
            while let Some((i, depth)) = queue.pop_front() {
                if !seen.insert(i) {
                    continue;
                }
                let node = &spans[i];
                self.services.insert(node.service.clone());
                self.instances
                    .insert((node.service.clone(), node.instance.clone()));
                let next = if upstream {
                    parents[i].as_slice()
                } else {
                    &children[i][..]
                };
                for &j in next {
                    let (caller, callee) = if upstream {
                        (&spans[j], node)
                    } else {
                        (node, &spans[j])
                    };
                    let pair = (caller.service.clone(), callee.service.clone());
                    if counted.insert(pair.clone()) {
                        let target = &spans[j];
                        let (count, hops, sample) =
                            self.pairs
                                .entry(pair)
                                .or_insert((0, usize::MAX, Value::Null));
                        *count += 1;
                        if depth + 1 < *hops {
                            *hops = depth + 1;
                            *sample = json!({"service":target.service,"instance":target.instance,"traceId":trace,
                                           "spanId":target.id,"startMs":target.at/1000});
                        }
                    }
                    queue.push_back((j, depth + 1));
                }
            }
        }
        self.linked += usize::from(!counted.is_empty());
    }
}

pub(super) fn read(db: Db<'_>, service: &str, from: i64, end: i64) -> Result<Value> {
    let (lo, hi) = (from * 1000, end * 1000);
    let mut ids = db.strings(
        &format!(
            "SELECT trace_id FROM traces WHERE service=? AND error
        AND start_micros>=? AND start_micros<? AND span_count>0 ORDER BY trace_id LIMIT {}",
            TRACES + 1
        ),
        &[text(service), int(lo), int(hi)],
    )?;
    let mut truncated = ids.len() > TRACES;
    ids.truncate(TRACES);
    ids.dedup();
    let mut links = Links::default();
    let mut groups = BTreeMap::<String, Vec<Span>>::new();
    if !ids.is_empty() {
        let mut args = vec![int(lo - MINUTE * 1000), int(hi + MINUTE * 1000)];
        args.extend(ids.iter().map(text));
        let mut stmt = db.conn.prepare(&format!(
            "SELECT trace_id,service,instance,root_span_id,span_id,parent_id,
            kind='ENTRY',error,start_micros FROM spans WHERE start_micros>=? AND start_micros<?
            AND (kind='ENTRY' OR (kind='EXIT' AND component NOT IN ('jdbc','db')))
            AND trace_id IN ({}) ORDER BY trace_id,service,instance,span_id LIMIT {}",
            vec!["?"; ids.len()].join(","),
            SPANS + 1
        ))?;
        let mut rows = stmt.query(duckdb::params_from_iter(&args))?;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let trace: String = row.get(0)?;
            if count == SPANS {
                // Drop an incomplete final trace, including ambiguous exits.
                groups.remove(&trace);
                truncated = true;
                break;
            }
            groups.entry(trace).or_default().push(Span {
                service: row.get(1)?,
                instance: row.get(2)?,
                root: row.get(3)?,
                id: row.get(4)?,
                parent: row.get(5)?,
                entry: row.get(6)?,
                error: row.get(7)?,
                at: row.get(8)?,
            });
            count += 1;
        }
    }
    for (trace, spans) in &groups {
        links.add(trace, spans, service, lo, hi);
    }
    let mut pairs: Vec<_> = links.pairs.into_iter().collect();
    pairs.sort_by_key(|(_, (count, hops, _))| (*hops, std::cmp::Reverse(*count)));
    let edges:Vec<_>=pairs.iter().take(EDGES).map(|((caller,callee),(count,hops,sample))|
        json!({"caller":caller,"callee":callee,"traces":count,"hops":hops,"sample":sample})).collect();
    Ok(
        json!({"sampledTraces":groups.len(),"linkedTraces":links.linked,
        "services":links.services.len(),"instances":links.instances.len(),
        "truncated":truncated,"edgeCount":pairs.len(),"edges":edges}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(service: &str, id: &str, parent: &str, root: &str) -> Span {
        Span {
            service: service.into(),
            instance: "one".into(),
            id: id.into(),
            parent: Some(parent.into()),
            entry: root == id,
            root: root.into(),
            error: true,
            at: 1,
        }
    }
    #[test]
    fn branches_are_scoped_to_the_selected_failed_fragment() {
        let mut rows = vec![
            fragment("a", "1", "", "1"),
            fragment("a", "2", "1", "1"),
            fragment("b", "3", "2", "3"),
            fragment("b", "4", "3", "3"),
            fragment("c", "5", "4", "5"),
            fragment("a", "6", "1", "1"),
            fragment("sibling", "7", "6", "7"),
        ];
        let inspect = |rows: &[Span]| {
            let mut graph = Links::default();
            graph.add("t", rows, "b", 0, 2);
            graph
        };
        let graph = inspect(&rows);
        assert_eq!(graph.services.len(), 3);
        assert_eq!(graph.linked, 1);
        assert_eq!(graph.pairs.len(), 2);
        assert!(!graph.services.contains("sibling"));
        rows[3].error = false;
        assert_eq!(inspect(&rows).pairs.len(), 1);
        rows.push(fragment("other", "2", "0", "0"));
        assert_eq!(inspect(&rows).linked, 0);
        rows[2].at = 2;
        assert!(inspect(&rows).services.is_empty());
    }

    #[test]
    fn repeated_calls_do_not_inflate_failure_counts() {
        let rows = vec![
            fragment("a", "1", "", "1"),
            fragment("a", "2", "1", "1"),
            fragment("b", "3", "2", "3"),
            fragment("b", "4", "3", "3"),
            fragment("a", "5", "4", "5"),
            fragment("a", "6", "5", "5"),
            fragment("b", "7", "6", "7"),
        ];
        let mut graph = Links::default();
        graph.add("trace", &rows, "a", 0, 2);
        assert_eq!(graph.services.len(), 2);
        assert_eq!(graph.instances.len(), 2);
        assert_eq!(graph.linked, 1);
        assert_eq!(graph.pairs.len(), 2);
        assert!(graph.pairs.values().all(|(n, _, _)| *n == 1));
    }
}
