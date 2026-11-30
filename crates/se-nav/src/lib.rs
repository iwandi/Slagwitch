//! Slang-Eng navigation (spec 13): navmeshes built from grid maps (`maps/*.ron`), stored as
//! asset blobs of the nav module; agents plan with A* and string pulling in the nav module's
//! Slang jobs (`nav_plan`, `nav_steer`, `nav_crowd`). The Rust A* here is the reference the jobs
//! are tested against. Load-time work: allocates.
use se_fabric::Fabric;
use se_schema::nav::MapCfg;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};

/// Polygons a mesh may have (the planner's fixed arrays, nav.slang `NAV_MAX_POLYS`).
pub const MAX_POLYS: usize = 1024;
/// No polygon (a blocked cell).
pub const NONE: u32 = u32::MAX;
/// Crowd factor: a polygon's cost is multiplied by `1 + CROWD_K * load / area`.
pub const CROWD_K: f32 = 2.0;

/// The nav module directory (`Engine(modules: [...])`).
pub fn module_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("nav")
}

/// The nav module's job files (`nav_plan`, `nav_steer`, `nav_crowd`).
pub fn module_jobs() -> Vec<PathBuf> {
    vec![module_dir().join("jobs/nav.slang")]
}

type V2 = [f32; 2];

/// A convex polygon of the mesh: a rectangle of cells of one cost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Poly {
    /// x0, z0, x1, z1 (world).
    pub rect: [f32; 4],
    pub cost: f32,
    pub first: u32,
    pub count: u32,
    /// Cells x0, row0 (inclusive), x1, row1 (exclusive).
    pub cells: [usize; 4],
}

/// A link to an adjacent polygon through the shared edge `a`–`b`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Link {
    pub to: u32,
    pub a: V2,
    pub b: V2,
}

/// A navmesh: polygons, links, the polygon of every cell.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavMesh {
    pub polys: Vec<Poly>,
    pub links: Vec<Link>,
    pub cells: Vec<u32>,
    pub w: usize,
    pub h: usize,
    pub cell: f32,
    pub origin: V2,
}

fn dist(a: V2, b: V2) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}
fn mid(a: V2, b: V2) -> V2 {
    [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])]
}
/// Where to cross portal `a`–`b` coming from `from` toward `goal` (nav.slang `nav_cross`): where
/// the straight line crosses it, else the endpoint with the shorter detour.
fn cross_point(a: V2, b: V2, from: V2, goal: V2) -> V2 {
    let (d, e) = ([b[0] - a[0], b[1] - a[1]], [goal[0] - from[0], goal[1] - from[1]]);
    let den = d[0] * e[1] - d[1] * e[0];
    if den.abs() > 1e-9 {
        let w = [from[0] - a[0], from[1] - a[1]];
        let t = (w[0] * e[1] - w[1] * e[0]) / den;
        let u = (w[0] * d[1] - w[1] * d[0]) / den;
        if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
            return [a[0] + d[0] * t, a[1] + d[1] * t];
        }
    }
    if dist(from, a) + dist(a, goal) <= dist(from, b) + dist(b, goal) { a } else { b }
}

/// Twice the signed area of (a, b, c) (nav.slang `nav_tri2`).
fn tri2(a: V2, b: V2, c: V2) -> f32 {
    (c[0] - a[0]) * (b[1] - a[1]) - (b[0] - a[0]) * (c[1] - a[1])
}

#[derive(PartialEq)]
struct Open(f32, u32);
impl Eq for Open {}
impl PartialOrd for Open {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Open {
    fn cmp(&self, o: &Self) -> Ordering {
        o.0.total_cmp(&self.0).then(o.1.cmp(&self.1))
    }
}

impl NavMesh {
    /// Merges the map's walkable cells into rectangles of one cost and links adjacent ones.
    pub fn build(map: &MapCfg) -> Result<NavMesh, String> {
        let (w, h) = (map.width(), map.height());
        let cost = |x: usize, r: usize| map.cost(map.at(x, r));
        let mut cells = vec![NONE; w * h];
        let mut polys = Vec::new();
        let (ox, oz) = (-0.5 * w as f32 * map.cell, -0.5 * h as f32 * map.cell);
        for r in 0..h {
            for x in 0..w {
                let Some(c) = cost(x, r) else { continue };
                if cells[r * w + x] != NONE {
                    continue;
                }
                // grow right, then down while the whole row segment matches
                let same = |xx: usize, rr: usize, cells: &Vec<u32>| cost(xx, rr) == Some(c) && cells[rr * w + xx] == NONE;
                let mut x1 = x + 1;
                while x1 < w && same(x1, r, &cells) {
                    x1 += 1;
                }
                let mut r1 = r + 1;
                while r1 < h && (x..x1).all(|xx| same(xx, r1, &cells)) {
                    r1 += 1;
                }
                let id = polys.len() as u32;
                for rr in r..r1 {
                    for xx in x..x1 {
                        cells[rr * w + xx] = id;
                    }
                }
                let s = map.cell;
                polys.push(Poly {
                    rect: [ox + x as f32 * s, oz + r as f32 * s, ox + x1 as f32 * s, oz + r1 as f32 * s],
                    cost: c,
                    first: 0,
                    count: 0,
                    cells: [x, r, x1, r1],
                });
            }
        }
        if polys.len() > MAX_POLYS {
            return Err(format!("the navmesh has {} polygons, the planner takes at most {MAX_POLYS}", polys.len()));
        }
        // links: rectangles sharing an edge
        let mut links = Vec::new();
        for i in 0..polys.len() {
            polys[i].first = links.len() as u32;
            let [ax0, ar0, ax1, ar1] = polys[i].cells;
            for (j, q) in polys.iter().enumerate() {
                if i == j {
                    continue;
                }
                let [bx0, br0, bx1, br1] = q.cells;
                let s = map.cell;
                let (lo_r, hi_r) = (ar0.max(br0), ar1.min(br1));
                let (lo_x, hi_x) = (ax0.max(bx0), ax1.min(bx1));
                let edge = if (ax1 == bx0 || bx1 == ax0) && lo_r < hi_r {
                    let x = ox + (if ax1 == bx0 { ax1 } else { ax0 }) as f32 * s;
                    Some(([x, oz + lo_r as f32 * s], [x, oz + hi_r as f32 * s]))
                } else if (ar1 == br0 || br1 == ar0) && lo_x < hi_x {
                    let z = oz + (if ar1 == br0 { ar1 } else { ar0 }) as f32 * s;
                    Some(([ox + lo_x as f32 * s, z], [ox + hi_x as f32 * s, z]))
                } else {
                    None
                };
                if let Some((a, b)) = edge {
                    links.push(Link { to: j as u32, a, b });
                }
            }
            polys[i].count = links.len() as u32 - polys[i].first;
        }
        Ok(NavMesh { polys, links, cells, w, h, cell: map.cell, origin: [ox, oz] })
    }

    /// The polygon at world point `p` (x, z).
    pub fn locate(&self, p: V2) -> Option<u32> {
        let x = ((p[0] - self.origin[0]) / self.cell).floor();
        let r = ((p[1] - self.origin[1]) / self.cell).floor();
        if x < 0.0 || r < 0.0 || x as usize >= self.w || r as usize >= self.h {
            return None;
        }
        let c = self.cells[r as usize * self.w + x as usize];
        (c != NONE).then_some(c)
    }

    /// A* over the polygons from `start` to `goal`, then string pulling with portals shrunk by
    /// `radius`; `load(poly)` is the crowd load. The corners after `start`, ending at `goal`.
    /// The same algorithm as nav.slang `nav_plan`.
    pub fn find_path(&self, start: V2, goal: V2, radius: f32, load: &dyn Fn(u32) -> f32) -> Option<Vec<V2>> {
        let (s, g) = (self.locate(start)?, self.locate(goal)?);
        let corridor = self.astar(s, g, start, goal, load)?;
        Some(self.funnel(&corridor, start, goal, radius))
    }

    /// The polygon corridor (links taken) from `s` to `g`.
    fn astar(&self, s: u32, g: u32, start: V2, goal: V2, load: &dyn Fn(u32) -> f32) -> Option<Vec<u32>> {
        let n = self.polys.len();
        let mut cost = vec![f32::INFINITY; n];
        let mut entry = vec![[0.0f32; 2]; n];
        let mut via = vec![NONE; n];
        let mut closed = vec![false; n];
        let mut open = BinaryHeap::new();
        cost[s as usize] = 0.0;
        entry[s as usize] = start;
        open.push(Open(dist(start, goal), s));
        while let Some(Open(_, p)) = open.pop() {
            let p = p as usize;
            if closed[p] {
                continue;
            }
            closed[p] = true;
            if p == g as usize {
                break;
            }
            let poly = &self.polys[p];
            for li in poly.first..poly.first + poly.count {
                let l = &self.links[li as usize];
                let q = l.to as usize;
                if closed[q] {
                    continue;
                }
                let m = cross_point(l.a, l.b, entry[p], goal);
                let pq = &self.polys[q];
                let area = (pq.rect[2] - pq.rect[0]) * (pq.rect[3] - pq.rect[1]);
                let crowd = 1.0 + CROWD_K * load(q as u32) / area.max(1e-6);
                let c = cost[p] + dist(entry[p], m) * poly.cost * crowd;
                if c < cost[q] {
                    cost[q] = c;
                    entry[q] = m;
                    via[q] = li;
                    open.push(Open(c + dist(m, goal), q as u32));
                }
            }
        }
        if !closed[g as usize] {
            return None;
        }
        let mut out = Vec::new();
        let mut p = g as usize;
        while p != s as usize {
            let li = via[p];
            out.push(li);
            // the link's source polygon: the one whose link range holds li
            p = self.polys.iter().position(|q| (q.first..q.first + q.count).contains(&li)).unwrap();
        }
        out.reverse();
        Some(out)
    }

    /// Portal (left, right) of link `li` for travel from `from` (a point before it).
    fn portal(&self, li: u32, from: V2, radius: f32) -> (V2, V2) {
        let l = &self.links[li as usize];
        let (mut a, mut b) = (l.a, l.b);
        let len = dist(a, b);
        if len > 2.0 * radius {
            let k = radius / len;
            let d = [(b[0] - a[0]) * k, (b[1] - a[1]) * k];
            a = [a[0] + d[0], a[1] + d[1]];
            b = [b[0] - d[0], b[1] - d[1]];
        } else {
            let m = mid(a, b);
            a = m;
            b = m;
        }
        // left and right as seen from `from`
        if tri2(from, a, b) > 0.0 { (a, b) } else { (b, a) }
    }

    /// String pulling (simple stupid funnel) through the corridor's portals.
    fn funnel(&self, corridor: &[u32], start: V2, goal: V2, radius: f32) -> Vec<V2> {
        let mut portals = vec![(start, start)];
        let mut from = start;
        for &li in corridor {
            let p = self.portal(li, from, radius);
            from = mid(p.0, p.1);
            portals.push(p);
        }
        portals.push((goal, goal));
        let mut out = Vec::new();
        let (mut apex, mut left, mut right) = (start, start, start);
        let (mut li, mut ri) = (0usize, 0usize);
        let mut i = 1;
        while i < portals.len() {
            let (l, r) = portals[i];
            // tighten the right side
            if tri2(apex, right, r) <= 0.0 {
                if apex == right || tri2(apex, left, r) > 0.0 {
                    right = r;
                    ri = i;
                } else {
                    out.push(left);
                    apex = left;
                    (left, right, ri) = (apex, apex, li);
                    i = li + 1;
                    continue;
                }
            }
            // tighten the left side
            if tri2(apex, left, l) >= 0.0 {
                if apex == left || tri2(apex, right, l) < 0.0 {
                    left = l;
                    li = i;
                } else {
                    out.push(right);
                    apex = right;
                    (left, right, li) = (apex, apex, ri);
                    i = ri + 1;
                    continue;
                }
            }
            i += 1;
        }
        if out.last() != Some(&goal) {
            out.push(goal);
        }
        out
    }
}

/// `NavMesh` record (C layout, 36 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MeshRecord {
    polys: u32,
    links: u32,
    cells: u32,
    poly_count: u32,
    w: u32,
    h: u32,
    cell: f32,
    origin: [f32; 2],
}

/// `NavPoly` record (C layout, 40 bytes: the u64 is 8-aligned).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PolyRecord {
    rect: [f32; 4],
    cost: f32,
    first: u32,
    count: u32,
    pad: u32,
    crowd: u64,
}

/// `NavLink` record (C layout, 20 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LinkRecord {
    to: u32,
    a: [f32; 2],
    b: [f32; 2],
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) }
}

/// An installed navmesh: its `NavMesh` id (what `NavAgent.mesh` holds) and the instance id of
/// every polygon's crowd entity.
#[derive(Clone, Debug)]
pub struct Installed {
    pub mesh: u32,
    pub crowd: Vec<u32>,
}

/// Spawns the mesh's crowd entities (one `NavCrowd` per polygon) and stores the mesh as nav
/// module assets. Before the runtime runs (or through `Runtime::fabric_mut`).
pub fn install(f: &mut Fabric, mesh: &NavMesh) -> Result<Installed, String> {
    let s = f.schema();
    let asset = |n: &str| {
        s.find_component(n).filter(|&c| s.is_asset(c)).ok_or_else(|| format!("no asset type {n}: add the nav module (se-nav/nav)"))
    };
    let (tm, tp, tl, tc) = (asset("NavMesh")?, asset("NavPoly")?, asset("NavLink")?, asset("NavCell")?);
    for (t, size) in [(tm, size_of::<MeshRecord>()), (tp, size_of::<PolyRecord>()), (tl, size_of::<LinkRecord>()), (tc, 4)] {
        if s.c_stride(t) != size {
            return Err(format!("nav asset {} is {} bytes, se-nav expects {size}", s.component_name(t), s.c_stride(t)));
        }
    }
    let pat = s.find_pattern("nav_crowd").ok_or("no pattern nav_crowd: add the nav module")?;
    let area_f = f.field("NavCrowd.area").ok_or("no NavCrowd.area")?;
    let mut ids = Vec::new();
    f.spawn(pat, mesh.polys.len() as u32, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
    let mut polys = Vec::with_capacity(mesh.polys.len());
    for (p, &id) in mesh.polys.iter().zip(&ids) {
        let area = (p.rect[2] - p.rect[0]) * (p.rect[3] - p.rect[1]);
        f.write(id, area_f, area);
        polys.push(PolyRecord { rect: p.rect, cost: p.cost, first: p.first, count: p.count, pad: 0, crowd: f.handle(id).0 });
    }
    let links: Vec<LinkRecord> = mesh.links.iter().map(|l| LinkRecord { to: l.to, a: l.a, b: l.b }).collect();
    let add = |f: &mut Fabric, t: u32, b: &[u8]| f.add_asset(t, b).map_err(|e| format!("{e:?}"));
    let rec = MeshRecord {
        polys: add(f, tp, bytes(&polys))?,
        links: add(f, tl, bytes(&links))?,
        cells: add(f, tc, bytes(&mesh.cells))?,
        poly_count: mesh.polys.len() as u32,
        w: mesh.w as u32,
        h: mesh.h as u32,
        cell: mesh.cell,
        origin: mesh.origin,
    };
    Ok(Installed { mesh: add(f, tm, bytes(&[rec]))?, crowd: ids })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(rows: &[&str]) -> MapCfg {
        MapCfg { cell: 1.0, rows: rows.iter().map(|s| s.to_string()).collect(), legend: Default::default(), tuning: Default::default() }
    }

    #[test]
    fn polygons_cover_the_walkable_cells() {
        let m = map(&["#########", "#S..#...#", "#.#.#.#.#", "#.......#", "#,,,,,,E#", "#########"]);
        let n = NavMesh::build(&m).unwrap();
        for r in 0..m.height() {
            for x in 0..m.width() {
                let c = n.cells[r * n.w + x];
                assert_eq!(c != NONE, m.cost(m.at(x, r)).is_some(), "cell {x},{r}");
                if c != NONE {
                    let p = &n.polys[c as usize];
                    assert!(x >= p.cells[0] && x < p.cells[2] && r >= p.cells[1] && r < p.cells[3]);
                    assert_eq!(Some(p.cost), m.cost(m.at(x, r)));
                }
            }
        }
        // links are symmetric with the same portal
        for (i, p) in n.polys.iter().enumerate() {
            for l in &n.links[p.first as usize..(p.first + p.count) as usize] {
                let q = &n.polys[l.to as usize];
                let back = n.links[q.first as usize..(q.first + q.count) as usize].iter().find(|b| b.to == i as u32).expect("link back");
                assert_eq!((back.a, back.b), (l.a, l.b));
            }
        }
    }

    /// Shortest 8-connected grid path length (no corner cutting) between two cells.
    fn grid_dijkstra(m: &MapCfg, a: (usize, usize), b: (usize, usize)) -> f32 {
        let (w, h) = (m.width(), m.height());
        let walk =
            |x: i64, r: i64| x >= 0 && r >= 0 && (x as usize) < w && (r as usize) < h && m.cost(m.at(x as usize, r as usize)).is_some();
        let mut d = vec![f32::INFINITY; w * h];
        let mut open = BinaryHeap::new();
        d[a.1 * w + a.0] = 0.0;
        open.push(Open(0.0, (a.1 * w + a.0) as u32));
        while let Some(Open(c, i)) = open.pop() {
            let (x, r) = ((i as usize % w) as i64, (i as usize / w) as i64);
            if c > d[i as usize] {
                continue;
            }
            for (dx, dr) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                let (nx, nr) = (x + dx, r + dr);
                if !walk(nx, nr) || (dx != 0 && dr != 0 && (!walk(x + dx, r) || !walk(x, r + dr))) {
                    continue;
                }
                let n = nr as usize * w + nx as usize;
                let nc = c + if dx != 0 && dr != 0 { std::f32::consts::SQRT_2 } else { 1.0 };
                if nc < d[n] {
                    d[n] = nc;
                    open.push(Open(nc, n as u32));
                }
            }
        }
        d[b.1 * w + b.0]
    }

    #[test]
    fn paths_are_near_the_grid_optimum() {
        // a maze-ish map: pseudo-random walls on a uniform cost floor
        let (w, h) = (48usize, 32usize);
        let mut rows = Vec::new();
        let mut seed = 12345u32;
        for r in 0..h {
            let row: String = (0..w)
                .map(|x| {
                    seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
                    if x == 0 || r == 0 || x == w - 1 || r == h - 1 || (seed >> 16) % 100 < 22 { '#' } else { '.' }
                })
                .collect();
            rows.push(row);
        }
        let m = MapCfg { cell: 1.0, rows, legend: Default::default(), tuning: Default::default() };
        let n = NavMesh::build(&m).unwrap();
        let free: Vec<(usize, usize)> = m.cells_of('.');
        let mut checked = 0;
        for k in 0..60 {
            let (a, b) = (free[(k * 37) % free.len()], free[(k * 101 + 7) % free.len()]);
            let grid = grid_dijkstra(&m, a, b);
            let (sa, sb) = (m.center(a.0, a.1), m.center(b.0, b.1));
            let path = n.find_path([sa[0], sa[2]], [sb[0], sb[2]], 0.0, &|_| 0.0);
            assert_eq!(path.is_some(), grid.is_finite(), "reachability {a:?} -> {b:?}");
            let Some(path) = path else { continue };
            let mut len = 0.0;
            let mut from = [sa[0], sa[2]];
            for q in &path {
                len += dist(from, *q);
                from = *q;
            }
            // any-angle paths (touching wall corners at radius 0) are shorter than 8-connected
            // ones, never shorter than the straight line; A* over polygon portals is not exact:
            // allow 10 % longer than the grid
            let straight = dist([sa[0], sa[2]], [sb[0], sb[2]]);
            assert!(len <= grid * 1.10 + 1e-3 && len >= straight - 1e-3, "{a:?} -> {b:?}: navmesh {len}, grid {grid}");
            checked += 1;
        }
        assert!(checked > 30);
    }

    #[test]
    fn paths_round_the_corner() {
        let m = map(&["#######", "#S....#", "#####.#", "#####.#", "#E....#", "#######"]);
        let n = NavMesh::build(&m).unwrap();
        let (s, g) = (m.center(1, 1), m.center(1, 4));
        let p = n.find_path([s[0], s[2]], [g[0], g[2]], 0.2, &|_| 0.0).unwrap();
        assert_eq!(p.len(), 3, "two inner corners and the goal: {p:?}");
        // every segment stays on walkable cells
        let mut from = [s[0], s[2]];
        for &q in &p {
            for k in 0..=20 {
                let t = k as f32 / 20.0;
                let x = [from[0] + (q[0] - from[0]) * t, from[1] + (q[1] - from[1]) * t];
                assert!(n.locate(x).is_some(), "segment {from:?} -> {q:?} leaves the mesh at {x:?}");
            }
            from = q;
        }
    }
}
