//! Spec 07 §6.1, spec 11 §3, spec 15 C3: the render module's mesh kernels — primitives,
//! generated meshes, triangulation and meshlets.
mod common;
use common::kernels;
use se_render::Mesh;
use se_render::geometry::{generate, outline_points, triangulate};
use se_render::mesh::{GROUP_MESHLETS, MAX_TRIANGLES, MAX_VERTICES};
use se_schema::ui::{MeshGen, Outline};
use std::collections::HashMap;

type V2 = [f32; 2];
type V3 = [f32; 3];

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross2(o: V2, a: V2, b: V2) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}
fn signed_area(p: &[V2]) -> f32 {
    let n = p.len();
    (0..n).map(|i| p[i][0] * p[(i + 1) % n][1] - p[(i + 1) % n][0] * p[i][1]).sum::<f32>() * 0.5
}

#[test]
fn meshlets_cover_every_triangle_within_limits() {
    let mut k = kernels().lock().unwrap();
    let meshes = [
        Mesh::cube(&mut k).unwrap(),
        Mesh::sphere(&mut k, 24, 16).unwrap(),
        Mesh::plane(&mut k, 8).unwrap(),
        Mesh::plane(&mut k, 60).unwrap(),
        Mesh::capsule(&mut k, 0.25, 0.5, 16, 12).unwrap(),
    ];
    for m in &meshes {
        let ml = m.meshlets(&mut k).unwrap();
        assert_eq!(ml.groups.iter().map(|g| g.count).sum::<u32>() as usize, ml.meshlets.len());
        assert!(ml.groups.iter().all(|g| g.count as usize <= GROUP_MESHLETS));
        let mut rebuilt = Vec::new();
        for x in &ml.meshlets {
            assert!(x.vertex_count as usize <= MAX_VERTICES && x.triangle_count as usize <= MAX_TRIANGLES);
            for t in &ml.triangles[x.triangle_offset as usize..][..x.triangle_count as usize] {
                for c in 0..3 {
                    let l = (t >> (8 * c)) & 0xFF;
                    assert!(l < x.vertex_count);
                    rebuilt.push(ml.vertices[(x.vertex_offset + l) as usize]);
                }
            }
            // the sphere holds every vertex
            for &v in &ml.vertices[x.vertex_offset as usize..][..x.vertex_count as usize] {
                let p = m.vertices[v as usize].pos;
                let d = sub(p, [x.sphere[0], x.sphere[1], x.sphere[2]]);
                assert!(dot(d, d).sqrt() <= x.sphere[3] * 1.0001 + 1e-6);
            }
        }
        assert_eq!(rebuilt, m.indices);
        // the same mesh again: the same meshlets (no state across calls)
        assert_eq!(m.meshlets(&mut k).unwrap(), ml);
    }
}

#[test]
fn faces_point_outwards() {
    let mut k = kernels().lock().unwrap();
    for m in [Mesh::cube(&mut k).unwrap(), Mesh::sphere(&mut k, 12, 8).unwrap()] {
        for t in m.indices.as_chunks::<3>().0 {
            let p = |i: u32| m.vertices[i as usize].pos;
            let g = cross(sub(p(t[1]), p(t[0])), sub(p(t[2]), p(t[0])));
            let c = [
                (p(t[0])[0] + p(t[1])[0] + p(t[2])[0]) / 3.0,
                (p(t[0])[1] + p(t[1])[1] + p(t[2])[1]) / 3.0,
                (p(t[0])[2] + p(t[1])[2] + p(t[2])[2]) / 3.0,
            ];
            assert!(dot(g, c) > 0.0);
        }
    }
}

#[test]
fn triangulates_with_holes() {
    let mut k = kernels().lock().unwrap();
    let outer = vec![[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
    let hole = vec![[1.0, 1.0], [1.0, 3.0], [3.0, 3.0], [3.0, 1.0]];
    let (pts, tris) = triangulate(&mut k, &[outer, hole]).unwrap();
    let area: f32 = tris.iter().map(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) * 0.5).sum();
    assert!((area - 12.0).abs() < 1e-4, "area {area}");
    assert!(tris.iter().all(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) > 0.0));
    // a concave star
    let star = outline_points(&mut k, &Outline::Star { points: 5, outer: 1.0, inner: 0.4, twist: 0.0 }).unwrap();
    assert_eq!(star.len(), 10);
    let (pts, tris) = triangulate(&mut k, std::slice::from_ref(&star)).unwrap();
    let area: f32 = tris.iter().map(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) * 0.5).sum();
    assert!((area - signed_area(&star).abs()).abs() < 1e-4);
    // a frame of three nested levels (outline, hole, island) and a separate triangle, both windings
    let polys = vec![
        vec![[0.0, 0.0], [10.0, 0.0], [10.0, 6.0], [0.0, 6.0]],
        vec![[1.0, 1.0], [1.0, 5.0], [4.0, 5.0], [4.0, 1.0]],
        vec![[2.0, 2.0], [3.0, 2.0], [3.0, 4.0], [2.0, 4.0]],
        vec![[12.0, 0.0], [14.0, 0.0], [13.0, 2.0]],
    ];
    let (pts, tris) = triangulate(&mut k, &polys).unwrap();
    let area: f32 = tris.iter().map(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) * 0.5).sum();
    assert!((area - (60.0 - 12.0 + 2.0 + 2.0)).abs() < 1e-3, "area {area}");
}

/// Closed, consistently wound, outward: every edge shared by exactly two triangles in opposite
/// directions (positions welded), and positive signed volume.
fn check_closed(m: &Mesh) {
    let key = |p: V3| p.map(|x| (x * 1e4).round() as i64);
    let mut edges: HashMap<([i64; 3], [i64; 3]), i32> = HashMap::new();
    let mut volume = 0.0f64;
    for t in m.indices.as_chunks::<3>().0 {
        let p = [0, 1, 2].map(|k| m.vertices[t[k] as usize].pos);
        for k in 0..3 {
            let (a, b) = (key(p[k]), key(p[(k + 1) % 3]));
            if a == b {
                continue;
            }
            *edges.entry((a, b)).or_default() += 1;
        }
        volume += dot(p[0], cross(p[1], p[2])) as f64 / 6.0;
    }
    for (&(a, b), &n) in &edges {
        let back = edges.get(&(b, a)).copied().unwrap_or(0);
        assert_eq!(n, back, "edge {a:?} -> {b:?} used {n} times, back {back} times");
    }
    assert!(volume > 0.0, "outward winding (volume {volume})");
    // vertex normals agree with their triangles
    for t in m.indices.as_chunks::<3>().0 {
        let p = [0, 1, 2].map(|k| m.vertices[t[k] as usize].pos);
        let g = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        if dot(g, g) < 1e-12 {
            continue;
        }
        let n = m.vertices[t[0] as usize].normal;
        assert!(dot(g, n) > 0.0, "triangle against its normal");
    }
}

#[test]
fn generators_are_closed() {
    let mut k = kernels().lock().unwrap();
    let gens = [
        MeshGen::Box { size: (1.0, 2.0, 3.0) },
        MeshGen::RoundedBox { size: (2.0, 1.0, 1.5), radius: 0.2, segments: 3 },
        MeshGen::Sphere { radius: 0.5, segments: 16, rings: None, lods: 2 },
        MeshGen::Capsule { radius: 0.3, height: 1.0, segments: 10 },
        MeshGen::Extrude {
            points: Some(vec![(0.0, 0.95), (0.7, -0.7), (0.0, -0.3), (-0.7, -0.7)]),
            shape: None,
            holes: vec![],
            height: 0.35,
            flat: true,
        },
        MeshGen::Extrude {
            points: None,
            shape: Some(Outline::RoundedRect { size: (2.0, 1.0), radius: 0.2, segments: 3 }),
            holes: vec![Outline::Circle { radius: 0.3, segments: 12 }],
            height: 0.5,
            flat: false,
        },
        MeshGen::Extrude {
            points: None,
            shape: Some(Outline::Star { points: 4, outer: 0.95, inner: 0.25, twist: 0.6 }),
            holes: vec![],
            height: 0.3,
            flat: true,
        },
        MeshGen::Lathe { profile: vec![(0.0, 0.0), (0.4, 0.0), (0.3, 2.0), (0.0, 2.2)], segments: 16 },
        MeshGen::Ribbon { points: vec![(0.0, 0.0), (1.0, 0.5), (2.0, 0.0)], width: 0.2, height: 0.1, closed: false },
        MeshGen::Ribbon { points: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)], width: 0.2, height: 0.1, closed: true },
    ];
    for g in &gens {
        let m = generate(&mut k, g, None).unwrap();
        assert!(!m.indices.is_empty(), "{g:?}");
        check_closed(&m);
        for l in &m.lods {
            check_closed(l);
        }
    }
    // the rounded box keeps its extents
    let m = generate(&mut k, &gens[1], None).unwrap();
    let max_x = m.vertices.iter().map(|v| v.pos[0]).fold(f32::MIN, f32::max);
    assert!((max_x - 1.0).abs() < 1e-5);
    // the sphere's coarser level
    let s = generate(&mut k, &gens[2], None).unwrap();
    assert_eq!(s.lods.len(), 1);
    assert!(s.lods[0].vertices.len() < s.vertices.len());
}
