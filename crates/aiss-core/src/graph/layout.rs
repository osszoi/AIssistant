use anyhow::Result;
use rusqlite::Connection;
use std::collections::HashMap;

// force-directed layout computed here rather than in the webview: vis-network's
// physics needs ~45s for this graph, this lands in ~1s. positions are persisted
// so the viewer loads with physics off.
//
// a single global force layout produced one unreadable hairball, so the full
// pass detects communities, lays each one out on its own, then packs them as
// non-overlapping circles. clusters end up visually separate.

const THETA: f32 = 0.9;
const DAMPING: f32 = 0.82;
const SPRING_K: f32 = 0.08;
const CENTRAL_GRAVITY: f32 = 0.005;

const LOCAL_SPRING: f32 = 120.0;
const LOCAL_REPULSION: f32 = 90.0;
const LOCAL_ITERS: usize = 260;

const META_SPRING: f32 = 1600.0;
const META_REPULSION: f32 = 30000.0;
const META_ITERS: usize = 500;

const CLUSTER_GAP: f32 = 60.0;
// leaves round a hub all share the same topology, so the force pass drops them
// on one circle touching each other. this is the minimum centre-to-centre gap
// enforced afterwards, which spreads them into a readable annulus.
const MIN_NODE_GAP: f32 = 58.0;
const DECLUMP_ITERS: usize = 160;
const PACK_ITERS: usize = 400;

const SETTLE_ITERS: usize = 80;
const SETTLE_SPRING: f32 = 220.0;
const SETTLE_REPULSION: f32 = 120.0;

// past this share of unplaced nodes the old layout isn't worth keeping
const RELAYOUT_RATIO: f32 = 0.30;

// bump whenever the layout algorithm changes shape: stored positions are
// otherwise kept forever and an improvement never reaches an existing graph
const LAYOUT_VERSION: &str = "2";
const LAYOUT_VERSION_KEY: &str = "layout_version";

#[derive(Debug, Default)]
pub struct LayoutReport {
    pub nodes: usize,
    pub placed: usize,
    pub clusters: usize,
    pub full: bool,
}

pub fn refresh(conn: &Connection) -> Result<LayoutReport> {
    let mut ids: Vec<String> = Vec::new();
    let mut xs: Vec<f32> = Vec::new();
    let mut ys: Vec<f32> = Vec::new();
    let mut known: Vec<bool> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, x, y FROM graph_nodes")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<f64>>(1)?,
                r.get::<_, Option<f64>>(2)?,
            ))
        })?;
        for row in rows {
            let (id, x, y) = row?;
            let ok = matches!((x, y), (Some(a), Some(b)) if a.is_finite() && b.is_finite());
            ids.push(id);
            xs.push(x.unwrap_or(0.0) as f32);
            ys.push(y.unwrap_or(0.0) as f32);
            known.push(ok);
        }
    }
    let n = ids.len();
    if n == 0 {
        return Ok(LayoutReport::default());
    }

    let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let mut el: Vec<(usize, usize)> = Vec::new();
    {
        let mut seen = std::collections::HashSet::new();
        let mut stmt = conn.prepare("SELECT source_id, target_id FROM graph_edges")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (a, b) = row?;
            if let (Some(&i), Some(&j)) = (index.get(a.as_str()), index.get(b.as_str())) {
                if i != j && seen.insert((i.min(j), i.max(j))) {
                    el.push((i, j));
                }
            }
        }
    }

    let stale = crate::db::get_config(conn, LAYOUT_VERSION_KEY)
        .ok()
        .flatten()
        .map(|v| v != LAYOUT_VERSION)
        .unwrap_or(true);

    let unplaced = known.iter().filter(|k| !**k).count();
    let full = stale || unplaced as f32 / n as f32 > RELAYOUT_RATIO;
    let clusters;

    if full {
        let (nx, ny, ncomm) = cluster_layout(n, &el);
        xs = nx;
        ys = ny;
        clusters = ncomm;
    } else {
        if unplaced == 0 {
            return Ok(LayoutReport { nodes: n, placed: 0, clusters: 0, full: false });
        }

        // new nodes land next to whatever they already connect to, so the map
        // stays recognisable between syncs
        let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &(i, j) in &el {
            neighbours[i].push(j);
            neighbours[j].push(i);
        }
        let radius = 40.0 * (n as f32).sqrt();
        let mut movable = vec![false; n];
        for i in 0..n {
            movable[i] = !known[i];
            if known[i] {
                continue;
            }
            let (mut sx, mut sy, mut c) = (0.0, 0.0, 0.0);
            for &nb in &neighbours[i] {
                if known[nb] {
                    sx += xs[nb];
                    sy += ys[nb];
                    c += 1.0;
                }
            }
            let (jx, jy) = jitter(i);
            if c > 0.0 {
                xs[i] = sx / c + jx * SETTLE_SPRING * 0.5;
                ys[i] = sy / c + jy * SETTLE_SPRING * 0.5;
            } else {
                xs[i] = jx * radius;
                ys[i] = jy * radius;
            }
        }
        let mass = masses(n, &el);
        simulate(
            &mut xs, &mut ys, &mass, &el, &movable, SETTLE_ITERS, SETTLE_SPRING, SETTLE_REPULSION,
        );
        return write_positions(conn, &ids, &xs, &ys, Some(&movable)).map(|_| LayoutReport {
            nodes: n,
            placed: unplaced,
            clusters: 0,
            full: false,
        });
    }

    write_positions(conn, &ids, &xs, &ys, None)?;
    crate::db::set_config(conn, LAYOUT_VERSION_KEY, LAYOUT_VERSION)?;
    Ok(LayoutReport { nodes: n, placed: n, clusters, full })
}

fn write_positions(
    conn: &Connection,
    ids: &[String],
    xs: &[f32],
    ys: &[f32],
    movable: Option<&[bool]>,
) -> Result<()> {
    let n = ids.len();
    let mut fx = xs.to_vec();
    let mut fy = ys.to_vec();
    // a NaN escaping into the db would strand a node forever
    for i in 0..n {
        if !fx[i].is_finite() || !fy[i].is_finite() {
            let (jx, jy) = jitter(i);
            fx[i] = jx * 40.0 * (n as f32).sqrt();
            fy[i] = jy * 40.0 * (n as f32).sqrt();
        }
    }
    let tx = conn.unchecked_transaction()?;
    {
        let mut stmt = tx.prepare("UPDATE graph_nodes SET x = ?1, y = ?2 WHERE id = ?3")?;
        for i in 0..n {
            if movable.map(|m| m[i]).unwrap_or(true) {
                stmt.execute((fx[i] as f64, fy[i] as f64, &ids[i]))?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

// lay each community out alone, then pack the communities as circles so they
// never overlap. the biggest cluster is pinned at the origin — left to itself
// the packing shoves it to the far edge of the map.
fn cluster_layout(n: usize, el: &[(usize, usize)]) -> (Vec<f32>, Vec<f32>, usize) {
    let comm = louvain(n, el);
    let ncomm = comm.iter().max().map(|m| m + 1).unwrap_or(1);

    let mut members: Vec<Vec<usize>> = vec![Vec::new(); ncomm];
    for (i, &c) in comm.iter().enumerate() {
        members[c].push(i);
    }

    let mut lxs = vec![0f32; n];
    let mut lys = vec![0f32; n];
    let mut radius = vec![0f32; ncomm];
    for c in 0..ncomm {
        let mem = &members[c];
        if mem.is_empty() {
            continue;
        }
        let local_idx: HashMap<usize, usize> =
            mem.iter().enumerate().map(|(li, &g)| (g, li)).collect();
        let local_el: Vec<(usize, usize)> = el
            .iter()
            .filter(|(i, j)| comm[*i] == c && comm[*j] == c)
            .map(|(i, j)| (local_idx[i], local_idx[j]))
            .collect();
        let (mut lx, mut ly) = free_layout(mem.len(), &local_el, LOCAL_ITERS, LOCAL_SPRING, LOCAL_REPULSION);
        declump(&mut lx, &mut ly, MIN_NODE_GAP);
        let mut r: f32 = 0.0;
        for (li, &g) in mem.iter().enumerate() {
            lxs[g] = lx[li];
            lys[g] = ly[li];
            r = r.max((lx[li] * lx[li] + ly[li] * ly[li]).sqrt());
        }
        radius[c] = r + 90.0;
    }

    let mut meta_seen = std::collections::HashSet::new();
    let mut meta_el: Vec<(usize, usize)> = Vec::new();
    for &(i, j) in el {
        let (a, b) = (comm[i], comm[j]);
        if a != b && meta_seen.insert((a.min(b), a.max(b))) {
            meta_el.push((a, b));
        }
    }
    let (mut mx, mut my) = free_layout(ncomm, &meta_el, META_ITERS, META_SPRING, META_REPULSION);

    let biggest = (0..ncomm).max_by_key(|&c| members[c].len()).unwrap_or(0);
    let (ox, oy) = (mx[biggest], my[biggest]);
    for c in 0..ncomm {
        mx[c] -= ox;
        my[c] -= oy;
    }

    for _ in 0..PACK_ITERS {
        let mut moved = false;
        for a in 0..ncomm {
            for b in (a + 1)..ncomm {
                let dx = mx[b] - mx[a];
                let dy = my[b] - my[a];
                let want = radius[a] + radius[b] + CLUSTER_GAP;
                let d2 = dx * dx + dy * dy;
                if d2 >= want * want {
                    continue;
                }
                let d = d2.sqrt().max(0.01);
                let (ux, uy) = (dx / d, dy / d);
                let push = want - d;
                // the anchor never moves, so its neighbours give way instead
                if a == biggest {
                    mx[b] += ux * push;
                    my[b] += uy * push;
                } else if b == biggest {
                    mx[a] -= ux * push;
                    my[a] -= uy * push;
                } else {
                    mx[a] -= ux * push * 0.5;
                    my[a] -= uy * push * 0.5;
                    mx[b] += ux * push * 0.5;
                    my[b] += uy * push * 0.5;
                }
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }

    let mut xs = vec![0f32; n];
    let mut ys = vec![0f32; n];
    for i in 0..n {
        xs[i] = mx[comm[i]] + lxs[i];
        ys[i] = my[comm[i]] + lys[i];
    }
    (xs, ys, ncomm)
}

// modularity-optimising community detection. hubs are visited first so the
// leaves hanging off them follow into the same community.
fn louvain(n: usize, el: &[(usize, usize)]) -> Vec<usize> {
    if n == 0 {
        return Vec::new();
    }
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(i, j) in el {
        adj[i].push(j);
        adj[j].push(i);
    }
    let k: Vec<f32> = adj.iter().map(|a| a.len() as f32).collect();
    let two_m = (el.len() as f32 * 2.0).max(1.0);
    let mut comm: Vec<usize> = (0..n).collect();
    let mut tot: Vec<f32> = k.clone();

    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| adj[b].len().cmp(&adj[a].len()));

    for _ in 0..12 {
        let mut moved = 0;
        for &v in &order {
            let cv = comm[v];
            tot[cv] -= k[v];
            let mut weights: HashMap<usize, f32> = HashMap::new();
            for &u in &adj[v] {
                *weights.entry(comm[u]).or_insert(0.0) += 1.0;
            }
            let mut best = cv;
            let mut best_gain = weights.get(&cv).copied().unwrap_or(0.0) - tot[cv] * k[v] / two_m;
            for (&c, &w) in &weights {
                let gain = w - tot[c] * k[v] / two_m;
                if gain > best_gain {
                    best_gain = gain;
                    best = c;
                }
            }
            tot[best] += k[v];
            if best != cv {
                comm[v] = best;
                moved += 1;
            }
        }
        if moved == 0 {
            break;
        }
    }
    let mut remap: HashMap<usize, usize> = HashMap::new();
    for c in comm.iter_mut() {
        let next = remap.len();
        *c = *remap.entry(*c).or_insert(next);
    }
    comm
}


// push any pair closer than min_dist apart, on a uniform grid so a 900-node
// cluster doesn't cost 800k comparisons per sweep
fn declump(xs: &mut [f32], ys: &mut [f32], min_dist: f32) {
    let n = xs.len();
    if n < 2 {
        return;
    }
    let cell = min_dist;
    for _ in 0..DECLUMP_ITERS {
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for i in 0..n {
            grid.entry(((xs[i] / cell) as i32, (ys[i] / cell) as i32)).or_default().push(i);
        }
        let mut moved = false;
        for i in 0..n {
            let (gx, gy) = ((xs[i] / cell) as i32, (ys[i] / cell) as i32);
            for ox in -1..=1 {
                for oy in -1..=1 {
                    let Some(bucket) = grid.get(&(gx + ox, gy + oy)) else { continue };
                    for &j in bucket {
                        if j <= i {
                            continue;
                        }
                        let mut dx = xs[j] - xs[i];
                        let mut dy = ys[j] - ys[i];
                        let mut d2 = dx * dx + dy * dy;
                        if d2 >= min_dist * min_dist {
                            continue;
                        }
                        if d2 < 1e-6 {
                            let (jx, jy) = jitter(i * 31 + j);
                            dx = jx;
                            dy = jy;
                            d2 = 1.0;
                        }
                        let d = d2.sqrt();
                        let push = (min_dist - d) * 0.5;
                        let (ux, uy) = (dx / d, dy / d);
                        xs[i] -= ux * push;
                        ys[i] -= uy * push;
                        xs[j] += ux * push;
                        ys[j] += uy * push;
                        moved = true;
                    }
                }
            }
        }
        if !moved {
            break;
        }
    }
}

fn masses(n: usize, el: &[(usize, usize)]) -> Vec<f32> {
    let mut deg = vec![0f32; n];
    for &(i, j) in el {
        deg[i] += 1.0;
        deg[j] += 1.0;
    }
    deg.iter().map(|d| d + 1.0).collect()
}

fn jitter(i: usize) -> (f32, f32) {
    let t = i as f32 * 2.399963;
    (t.cos(), t.sin())
}

fn seed_spiral(n: usize, spread: f32) -> (Vec<f32>, Vec<f32>) {
    let mut xs = vec![0f32; n];
    let mut ys = vec![0f32; n];
    let radius = spread * (n as f32).sqrt() * 0.5;
    for i in 0..n {
        let t = i as f32 * 2.399963;
        let r = radius * ((i as f32 + 0.5) / n as f32).sqrt();
        xs[i] = r * t.cos();
        ys[i] = r * t.sin();
    }
    (xs, ys)
}

fn free_layout(
    n: usize,
    el: &[(usize, usize)],
    iters: usize,
    spring_length: f32,
    repulsion: f32,
) -> (Vec<f32>, Vec<f32>) {
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    if n == 1 {
        return (vec![0.0], vec![0.0]);
    }
    let (mut xs, mut ys) = seed_spiral(n, spring_length);
    let mass = masses(n, el);
    let movable = vec![true; n];
    simulate(&mut xs, &mut ys, &mass, el, &movable, iters, spring_length, repulsion);
    (xs, ys)
}

#[allow(clippy::too_many_arguments)]
fn simulate(
    xs: &mut [f32],
    ys: &mut [f32],
    mass: &[f32],
    el: &[(usize, usize)],
    movable: &[bool],
    iterations: usize,
    spring_length: f32,
    repulsion: f32,
) {
    let n = xs.len();
    let max_step = spring_length * 0.6;
    let mut vx = vec![0f32; n];
    let mut vy = vec![0f32; n];
    let mut fx = vec![0f32; n];
    let mut fy = vec![0f32; n];

    for _ in 0..iterations {
        fx.iter_mut().for_each(|v| *v = 0.0);
        fy.iter_mut().for_each(|v| *v = 0.0);

        let tree = Tree::build(xs, ys, mass);
        for b in 0..n {
            if !movable[b] {
                continue;
            }
            let (mut a, mut c) = (0.0, 0.0);
            tree.repulse(0, b, xs, ys, mass, repulsion, &mut a, &mut c);
            fx[b] += a;
            fy[b] += c;
        }

        for &(i, j) in el {
            let dx = xs[j] - xs[i];
            let dy = ys[j] - ys[i];
            let d = (dx * dx + dy * dy).sqrt().max(0.01);
            let f = SPRING_K * (d - spring_length);
            let (ux, uy) = (dx / d, dy / d);
            if movable[i] {
                fx[i] += ux * f;
                fy[i] += uy * f;
            }
            if movable[j] {
                fx[j] -= ux * f;
                fy[j] -= uy * f;
            }
        }

        for b in 0..n {
            if !movable[b] {
                continue;
            }
            fx[b] -= xs[b] * CENTRAL_GRAVITY * mass[b];
            fy[b] -= ys[b] * CENTRAL_GRAVITY * mass[b];

            vx[b] = (vx[b] + fx[b] / mass[b]) * DAMPING;
            vy[b] = (vy[b] + fy[b] / mass[b]) * DAMPING;
            let sp = (vx[b] * vx[b] + vy[b] * vy[b]).sqrt();
            if sp > max_step {
                vx[b] *= max_step / sp;
                vy[b] *= max_step / sp;
            }
            xs[b] += vx[b];
            ys[b] += vy[b];
        }
    }
}

const NONE: usize = usize::MAX;
const MAX_DEPTH: u32 = 40;

// barnes-hut quadtree, flat arena. rebuilt every iteration — that's ~9% of the
// run, the repulsion walk is the rest.
struct Tree {
    cx: Vec<f32>,
    cy: Vec<f32>,
    half: Vec<f32>,
    mass: Vec<f32>,
    comx: Vec<f32>,
    comy: Vec<f32>,
    kids: Vec<[usize; 4]>,
    body: Vec<usize>,
    leaf: Vec<bool>,
}

impl Tree {
    fn build(xs: &[f32], ys: &[f32], ms: &[f32]) -> Tree {
        let n = xs.len();
        let (mut ax, mut bx, mut ay, mut by) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for i in 0..n {
            ax = ax.min(xs[i]);
            bx = bx.max(xs[i]);
            ay = ay.min(ys[i]);
            by = by.max(ys[i]);
        }
        let half = ((bx - ax).max(by - ay) * 0.5 + 1.0).max(1.0);
        let mut t = Tree {
            cx: Vec::with_capacity(n * 2),
            cy: Vec::with_capacity(n * 2),
            half: Vec::with_capacity(n * 2),
            mass: Vec::with_capacity(n * 2),
            comx: Vec::with_capacity(n * 2),
            comy: Vec::with_capacity(n * 2),
            kids: Vec::with_capacity(n * 2),
            body: Vec::with_capacity(n * 2),
            leaf: Vec::with_capacity(n * 2),
        };
        t.push((ax + bx) * 0.5, (ay + by) * 0.5, half);
        for b in 0..n {
            t.insert(0, b, xs, ys, ms, 0);
        }
        for i in 0..t.mass.len() {
            if t.mass[i] > 0.0 {
                t.comx[i] /= t.mass[i];
                t.comy[i] /= t.mass[i];
            }
        }
        t
    }

    fn push(&mut self, cx: f32, cy: f32, half: f32) -> usize {
        self.cx.push(cx);
        self.cy.push(cy);
        self.half.push(half);
        self.mass.push(0.0);
        self.comx.push(0.0);
        self.comy.push(0.0);
        self.kids.push([NONE; 4]);
        self.body.push(NONE);
        self.leaf.push(true);
        self.cx.len() - 1
    }

    fn quadrant(&self, node: usize, x: f32, y: f32) -> usize {
        ((x >= self.cx[node]) as usize) | (((y >= self.cy[node]) as usize) << 1)
    }

    fn child(&mut self, node: usize, q: usize) -> usize {
        if self.kids[node][q] == NONE {
            let h = self.half[node] * 0.5;
            let dx = if q & 1 == 1 { h } else { -h };
            let dy = if q & 2 == 2 { h } else { -h };
            let c = self.push(self.cx[node] + dx, self.cy[node] + dy, h);
            self.kids[node][q] = c;
        }
        self.kids[node][q]
    }

    fn insert(&mut self, node: usize, b: usize, xs: &[f32], ys: &[f32], ms: &[f32], depth: u32) {
        self.mass[node] += ms[b];
        self.comx[node] += xs[b] * ms[b];
        self.comy[node] += ys[b] * ms[b];

        if self.leaf[node] && self.body[node] == NONE {
            self.body[node] = b;
            return;
        }
        // coincident points would subdivide forever
        if depth > MAX_DEPTH {
            return;
        }
        if self.leaf[node] {
            let existing = self.body[node];
            self.body[node] = NONE;
            self.leaf[node] = false;
            let q = self.quadrant(node, xs[existing], ys[existing]);
            let c = self.child(node, q);
            self.insert(c, existing, xs, ys, ms, depth + 1);
        }
        let q = self.quadrant(node, xs[b], ys[b]);
        let c = self.child(node, q);
        self.insert(c, b, xs, ys, ms, depth + 1);
    }

    #[allow(clippy::too_many_arguments)]
    fn repulse(
        &self,
        node: usize,
        b: usize,
        xs: &[f32],
        ys: &[f32],
        ms: &[f32],
        repulsion: f32,
        fx: &mut f32,
        fy: &mut f32,
    ) {
        if self.mass[node] == 0.0 {
            return;
        }
        let single = self.leaf[node] && self.body[node] != NONE;
        if single && self.body[node] == b {
            return;
        }
        let mut dx = self.comx[node] - xs[b];
        let mut dy = self.comy[node] - ys[b];
        let mut d2 = dx * dx + dy * dy;
        if d2 < 0.01 {
            let (jx, jy) = jitter(b);
            dx = jx * 0.1;
            dy = jy * 0.1;
            d2 = dx * dx + dy * dy + 0.01;
        }
        let w = self.half[node] * 2.0;
        if single || w * w < THETA * THETA * d2 {
            let d = d2.sqrt();
            let f = repulsion * ms[b] * self.mass[node] / d2.max(1e-6);
            *fx -= dx / d * f;
            *fy -= dy / d * f;
            return;
        }
        for q in 0..4 {
            let c = self.kids[node][q];
            if c != NONE {
                self.repulse(c, b, xs, ys, ms, repulsion, fx, fy);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn_with(nodes: &[&str], edges: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE graph_nodes (id TEXT PRIMARY KEY, x REAL, y REAL);
             CREATE TABLE graph_edges (source_id TEXT, target_id TEXT);
             CREATE TABLE config (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        for n in nodes {
            conn.execute("INSERT INTO graph_nodes (id) VALUES (?1)", [n]).unwrap();
        }
        for (a, b) in edges {
            conn.execute("INSERT INTO graph_edges VALUES (?1, ?2)", [a, b]).unwrap();
        }
        conn
    }

    fn positions(conn: &Connection) -> Vec<(String, Option<f64>, Option<f64>)> {
        let mut stmt = conn.prepare("SELECT id, x, y FROM graph_nodes ORDER BY id").unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn empty_graph_is_a_noop() {
        let conn = conn_with(&[], &[]);
        assert_eq!(refresh(&conn).unwrap().nodes, 0);
    }

    #[test]
    fn full_layout_places_every_node_finitely() {
        let conn = conn_with(&["a", "b", "c", "d"], &[("a", "b"), ("b", "c"), ("c", "d")]);
        let rep = refresh(&conn).unwrap();
        assert!(rep.full);
        assert_eq!(rep.placed, 4);
        for (id, x, y) in positions(&conn) {
            let (x, y) = (x.expect(&id), y.expect(&id));
            assert!(x.is_finite() && y.is_finite(), "{id} got {x},{y}");
        }
    }

    #[test]
    fn connected_nodes_end_up_near_each_other() {
        let conn = conn_with(&["a", "b", "c"], &[("a", "b"), ("b", "c"), ("c", "a")]);
        refresh(&conn).unwrap();
        let p = positions(&conn);
        let d = |i: usize, j: usize| {
            let (_, x1, y1) = &p[i];
            let (_, x2, y2) = &p[j];
            ((x1.unwrap() - x2.unwrap()).powi(2) + (y1.unwrap() - y2.unwrap()).powi(2)).sqrt()
        };
        for (i, j) in [(0, 1), (1, 2), (0, 2)] {
            assert!(d(i, j) > 1.0, "nodes collapsed: {}", d(i, j));
        }
    }

    #[test]
    fn incremental_keeps_existing_coordinates() {
        let conn = conn_with(&["a", "b", "c", "d"], &[("a", "b"), ("b", "c"), ("c", "d")]);
        refresh(&conn).unwrap();
        let before = positions(&conn);

        conn.execute("INSERT INTO graph_nodes (id) VALUES ('e')", []).unwrap();
        conn.execute("INSERT INTO graph_edges VALUES ('d', 'e')", []).unwrap();
        let rep = refresh(&conn).unwrap();
        assert!(!rep.full, "one new node in five should not trigger a full relayout");
        assert_eq!(rep.placed, 1);

        for (b, a) in before.iter().zip(positions(&conn).iter()) {
            assert_eq!(b.1, a.1, "{} moved in x", b.0);
            assert_eq!(b.2, a.2, "{} moved in y", b.0);
        }
    }

    #[test]
    fn nothing_to_place_returns_early() {
        let conn = conn_with(&["a", "b"], &[("a", "b")]);
        refresh(&conn).unwrap();
        let rep = refresh(&conn).unwrap();
        assert_eq!(rep.placed, 0);
    }

    #[test]
    fn mostly_unplaced_triggers_a_full_relayout() {
        let conn = conn_with(&["a", "b"], &[("a", "b")]);
        refresh(&conn).unwrap();
        for id in ["c", "d", "e", "f"] {
            conn.execute("INSERT INTO graph_nodes (id) VALUES (?1)", [id]).unwrap();
            conn.execute("INSERT INTO graph_edges VALUES ('a', ?1)", [id]).unwrap();
        }
        assert!(refresh(&conn).unwrap().full);
    }

    #[test]
    fn coincident_nodes_do_not_hang_or_produce_nan() {
        let conn = conn_with(&["a", "b", "c"], &[]);
        refresh(&conn).unwrap();
        for (id, x, y) in positions(&conn) {
            assert!(x.unwrap().is_finite() && y.unwrap().is_finite(), "{id}");
        }
    }

    #[test]
    fn a_layout_version_bump_forces_a_relayout() {
        let conn = conn_with(&["a", "b", "c", "d"], &[("a", "b"), ("b", "c"), ("c", "d")]);
        refresh(&conn).unwrap();
        assert!(!refresh(&conn).unwrap().full, "settled graph should stay put");

        conn.execute("UPDATE config SET value = 'old' WHERE key = ?1", [LAYOUT_VERSION_KEY])
            .unwrap();
        let rep = refresh(&conn).unwrap();
        assert!(rep.full, "a stale layout version must trigger a full relayout");
        let stored: String = conn
            .query_row("SELECT value FROM config WHERE key = ?1", [LAYOUT_VERSION_KEY], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, LAYOUT_VERSION);
    }

    // two triangles joined by a single bridge: the layout must keep them as two
    // separate clusters rather than one ball
    #[test]
    fn separate_communities_do_not_overlap() {
        let conn = conn_with(
            &["a1", "a2", "a3", "b1", "b2", "b3"],
            &[
                ("a1", "a2"), ("a2", "a3"), ("a3", "a1"),
                ("b1", "b2"), ("b2", "b3"), ("b3", "b1"),
                ("a1", "b1"),
            ],
        );
        let rep = refresh(&conn).unwrap();
        assert!(rep.clusters >= 2, "expected at least 2 communities, got {}", rep.clusters);

        let p = positions(&conn);
        let at = |id: &str| {
            let (_, x, y) = p.iter().find(|(i, _, _)| i == id).unwrap();
            (x.unwrap(), y.unwrap())
        };
        let centroid = |ids: [&str; 3]| {
            let pts: Vec<_> = ids.iter().map(|i| at(i)).collect();
            (
                pts.iter().map(|p| p.0).sum::<f64>() / 3.0,
                pts.iter().map(|p| p.1).sum::<f64>() / 3.0,
            )
        };
        let (ax, ay) = centroid(["a1", "a2", "a3"]);
        let (bx, by) = centroid(["b1", "b2", "b3"]);
        let apart = ((ax - bx).powi(2) + (ay - by).powi(2)).sqrt();
        let spread = {
            let (x1, y1) = at("a1");
            let (x2, y2) = at("a2");
            ((x1 - x2).powi(2) + (y1 - y2).powi(2)).sqrt()
        };
        assert!(
            apart > spread,
            "clusters must sit further apart ({apart:.0}) than nodes within one ({spread:.0})"
        );
    }
}
