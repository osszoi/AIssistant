use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashMap;

// the extractor re-creates the same entity on every batch, so the graph ends up
// with dozens of nodes literally called "Alex". this collapses nodes that are the
// same type AND the exact same name once normalized.
//
// deliberately does NOT merge on first name: a team can have two people called
// "Alex", and that would fuse them.

#[derive(Debug, Default)]
pub struct MergeReport {
    pub groups: usize,
    pub nodes_removed: usize,
    pub edges_before: usize,
    pub edges_after: usize,
}

pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.trim().chars() {
        let c = match ch {
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
            'ñ' | 'Ñ' => 'n',
            c => c,
        };
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
            }
            prev_space = true;
        } else {
            for l in c.to_lowercase() {
                out.push(l);
            }
            prev_space = false;
        }
    }
    out.trim().to_string()
}

struct Edge {
    source: String,
    target: String,
    kind: String,
    count: i64,
    first: String,
    last: String,
    canonical: Option<i64>,
}

pub fn merge_exact_duplicates(conn: &Connection) -> Result<MergeReport> {
    let mut nodes: Vec<(String, String, String)> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, type, name FROM graph_nodes")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?;
        for row in rows {
            nodes.push(row?);
        }
    }
    if nodes.is_empty() {
        return Ok(MergeReport::default());
    }

    let mut degree: HashMap<String, i64> = HashMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, type, mention_count, first_seen, last_seen, canonical_mention_id
             FROM graph_edges",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Edge {
                source: r.get(0)?,
                target: r.get(1)?,
                kind: r.get(2)?,
                count: r.get(3)?,
                first: r.get(4)?,
                last: r.get(5)?,
                canonical: r.get(6)?,
            })
        })?;
        for row in rows {
            let e = row?;
            *degree.entry(e.source.clone()).or_insert(0) += 1;
            *degree.entry(e.target.clone()).or_insert(0) += 1;
            edges.push(e);
        }
    }
    let edges_before = edges.len();

    let mut buckets: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (id, kind, name) in &nodes {
        buckets
            .entry((kind.clone(), normalize(name)))
            .or_default()
            .push(id.clone());
    }

    let mut remap: HashMap<String, String> = HashMap::new();
    let mut groups = 0;
    for ids in buckets.values() {
        if ids.len() < 2 {
            continue;
        }
        groups += 1;
        // busiest node wins; id breaks ties so the choice is stable across runs
        let canonical = ids
            .iter()
            .max_by_key(|id| (degree.get(*id).copied().unwrap_or(0), std::cmp::Reverse(id.as_str())))
            .unwrap()
            .clone();
        for id in ids {
            if *id != canonical {
                remap.insert(id.clone(), canonical.clone());
            }
        }
    }
    if remap.is_empty() {
        return Ok(MergeReport { groups: 0, nodes_removed: 0, edges_before, edges_after: edges_before });
    }

    let resolve = |id: &str| -> String { remap.get(id).cloned().unwrap_or_else(|| id.to_string()) };

    let mut merged: HashMap<(String, String, String), Edge> = HashMap::new();
    for e in edges {
        let s = resolve(&e.source);
        let t = resolve(&e.target);
        if s == t {
            continue;
        }
        let key = (s.clone(), t.clone(), e.kind.clone());
        merged
            .entry(key)
            .and_modify(|m| {
                m.count += e.count;
                if e.first < m.first {
                    m.first = e.first.clone();
                }
                if e.last > m.last {
                    m.last = e.last.clone();
                }
                m.canonical = m.canonical.or(e.canonical);
            })
            .or_insert(Edge { source: s, target: t, ..e });
    }
    let edges_after = merged.len();

    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM graph_edges", [])?;
    {
        let mut ins = tx.prepare(
            "INSERT INTO graph_edges
               (source_id, target_id, type, mention_count, first_seen, last_seen, canonical_mention_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for e in merged.values() {
            ins.execute((&e.source, &e.target, &e.kind, e.count, &e.first, &e.last, e.canonical))?;
        }
    }
    {
        let mut upd_s = tx.prepare("UPDATE edge_mentions SET source_id = ?2 WHERE source_id = ?1")?;
        let mut upd_t = tx.prepare("UPDATE edge_mentions SET target_id = ?2 WHERE target_id = ?1")?;
        let mut del_node = tx.prepare("DELETE FROM graph_nodes WHERE id = ?1")?;
        for (dup, canonical) in &remap {
            upd_s.execute((dup, canonical))?;
            upd_t.execute((dup, canonical))?;
            del_node.execute([dup])?;
        }
    }
    tx.execute("DELETE FROM edge_mentions WHERE source_id = target_id", [])?;
    // vector table is a sqlite-vec virtual table; absent in tests, so tolerate it
    for dup in remap.keys() {
        let _ = tx.execute("DELETE FROM node_vectors WHERE node_id = ?1", [dup]);
    }
    tx.commit()?;

    Ok(MergeReport { groups, nodes_removed: remap.len(), edges_before, edges_after })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE graph_nodes (id TEXT PRIMARY KEY, type TEXT NOT NULL, name TEXT NOT NULL,
                 description TEXT, updated_at TEXT, x REAL, y REAL);
             CREATE TABLE graph_edges (source_id TEXT, target_id TEXT, type TEXT NOT NULL,
                 mention_count INTEGER NOT NULL DEFAULT 1, first_seen TEXT NOT NULL,
                 last_seen TEXT NOT NULL, canonical_mention_id INTEGER,
                 PRIMARY KEY (source_id, target_id, type));
             CREATE TABLE edge_mentions (id INTEGER PRIMARY KEY AUTOINCREMENT, source_id TEXT NOT NULL,
                 target_id TEXT NOT NULL, type TEXT NOT NULL, context TEXT);",
        )
        .unwrap();
        c
    }

    fn node(c: &Connection, id: &str, kind: &str, name: &str) {
        c.execute(
            "INSERT INTO graph_nodes (id, type, name, updated_at) VALUES (?1, ?2, ?3, '')",
            (id, kind, name),
        )
        .unwrap();
    }

    fn edge(c: &Connection, s: &str, t: &str, kind: &str, n: i64) {
        c.execute(
            "INSERT INTO graph_edges (source_id, target_id, type, mention_count, first_seen, last_seen)
             VALUES (?1, ?2, ?3, ?4, 'a', 'z')",
            (s, t, kind, n),
        )
        .unwrap();
    }

    fn names(c: &Connection) -> Vec<String> {
        let mut s = c.prepare("SELECT name FROM graph_nodes ORDER BY name").unwrap();
        s.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn collapses_exact_duplicate_names() {
        let c = conn();
        node(&c, "p1", "Person", "Alex");
        node(&c, "p2", "Person", " alex ");
        node(&c, "p3", "Person", "ALEX");
        node(&c, "t1", "Topic", "backend-api");
        edge(&c, "p1", "t1", "WORKS_ON", 1);
        edge(&c, "p2", "t1", "WORKS_ON", 2);

        let rep = merge_exact_duplicates(&c).unwrap();
        assert_eq!(rep.groups, 1);
        assert_eq!(rep.nodes_removed, 2);
        assert_eq!(names(&c).len(), 2);
        // the two WORKS_ON edges collapse into one with the counts summed
        let (n, total): (i64, i64) = c
            .query_row("SELECT COUNT(*), SUM(mention_count) FROM graph_edges", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((n, total), (1, 3));
    }

    #[test]
    fn never_merges_different_full_names() {
        let c = conn();
        node(&c, "a", "Person", "Alex Smith");
        node(&c, "b", "Person", "Alex Jones");
        node(&c, "d", "Person", "Alex");
        let rep = merge_exact_duplicates(&c).unwrap();
        assert_eq!(rep.nodes_removed, 0, "distinct names must survive");
        assert_eq!(names(&c).len(), 3);
    }

    #[test]
    fn never_merges_across_types() {
        let c = conn();
        node(&c, "a", "Person", "Roadmap");
        node(&c, "b", "Topic", "Roadmap");
        let rep = merge_exact_duplicates(&c).unwrap();
        assert_eq!(rep.nodes_removed, 0);
    }

    #[test]
    fn strips_accents_when_comparing() {
        let c = conn();
        node(&c, "a", "Person", "Zoë");
        node(&c, "b", "Person", "Zoe");
        let rep = merge_exact_duplicates(&c).unwrap();
        assert_eq!(rep.nodes_removed, 1);
    }

    #[test]
    fn drops_self_edges_created_by_merging() {
        let c = conn();
        node(&c, "p1", "Person", "Tom");
        node(&c, "p2", "Person", "tom");
        edge(&c, "p1", "p2", "MENTIONED", 4);
        merge_exact_duplicates(&c).unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM graph_edges", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "an edge between two merged nodes is a self-loop");
    }

    #[test]
    fn keeps_the_busiest_node_as_canonical() {
        let c = conn();
        node(&c, "quiet", "Person", "Grace");
        node(&c, "busy", "Person", "grace");
        node(&c, "t1", "Topic", "a");
        node(&c, "t2", "Topic", "b");
        edge(&c, "busy", "t1", "R", 1);
        edge(&c, "busy", "t2", "R", 1);
        edge(&c, "quiet", "t1", "Q", 1);
        merge_exact_duplicates(&c).unwrap();
        let survivor: String = c
            .query_row("SELECT id FROM graph_nodes WHERE type='Person'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(survivor, "busy");
    }

    #[test]
    fn rewrites_mentions_onto_the_survivor() {
        let c = conn();
        node(&c, "p1", "Person", "Pedro");
        node(&c, "p2", "Person", "pedro");
        node(&c, "t1", "Topic", "x");
        edge(&c, "p1", "t1", "R", 1);
        c.execute(
            "INSERT INTO edge_mentions (source_id, target_id, type) VALUES ('p2','t1','R')",
            [],
        )
        .unwrap();
        merge_exact_duplicates(&c).unwrap();
        let orphans: i64 = c
            .query_row("SELECT COUNT(*) FROM edge_mentions WHERE source_id='p2'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn is_idempotent() {
        let c = conn();
        node(&c, "p1", "Person", "Bob");
        node(&c, "p2", "Person", "bob");
        node(&c, "t1", "Topic", "x");
        edge(&c, "p1", "t1", "R", 1);
        edge(&c, "p2", "t1", "R", 1);
        merge_exact_duplicates(&c).unwrap();
        let second = merge_exact_duplicates(&c).unwrap();
        assert_eq!(second.nodes_removed, 0);
        assert_eq!(second.groups, 0);
    }
}
