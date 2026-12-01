//! Spec 13 N0 / spec 15 C1: the navmesh build (kernel `nav_build`) and host path queries (kernel
//! `nav_find_path`) against grid oracles.
mod common;
use common::{dist, locate, map, setup};
use se_nav::{NONE, NavMesh};
use se_schema::nav::MapCfg;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[test]
fn polygons_cover_the_walkable_cells() {
    let (_, _, mut k) = setup("cover");
    let m = map(&["#########", "#S..#...#", "#.#.#.#.#", "#.......#", "#,,,,,,E#", "#########"]);
    let n = NavMesh::build(&mut k, &m).unwrap();
    assert_eq!(n.header.poly_count as usize, n.polys.len());
    assert_eq!((n.header.w as usize, n.header.h as usize), (m.width(), m.height()));
    let w = m.width();
    for r in 0..m.height() {
        for x in 0..w {
            let c = n.cells[r * w + x];
            assert_eq!(c != NONE, m.cost(m.at(x, r)).is_some(), "cell {x},{r}");
            if c != NONE {
                let p = &n.polys[c as usize];
                let ctr = m.center(x, r);
                assert!(
                    ctr[0] > p.rect[0] && ctr[0] < p.rect[2] && ctr[2] > p.rect[1] && ctr[2] < p.rect[3],
                    "cell {x},{r} in {:?}",
                    p.rect
                );
                assert_eq!(Some(p.cost), m.cost(m.at(x, r)));
                let area = (p.rect[2] - p.rect[0]) * (p.rect[3] - p.rect[1]);
                assert_eq!(n.areas[c as usize], area);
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
    // the same map again: the same mesh (no state across calls)
    assert_eq!(NavMesh::build(&mut k, &m).unwrap(), n);
}

#[test]
fn too_many_polygons_is_an_error() {
    let (_, _, mut k) = setup("too_many");
    // a checkerboard: every walkable cell its own polygon
    let rows: Vec<String> = (0..70).map(|r| (0..70).map(|x| if (x + r) % 2 == 0 { '.' } else { '#' }).collect()).collect();
    let m = MapCfg { cell: 1.0, rows, legend: Default::default(), tuning: Default::default() };
    let e = NavMesh::build(&mut k, &m).unwrap_err();
    assert!(e.contains("more polygons"), "{e}");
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

/// Shortest 8-connected grid path length (no corner cutting) between two cells (test oracle).
fn grid_dijkstra(m: &MapCfg, a: (usize, usize), b: (usize, usize)) -> f32 {
    let (w, h) = (m.width(), m.height());
    let walk = |x: i64, r: i64| x >= 0 && r >= 0 && (x as usize) < w && (r as usize) < h && m.cost(m.at(x as usize, r as usize)).is_some();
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
    let (_, _, mut k) = setup("optimum");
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
    let n = NavMesh::build(&mut k, &m).unwrap();
    let free: Vec<(usize, usize)> = m.cells_of('.');
    let mut checked = 0;
    for i in 0..60 {
        let (a, b) = (free[(i * 37) % free.len()], free[(i * 101 + 7) % free.len()]);
        let grid = grid_dijkstra(&m, a, b);
        let (sa, sb) = (m.center(a.0, a.1), m.center(b.0, b.1));
        let path = n.find_path(&mut k, [sa[0], sa[2]], [sb[0], sb[2]], 0.0, &[]).unwrap();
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
    let (_, _, mut k) = setup("corner");
    let m = map(&["#######", "#S....#", "#####.#", "#####.#", "#E....#", "#######"]);
    let n = NavMesh::build(&mut k, &m).unwrap();
    let (s, g) = (m.center(1, 1), m.center(1, 4));
    let p = n.find_path(&mut k, [s[0], s[2]], [g[0], g[2]], 0.2, &[]).unwrap().unwrap();
    assert_eq!(p.len(), 3, "two inner corners and the goal: {p:?}");
    // every segment stays on walkable cells
    let mut from = [s[0], s[2]];
    for &q in &p {
        for i in 0..=20 {
            let t = i as f32 / 20.0;
            let x = [from[0] + (q[0] - from[0]) * t, from[1] + (q[1] - from[1]) * t];
            assert!(locate(&n, x).is_some(), "segment {from:?} -> {q:?} leaves the mesh at {x:?}");
        }
        from = q;
    }
    // off the mesh: no path
    assert_eq!(n.find_path(&mut k, [s[0], s[2]], [0.0, -100.0], 0.2, &[]).unwrap(), None);
}
