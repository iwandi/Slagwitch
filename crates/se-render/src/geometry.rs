//! Generated meshes (spec 11 §3): the generators of `meshes/*.ron` (boxes, rounded boxes,
//! spheres, capsules, planes, extruded outlines with holes, lathes, ribbons, 3D text), polygon
//! triangulation with holes, and storing them as named mesh assets that templates use
//! (`"asset:mesh.<name>"`). Meshes can be regenerated while running. Load-time work: allocates.
use crate::assets::{NONE, mesh_record, store_mesh};
use crate::mesh::{Mesh, Vertex};
use se_schema::ui::{MeshGen, Outline, TextAlign};

type V2 = [f32; 2];
type V3 = [f32; 3];

/// Closed polylines of a line of text (em units, y up, the pen starting at 0) and its advance.
pub type TextOutline = (Vec<Vec<[f32; 2]>>, f32);

/// Glyph outlines for `Text3D`: `text` in font `font`, curves flattened to `tolerance` em.
pub trait OutlineSource {
    fn text_outline(&self, font: &str, text: &str, tolerance: f32) -> Result<TextOutline, String>;
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt().max(1e-20);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// Signed area of a polygon (positive: counter-clockwise).
pub fn signed_area(p: &[V2]) -> f32 {
    let n = p.len();
    (0..n).map(|i| p[i][0] * p[(i + 1) % n][1] - p[(i + 1) % n][0] * p[i][1]).sum::<f32>() * 0.5
}

fn point_in_polygon(pt: V2, poly: &[V2]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > pt[1]) != (b[1] > pt[1]) && pt[0] < (b[0] - a[0]) * (pt[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn cross2(o: V2, a: V2, b: V2) -> f32 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn in_triangle(p: V2, a: V2, b: V2, c: V2) -> bool {
    cross2(a, b, p) >= 0.0 && cross2(b, c, p) >= 0.0 && cross2(c, a, p) >= 0.0
}

/// Merges hole `hole` (clockwise) into `outer` (counter-clockwise) through a bridge from the
/// hole's rightmost vertex to a visible vertex of the outer polygon (Eberly).
fn bridge(outer: &mut Vec<V2>, hole: &[V2]) {
    let m = (0..hole.len()).max_by(|&a, &b| hole[a][0].total_cmp(&hole[b][0])).unwrap();
    let mp = hole[m];
    // the nearest edge the ray from mp to +x hits
    let n = outer.len();
    let mut best: Option<(f32, usize)> = None;
    for i in 0..n {
        let (a, b) = (outer[i], outer[(i + 1) % n]);
        if (a[1] > mp[1]) != (b[1] > mp[1]) || a[1] == mp[1] || b[1] == mp[1] {
            if a[1] == b[1] {
                continue;
            }
            let t = (mp[1] - a[1]) / (b[1] - a[1]);
            if !(0.0..=1.0).contains(&t) {
                continue;
            }
            let x = a[0] + t * (b[0] - a[0]);
            if x >= mp[0] && best.is_none_or(|(bx, _)| x < bx) {
                best = Some((x, i));
            }
        }
    }
    let p = match best {
        Some((x, i)) => {
            let (a, b) = (i, (i + 1) % n);
            let ip = [x, mp[1]];
            let mut p = if outer[a][0] > outer[b][0] { a } else { b };
            // a reflex vertex inside the triangle (mp, ip, p) blocks the view: take the one
            // closest in angle to the ray
            let (t0, t1, t2) = if cross2(mp, ip, outer[p]) >= 0.0 { (mp, ip, outer[p]) } else { (mp, outer[p], ip) };
            let mut best_angle = f32::MAX;
            for k in 0..n {
                if k == p {
                    continue;
                }
                let q = outer[k];
                let (prev, next) = (outer[(k + n - 1) % n], outer[(k + 1) % n]);
                let reflex = cross2(prev, q, next) <= 0.0;
                if reflex && in_triangle(q, t0, t1, t2) {
                    let ang = (q[1] - mp[1]).abs().atan2(q[0] - mp[0]);
                    if ang < best_angle {
                        best_angle = ang;
                        p = k;
                    }
                }
            }
            p
        }
        // no edge to the right (degenerate input): the nearest vertex
        None => (0..n)
            .min_by(|&a, &b| {
                let d = |v: V2| (v[0] - mp[0]).powi(2) + (v[1] - mp[1]).powi(2);
                d(outer[a]).total_cmp(&d(outer[b]))
            })
            .unwrap(),
    };
    let mut merged = Vec::with_capacity(n + hole.len() + 2);
    merged.extend_from_slice(&outer[..=p]);
    merged.extend((0..=hole.len()).map(|k| hole[(m + k) % hole.len()]));
    merged.extend_from_slice(&outer[p..]);
    *outer = merged;
}

/// Ear clipping of a simple counter-clockwise polygon (bridged holes allowed).
fn ear_clip(poly: &[V2]) -> Vec<[u32; 3]> {
    let mut idx: Vec<u32> = (0..poly.len() as u32).collect();
    let mut tris = Vec::new();
    let mut guard = 0;
    while idx.len() > 3 && guard < 4 * poly.len() * poly.len() + 16 {
        guard += 1;
        let n = idx.len();
        let mut clipped = false;
        for i in 0..n {
            let (ia, ib, ic) = (idx[(i + n - 1) % n], idx[i], idx[(i + 1) % n]);
            let (a, b, c) = (poly[ia as usize], poly[ib as usize], poly[ic as usize]);
            if cross2(a, b, c) <= 1e-12 {
                continue;
            }
            let blocked = idx.iter().any(|&k| {
                let q = poly[k as usize];
                k != ia && k != ib && k != ic && q != a && q != b && q != c && in_triangle(q, a, b, c)
            });
            if !blocked {
                tris.push([ia, ib, ic]);
                idx.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            // degenerate remainder (collinear or self-touching): drop the flattest vertex
            let n = idx.len();
            let k = (0..n)
                .min_by(|&i, &j| {
                    let ar = |i: usize| {
                        cross2(poly[idx[(i + n - 1) % n] as usize], poly[idx[i] as usize], poly[idx[(i + 1) % n] as usize]).abs()
                    };
                    ar(i).total_cmp(&ar(j))
                })
                .unwrap();
            idx.remove(k);
        }
    }
    if idx.len() == 3 && cross2(poly[idx[0] as usize], poly[idx[1] as usize], poly[idx[2] as usize]) > 0.0 {
        tris.push([idx[0], idx[1], idx[2]]);
    }
    tris
}

/// Triangulates closed polygons: outlines and holes by nesting (even depth: outline, odd: hole),
/// whatever their winding. Returns the points and counter-clockwise triangles over them.
pub fn triangulate(polys: &[Vec<V2>]) -> (Vec<V2>, Vec<[u32; 3]>) {
    let polys: Vec<&Vec<V2>> = polys.iter().filter(|p| p.len() >= 3 && signed_area(p).abs() > 1e-12).collect();
    let depth: Vec<usize> = polys
        .iter()
        .enumerate()
        .map(|(i, p)| polys.iter().enumerate().filter(|&(j, q)| j != i && point_in_polygon(p[0], q)).count())
        .collect();
    let (mut points, mut tris) = (Vec::new(), Vec::new());
    for (i, p) in polys.iter().enumerate() {
        if depth[i] % 2 == 1 {
            continue;
        }
        let mut outer: Vec<V2> = p.to_vec();
        if signed_area(&outer) < 0.0 {
            outer.reverse();
        }
        // holes directly inside this outline, rightmost first
        let mut holes: Vec<Vec<V2>> = polys
            .iter()
            .enumerate()
            .filter(|&(j, h)| depth[j] == depth[i] + 1 && point_in_polygon(h[0], p))
            .map(|(_, h)| {
                let mut h = h.to_vec();
                if signed_area(&h) > 0.0 {
                    h.reverse();
                }
                h
            })
            .collect();
        holes.sort_by(|a, b| {
            let mx = |h: &Vec<V2>| h.iter().map(|v| v[0]).fold(f32::MIN, f32::max);
            mx(b).total_cmp(&mx(a))
        });
        for h in &holes {
            bridge(&mut outer, h);
        }
        let base = points.len() as u32;
        tris.extend(ear_clip(&outer).into_iter().map(|t| t.map(|k| k + base)));
        points.extend(outer);
    }
    (points, tris)
}

/// The points of an outline (counter-clockwise, y up).
pub fn outline_points(o: &Outline) -> Vec<V2> {
    use std::f32::consts::{PI, TAU};
    match o {
        Outline::Points(p) => p.iter().map(|&(x, y)| [x, y]).collect(),
        Outline::Star { points, outer, inner, twist } => (0..2 * points)
            .map(|k| {
                let r = if k % 2 == 0 { *outer } else { *inner };
                let a = PI * k as f32 / *points as f32 + if k % 2 == 0 { 0.0 } else { *twist };
                [r * a.sin(), r * a.cos()]
            })
            .collect(),
        Outline::Polygon { sides, radius } => (0..*sides)
            .map(|k| {
                let a = TAU * k as f32 / *sides as f32;
                [radius * a.sin(), radius * a.cos()]
            })
            .collect(),
        Outline::Circle { radius, segments } => (0..*segments)
            .map(|k| {
                let a = TAU * k as f32 / *segments as f32;
                [radius * a.cos(), radius * a.sin()]
            })
            .collect(),
        Outline::RoundedRect { size, radius, segments } => {
            let (hx, hy) = (size.0 * 0.5, size.1 * 0.5);
            let r = radius.min(hx).min(hy).max(0.0);
            let mut out = Vec::new();
            for (k, (cx, cy)) in [(hx - r, hy - r), (-hx + r, hy - r), (-hx + r, -hy + r), (hx - r, -hy + r)].into_iter().enumerate() {
                for s in 0..=*segments {
                    let a = PI * 0.5 * (k as f32 + s as f32 / (*segments).max(1) as f32);
                    out.push([cx + r * a.cos(), cy + r * a.sin()]);
                }
            }
            out.dedup();
            out
        }
    }
}

/// Orients a triangle so its geometric normal points along `out`.
fn orient(m: &Mesh, t: [u32; 3], out: V3) -> [u32; 3] {
    let [a, b, c] = t.map(|i| m.vertices[i as usize].pos);
    if dot(cross(sub(b, a), sub(c, a)), out) < 0.0 { [t[0], t[2], t[1]] } else { t }
}

/// A prism over polygons (outlines and holes) in a plane: `to3` maps (u, v, w) to 3D, w the
/// height axis (faces at w = ±height/2; one face at w = 0 when height is 0). Flat or smooth side
/// normals.
fn extrude_polys(polys: &[Vec<V2>], height: f32, flat: bool, to3: impl Fn(f32, f32, f32) -> V3) -> Mesh {
    let mut m = Mesh::default();
    // outlines counter-clockwise, holes clockwise (by nesting): the material is on the left
    let polys: Vec<Vec<V2>> = polys.iter().filter(|p| p.len() >= 3 && signed_area(p).abs() > 1e-12).cloned().collect();
    let polys: Vec<Vec<V2>> = polys
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let depth = polys.iter().enumerate().filter(|&(j, q)| j != i && point_in_polygon(p[0], q)).count();
            let mut p = p.clone();
            if (signed_area(&p) > 0.0) != (depth % 2 == 0) {
                p.reverse();
            }
            p
        })
        .collect();
    let (pts, tris) = triangulate(&polys);
    let up = norm(sub(to3(0.0, 0.0, 1.0), to3(0.0, 0.0, 0.0)));
    let faces: &[(f32, f32)] = if height > 0.0 { &[(0.5, 1.0), (-0.5, -1.0)] } else { &[(0.0, 1.0)] };
    for &(w, s) in faces {
        let base = m.vertices.len() as u32;
        let n = up.map(|x| x * s);
        for p in &pts {
            m.vertices.push(Vertex::new(to3(p[0], p[1], w * height), n));
        }
        for t in &tris {
            let t = orient(&m, t.map(|k| k + base), n);
            m.indices.extend(t);
        }
    }
    if height <= 0.0 {
        return m;
    }
    let o = to3(0.0, 0.0, 0.0);
    for p in &polys {
        let n = p.len();
        // away from the material: the right of each edge (dy, -dx), mapped to 3D
        let edge_n = |i: usize| -> V3 {
            let (a, b) = (p[i], p[(i + 1) % n]);
            norm(sub(to3(b[1] - a[1], a[0] - b[0], 0.0), o))
        };
        for i in 0..n {
            let j = (i + 1) % n;
            let en = edge_n(i);
            let (ni, nj) = if flat {
                (en, en)
            } else {
                let avg = |a: V3, b: V3| norm([a[0] + b[0], a[1] + b[1], a[2] + b[2]]);
                (avg(edge_n((i + n - 1) % n), en), avg(en, edge_n(j)))
            };
            let base = m.vertices.len() as u32;
            for (k, w) in [(i, 0.5), (j, 0.5), (j, -0.5), (i, -0.5)] {
                let nn = if k == i { ni } else { nj };
                m.vertices.push(Vertex::new(to3(p[k][0], p[k][1], w * height), nn));
            }
            for t in [[base, base + 1, base + 2], [base, base + 2, base + 3]] {
                let t = orient(&m, t, en);
                m.indices.extend(t);
            }
        }
    }
    m
}

/// A box of `half` extents with edges rounded by `r` (`segments` per quarter).
fn rounded_box(half: V3, r: f32, segments: u32) -> Mesh {
    let r = r.min(half[0]).min(half[1]).min(half[2]).max(0.0);
    let s = segments.max(1);
    // grid positions along one axis: the rounded band at each end, one span between
    let axis = |h: f32| -> Vec<f32> {
        let mut v: Vec<f32> = (0..=s).map(|k| -h + r * k as f32 / s as f32).collect();
        v.extend((0..=s).map(|k| h - r + r * k as f32 / s as f32));
        v.dedup_by(|a, b| (*a - *b).abs() < 1e-7);
        v
    };
    let mut m = Mesh::default();
    // faces: normal axis, sign, the two in-plane axes
    for (ax, sign) in [(0usize, 1.0f32), (0, -1.0), (1, 1.0), (1, -1.0), (2, 1.0), (2, -1.0)] {
        let (u, v) = ((ax + 1) % 3, (ax + 2) % 3);
        let (us, vs) = (axis(half[u]), axis(half[v]));
        let base = m.vertices.len() as u32;
        for &b in &vs {
            for &a in &us {
                let mut p = [0.0; 3];
                p[ax] = sign * half[ax];
                p[u] = a;
                p[v] = b;
                let inner = [0, 1, 2].map(|k| p[k].clamp(-(half[k] - r), half[k] - r));
                let d = sub(p, inner);
                let n = if dot(d, d) > 1e-12 {
                    norm(d)
                } else {
                    let mut n = [0.0; 3];
                    n[ax] = sign;
                    n
                };
                let pos = if r > 0.0 { [inner[0] + n[0] * r, inner[1] + n[1] * r, inner[2] + n[2] * r] } else { p };
                m.vertices.push(Vertex::new(pos, n));
            }
        }
        let w = us.len() as u32;
        let mut face_n = [0.0; 3];
        face_n[ax] = sign;
        for j in 0..vs.len() as u32 - 1 {
            for i in 0..w - 1 {
                let (a, b, c, d) = (base + j * w + i, base + j * w + i + 1, base + (j + 1) * w + i + 1, base + (j + 1) * w + i);
                for t in [[a, b, c], [a, c, d]] {
                    let t = orient(&m, t, face_n);
                    m.indices.extend(t);
                }
            }
        }
    }
    m
}

fn scaled(mut m: Mesh, s: V3) -> Mesh {
    for v in &mut m.vertices {
        v.pos = [v.pos[0] * s[0], v.pos[1] * s[1], v.pos[2] * s[2]];
        v.normal = norm([v.normal[0] / s[0], v.normal[1] / s[1], v.normal[2] / s[2]]);
    }
    m.lods = m.lods.into_iter().map(|l| scaled(l, s)).collect();
    m
}

/// A profile (radius, height) revolved about Y: faceted along the profile, smooth around.
fn lathe(profile: &[V2], segments: u32) -> Mesh {
    let mut m = Mesh::default();
    let seg = segments.max(3);
    for w in profile.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (dr, dy) = (b[0] - a[0], b[1] - a[1]);
        if dr.abs() + dy.abs() < 1e-9 {
            continue;
        }
        // the outward normal in the profile plane (dy, -dr), when the profile runs upward
        let base = m.vertices.len() as u32;
        for s in 0..=seg {
            let ang = std::f32::consts::TAU * s as f32 / seg as f32;
            let (c, sn) = (ang.cos(), ang.sin());
            let n = norm([dy * c, -dr, dy * sn]);
            m.vertices.push(Vertex::new([a[0] * c, a[1], a[0] * sn], n));
            m.vertices.push(Vertex::new([b[0] * c, b[1], b[0] * sn], n));
        }
        for s in 0..seg {
            let (a0, b0, a1, b1) = (base + 2 * s, base + 2 * s + 1, base + 2 * s + 2, base + 2 * s + 3);
            let n = m.vertices[a0 as usize].normal;
            for t in [[a0, a1, b1], [a0, b1, b0]] {
                let [p, q, r] = t.map(|i| m.vertices[i as usize].pos);
                if dot(cross(sub(q, p), sub(r, p)), cross(sub(q, p), sub(r, p))) < 1e-14 {
                    continue; // collapsed at the axis
                }
                let t = orient(&m, t, n);
                m.indices.extend(t);
            }
        }
    }
    m
}

/// The outline of a strip of `width` along a polyline (mitered), as polygons for extrusion.
fn ribbon(points: &[V2], width: f32, closed: bool) -> Vec<Vec<V2>> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }
    let h = width * 0.5;
    let dir = |a: V2, b: V2| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let l = (dx * dx + dy * dy).sqrt().max(1e-12);
        [dx / l, dy / l]
    };
    let offset = |i: usize| -> V2 {
        let prev = if i > 0 {
            Some(dir(points[i - 1], points[i]))
        } else if closed {
            Some(dir(points[n - 1], points[0]))
        } else {
            None
        };
        let next = if i + 1 < n {
            Some(dir(points[i], points[i + 1]))
        } else if closed {
            Some(dir(points[n - 1], points[0]))
        } else {
            None
        };
        let t = match (prev, next) {
            (Some(a), Some(b)) => {
                let s = [a[0] + b[0], a[1] + b[1]];
                let l = (s[0] * s[0] + s[1] * s[1]).sqrt();
                if l < 1e-6 { a } else { [s[0] / l, s[1] / l] }
            }
            (Some(a), None) | (None, Some(a)) => a,
            _ => [1.0, 0.0],
        };
        // the miter: the left normal, lengthened so the strip keeps its width
        let nrm = [-t[1], t[0]];
        let k = match (prev, next) {
            (Some(a), Some(_)) => (nrm[0] * -a[1] + nrm[1] * a[0]).abs().max(0.25),
            _ => 1.0,
        };
        [nrm[0] * h / k, nrm[1] * h / k]
    };
    let left: Vec<V2> = (0..n).map(|i| [points[i][0] + offset(i)[0], points[i][1] + offset(i)[1]]).collect();
    let right: Vec<V2> = (0..n).map(|i| [points[i][0] - offset(i)[0], points[i][1] - offset(i)[1]]).collect();
    if closed {
        vec![left, right]
    } else {
        let mut poly = right;
        poly.extend(left.into_iter().rev());
        vec![poly]
    }
}

/// Generates one mesh; `outlines` supplies glyph outlines for `Text3D`.
pub fn generate(g: &MeshGen, outlines: Option<&dyn OutlineSource>) -> Result<Mesh, String> {
    // outline (u, v) with v = +Z, height along Y
    let xz = |u: f32, v: f32, w: f32| [u, w, v];
    Ok(match g {
        MeshGen::Box { size } => scaled(Mesh::cube(), [size.0, size.1, size.2]),
        MeshGen::RoundedBox { size, radius, segments } => rounded_box([size.0 * 0.5, size.1 * 0.5, size.2 * 0.5], *radius, *segments),
        MeshGen::Sphere { radius, segments, rings, lods } => {
            let s = (*segments).max(6);
            let r = rings.unwrap_or(s / 2).max(4);
            scaled(Mesh::sphere_lods(s, r, (*lods).max(1)), [*radius; 3])
        }
        MeshGen::Capsule { radius, height, segments } => {
            let s = (*segments).max(6);
            Mesh::capsule(*radius, height * 0.5, s, (s / 2).max(4).next_multiple_of(2))
        }
        MeshGen::Plane { size } => scaled(Mesh::plane(1), [size.0, 1.0, size.1]),
        MeshGen::Extrude { points, shape, holes, height, flat } => {
            let outer = match (points, shape) {
                (Some(p), None) => p.iter().map(|&(x, y)| [x, y]).collect(),
                (None, Some(s)) => outline_points(s),
                _ => return Err("Extrude needs either points or shape".into()),
            };
            let mut polys = vec![outer];
            polys.extend(holes.iter().map(outline_points));
            extrude_polys(&polys, *height, *flat, xz)
        }
        MeshGen::Lathe { profile, segments } => lathe(&profile.iter().map(|&(r, y)| [r, y]).collect::<Vec<_>>(), *segments),
        MeshGen::Ribbon { points, width, height, closed } => {
            let polys = ribbon(&points.iter().map(|&(x, y)| [x, y]).collect::<Vec<_>>(), *width, *closed);
            extrude_polys(&polys, *height, true, xz)
        }
        MeshGen::Text3D { font, text, size, depth, align } => {
            let src = outlines.ok_or("Text3D needs fonts (se_ui::Ui as the outline source)")?;
            let (polys, advance) = src.text_outline(font, text, 0.01)?;
            let shift = match align {
                TextAlign::Left => 0.0,
                TextAlign::Center => -0.5 * advance,
                TextAlign::Right => -advance,
            };
            let polys: Vec<Vec<V2>> =
                polys.into_iter().map(|p| p.into_iter().map(|v| [(v[0] + shift) * size, v[1] * size]).collect()).collect();
            // standing in the XY plane, depth along Z (front face toward +Z)
            extrude_polys(&polys, *depth, true, |u, v, w| [u, v, w])
        }
    })
}

/// Generates and stores meshes as `mesh.<name>` assets; returns (asset name, mesh id) pairs for
/// `se_game::Game::name_asset`.
pub fn build_meshes(
    f: &mut se_fabric::Fabric,
    meshes: &[(String, MeshGen)],
    outlines: Option<&dyn OutlineSource>,
) -> Result<Vec<(String, u32)>, String> {
    let mut out = Vec::new();
    for (name, g) in meshes {
        let m = generate(g, outlines).map_err(|e| format!("mesh \"{name}\": {e}"))?;
        if m.indices.is_empty() {
            return Err(format!("mesh \"{name}\" has no triangles"));
        }
        out.push((format!("mesh.{name}"), store_mesh(f, &m, NONE)?));
    }
    Ok(out)
}

/// Replaces mesh `id` with a new generation (any size): instances that use it draw the new
/// mesh from the next frame. A host edit (the mirror syncs fully); the old blobs stay unused.
pub fn regenerate(rt: &mut se_exec::runtime::Runtime, id: u32, g: &MeshGen, outlines: Option<&dyn OutlineSource>) -> Result<(), String> {
    let m = generate(g, outlines)?;
    let f = rt.fabric_mut();
    let material = mesh_record(f, id).ok_or_else(|| format!("no mesh {id}"))?.material;
    crate::assets::replace_mesh(f, id, &m, material)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Closed, consistently wound, outward: every edge shared by exactly two triangles in
    /// opposite directions (positions welded), and positive signed volume.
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
    fn triangulates_with_holes() {
        let outer = vec![[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
        let hole = vec![[1.0, 1.0], [1.0, 3.0], [3.0, 3.0], [3.0, 1.0]];
        let (pts, tris) = triangulate(&[outer, hole]);
        let area: f32 = tris.iter().map(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) * 0.5).sum();
        assert!((area - 12.0).abs() < 1e-4, "area {area}");
        assert!(tris.iter().all(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) > 0.0));
        // a concave star
        let star = outline_points(&Outline::Star { points: 5, outer: 1.0, inner: 0.4, twist: 0.0 });
        let (pts, tris) = triangulate(std::slice::from_ref(&star));
        let area: f32 = tris.iter().map(|t| cross2(pts[t[0] as usize], pts[t[1] as usize], pts[t[2] as usize]) * 0.5).sum();
        assert!((area - signed_area(&star).abs()).abs() < 1e-4);
    }

    #[test]
    fn generators_are_closed() {
        let gens = [
            MeshGen::Box { size: (1.0, 2.0, 3.0) },
            MeshGen::RoundedBox { size: (2.0, 1.0, 1.5), radius: 0.2, segments: 3 },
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
            let m = generate(g, None).unwrap();
            assert!(!m.indices.is_empty(), "{g:?}");
            check_closed(&m);
        }
        // the rounded box keeps its extents
        let m = generate(&gens[1], None).unwrap();
        let max_x = m.vertices.iter().map(|v| v.pos[0]).fold(f32::MIN, f32::max);
        assert!((max_x - 1.0).abs() < 1e-5);
    }
}
