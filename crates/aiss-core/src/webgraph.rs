use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

use crate::paths;

pub fn graph_path() -> Result<PathBuf> {
    Ok(paths::project_dirs()?.data_dir().join("graph.html"))
}

// build the html into the data dir, return its path
pub fn generate(conn: &Connection) -> Result<PathBuf> {
    ensure_layout(conn)?;
    let nodes = load_nodes(conn)?;
    let edges = load_edges(conn)?;
    let html = render_html(&nodes, &edges);
    let path = graph_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&path, html).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub fn open_in_browser(path: &std::path::Path) -> Result<()> {
    let p = path.to_string_lossy().to_string();
    #[cfg(target_os = "linux")]
    let cmd = ("xdg-open", p);
    #[cfg(target_os = "macos")]
    let cmd = ("open", p);
    #[cfg(target_os = "windows")]
    let cmd = ("explorer", p);

    Command::new(cmd.0)
        .arg(cmd.1)
        .spawn()
        .with_context(|| format!("opening browser with {}", cmd.0))?;
    Ok(())
}

// makes sure every node has coordinates before a viewer asks for them. cheap
// no-op once the layout is warm; only pays the full cost on a db that was
// extracted before positions existed (or by an older cli build).
pub fn ensure_layout(conn: &Connection) -> Result<()> {
    let missing: i64 = conn.query_row(
        "SELECT COUNT(*) FROM graph_nodes WHERE x IS NULL OR y IS NULL",
        [],
        |r| r.get(0),
    )?;
    if missing > 0 {
        crate::graph::layout::refresh(conn)?;
    }
    Ok(())
}

pub fn load_nodes(conn: &Connection) -> Result<Vec<Value>> {
    let mut stmt =
        conn.prepare("SELECT id, type, name, description, x, y FROM graph_nodes")?;
    let rows = stmt
        .query_map([], |r| {
            let id: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let name: String = r.get(2)?;
            let desc: Option<String> = r.get(3)?;
            let x: Option<f64> = r.get(4)?;
            let y: Option<f64> = r.get(5)?;
            Ok(json!({
                "id": id,
                "label": name,
                "group": kind,
                "title": desc.unwrap_or_default(),
                "x": x,
                "y": y,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn load_edges(conn: &Connection) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT source_id, target_id, type, mention_count FROM graph_edges",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let s: String = r.get(0)?;
            let t: String = r.get(1)?;
            let typ: String = r.get(2)?;
            let count: i64 = r.get(3)?;
            Ok(json!({
                "from": s,
                "to": t,
                "label": typ.replace('_', " ").to_lowercase(),
                "value": count,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn render_html(nodes: &[Value], edges: &[Value]) -> String {
    let nodes_json = serde_json::to_string(nodes).unwrap_or_else(|_| "[]".into());
    let edges_json = serde_json::to_string(edges).unwrap_or_else(|_| "[]".into());

    let t = crate::theme::current();
    let hex = crate::theme::hex;
    let c_base = hex(t.base);
    let c_surface = hex(t.surface);
    let c_text = hex(t.text);
    let c_subtle = hex(t.subtle);
    let c_accent = hex(t.accent);
    let c_person = hex(t.person);
    let c_topic = hex(t.topic);
    let c_decision = hex(t.decision);
    let c_task = hex(t.task);

    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>aissistant · memory graph</title>
<script src="https://unpkg.com/vis-network@9.1.9/standalone/umd/vis-network.min.js"></script>
<style>
  * {{ box-sizing:border-box; }}
  html,body {{ margin:0; height:100%; background:{c_base}; color:{c_text};
    font-family:ui-sans-serif,system-ui,-apple-system,Segoe UI,Roboto,sans-serif; }}
  #net {{ width:100vw; height:100vh; }}
  header {{ position:fixed; top:18px; left:22px; z-index:10; pointer-events:none; }}
  header h1 {{ margin:0; font-size:18px; font-weight:700; letter-spacing:.5px; }}
  header h1 .star {{ color:{c_accent}; }}
  header p {{ margin:2px 0 0; font-size:12px; color:{c_subtle}; }}
  .legend {{ position:fixed; bottom:18px; left:22px; z-index:10; display:flex; gap:14px;
    background:{c_surface}; padding:10px 14px; border-radius:10px; opacity:.92;
    font-size:12px; color:{c_subtle}; }}
  .legend span {{ display:flex; align-items:center; gap:6px; }}
  .dot {{ width:10px; height:10px; border-radius:50%; display:inline-block; }}
  .empty {{ position:fixed; inset:0; display:flex; align-items:center; justify-content:center;
    color:{c_subtle}; font-size:15px; }}
</style>
</head>
<body>
<header>
  <h1><span class="star">✦</span> aissistant</h1>
  <p>your memory graph · {node_count} nodes · {edge_count} connections</p>
</header>
<div class="legend">
  <span><i class="dot" style="background:{c_person}"></i>Person</span>
  <span><i class="dot" style="background:{c_topic}"></i>Topic</span>
  <span><i class="dot" style="background:{c_decision}"></i>Decision</span>
  <span><i class="dot" style="background:{c_task}"></i>Task</span>
</div>
<div id="net"></div>
<script>
  const rawNodes = {nodes_json};
  const rawEdges = {edges_json};

  const groupColors = {{
    Person:   "{c_person}",
    Topic:    "{c_topic}",
    Decision: "{c_decision}",
    Task:     "{c_task}",
  }};

  if (rawNodes.length === 0) {{
    document.body.insertAdjacentHTML("beforeend",
      '<div class="empty">No memories yet — run <code>&nbsp;aiss sync&nbsp;</code> to build your graph.</div>');
  }} else {{
    const nodes = new vis.DataSet(rawNodes.map(n => {{
      const color = groupColors[n.group] || "{c_subtle}";
      return {{
        id: n.id, label: n.label, title: n.title || n.label, group: n.group,
        x: n.x, y: n.y,
        color: {{ background: color, border: color,
          highlight: {{ background: color, border: "#ffffff" }} }},
        font: {{ color: "{c_text}", size: 15, face: "ui-sans-serif" }},
        shape: "dot", size: 16,
      }};
    }}));

    const edges = new vis.DataSet(rawEdges.map(e => ({{
      from: e.from, to: e.to, label: "", relLabel: e.label, value: e.value,
      color: {{ color: "{c_surface}", highlight: "{c_accent}", opacity: 0.9 }},
      font: {{ color: "{c_text}", size: 12, strokeWidth: 4, strokeColor: "{c_base}", align: "middle" }},
      arrows: {{ to: {{ enabled: true, scaleFactor: 0.5 }} }},
      smooth: {{ type: "continuous" }},
    }})));

    const options = {{
      nodes: {{ borderWidth: 0, shadow: {{ enabled: true, size: 14, x: 0, y: 0, color: "rgba(0,0,0,0.4)" }} }},
      interaction: {{ hover: true, tooltipDelay: 120, navigationButtons: false }},
      physics: false,
    }};

    const network = new vis.Network(document.getElementById("net"), {{ nodes, edges }}, options);
    network.fit();

    // edge labels are a smear when always-on near hubs, so only show them for the focused node.
    // NOTE: mutating the DataSet (remove/add) inside hoverNode breaks vis-network's blur tracking,
    // so hover only *updates* edges. the remove/add bring-to-front trick is reserved for click/pin.
    const lit = {{ color: "{c_accent}", highlight: "{c_accent}", opacity: 1 }};
    const dim = {{ color: "{c_surface}", highlight: "{c_accent}", opacity: 0.9 }};
    let pinned = null;

    const showLabels = nodeId =>
      edges.update(network.getConnectedEdges(nodeId).map(id =>
        ({{ id, label: edges.get(id).relLabel, color: lit }})));
    const hideLabels = nodeId =>
      edges.update(network.getConnectedEdges(nodeId).map(id =>
        ({{ id, label: "", color: dim }})));
    const raiseAndShow = nodeId => {{
      const ids = network.getConnectedEdges(nodeId);
      const data = ids.map(id => {{ const e = edges.get(id); e.label = e.relLabel; e.color = lit; return e; }});
      edges.remove(ids);
      edges.add(data);
    }};

    // defer DataSet edits out of the hover handlers — editing inline desyncs vis's hover
    // tracking and blurNode stops firing, leaving labels stuck on.
    network.on("hoverNode", p => {{ if (!pinned) setTimeout(() => showLabels(p.node), 0); }});
    network.on("blurNode",  p => {{ if (!pinned) setTimeout(() => hideLabels(p.node), 0); }});
    network.on("selectNode", p => {{
      if (pinned) hideLabels(pinned);
      pinned = p.nodes[0];
      raiseAndShow(pinned);
    }});
    network.on("deselectNode", () => {{ if (pinned) {{ hideLabels(pinned); pinned = null; }} }});
  }}
</script>
</body>
</html>
"##,
        node_count = nodes.len(),
        edge_count = edges.len(),
        nodes_json = nodes_json,
        edges_json = edges_json,
        c_base = c_base,
        c_surface = c_surface,
        c_text = c_text,
        c_subtle = c_subtle,
        c_accent = c_accent,
        c_person = c_person,
        c_topic = c_topic,
        c_decision = c_decision,
        c_task = c_task,
    )
}
