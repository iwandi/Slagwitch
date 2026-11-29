//! Procedural meshes and meshlet building (spec 07 §6.1, §7; Q17: own greedy builder for M8a).
//! Meshlets hold ≤ 64 vertices / ≤ 124 triangles, with a bounding sphere and a normal cone in
//! the meshoptimizer convention (`cone.w` = sin of the widened half angle, 1 = no cone).

pub const MAX_VERTICES: usize = 64;
pub const MAX_TRIANGLES: usize = 124;
/// Meshlets per group: the task stage culls one group per draw (one thread per meshlet), so a
/// mesh of any size is drawn as one draw per visible group.
pub const GROUP_MESHLETS: usize = 32;

/// Vertex as stored in the fabric (`MeshVertex` asset, C layout, 48 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// xyz, w = bitangent sign (0 when the mesh has no tangents).
    pub tangent: [f32; 4],
}

impl Vertex {
    pub fn new(pos: [f32; 3], normal: [f32; 3]) -> Vertex {
        Vertex { pos, normal, ..Default::default() }
    }
}

/// Indexed triangle mesh, counter-clockwise front faces (right-handed, seen from outside).
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    /// Coarser levels of detail, finest first (selected by the GPU cull from projected size).
    pub lods: Vec<Mesh>,
}

/// GPU layout of one meshlet (matches `Meshlet` in render.slang).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Meshlet {
    pub sphere: [f32; 4],
    pub cone: [f32; 4],
    pub vertex_offset: u32,
    pub triangle_offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
}

/// A group of up to `GROUP_MESHLETS` consecutive meshlets (`MeshGroup` asset, 24 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Group {
    pub sphere: [f32; 4],
    pub first: u32,
    pub count: u32,
}

/// A mesh's meshlets: local vertex lists (indices into the mesh's vertices), packed local
/// triangles (one u32 per triangle, 3 × u8) and the groups that draw them.
#[derive(Clone, Debug, Default)]
pub struct Meshlets {
    pub meshlets: Vec<Meshlet>,
    pub vertices: Vec<u32>,
    pub triangles: Vec<u32>,
    pub groups: Vec<Group>,
    pub sphere: [f32; 4],
}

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
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 0.0 { [a[0] / l, a[1] / l, a[2] / l] } else { [0.0; 3] }
}

/// Center and radius around the AABB center of `pts`.
fn sphere_of(pts: impl Iterator<Item = V3> + Clone) -> [f32; 4] {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in pts.clone() {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
    let r = pts.map(|p| dot(sub(p, c), sub(p, c))).fold(0.0f32, f32::max).sqrt();
    [c[0], c[1], c[2], r]
}

impl Mesh {
    /// Unit cube centered at the origin (24 vertices, flat normals).
    pub fn cube() -> Mesh {
        let mut m = Mesh::default();
        let faces: [(V3, V3, V3); 6] = [
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]),
            ([-1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
            ([0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0]),
            ([0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0]),
            ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]),
            ([0.0, 0.0, -1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]),
        ];
        for (n, up, right) in faces {
            let b = m.vertices.len() as u32;
            for (u, v) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let p = [
                    0.5 * (n[0] + u * right[0] + v * up[0]),
                    0.5 * (n[1] + u * right[1] + v * up[1]),
                    0.5 * (n[2] + u * right[2] + v * up[2]),
                ];
                m.vertices.push(Vertex::new(p, n));
            }
            m.indices.extend([b, b + 1, b + 2, b, b + 2, b + 3]);
        }
        m.fix_winding();
        m
    }

    /// A flat-shaded convex mesh from triangles over `points` (counter-clockwise seen from outside),
    /// e.g. a physics hull.
    pub fn convex(points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Mesh {
        let mut m = Mesh::default();
        for t in triangles {
            let [a, b, c] = t.map(|i| points[i as usize]);
            let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-12);
            let normal = n.map(|x| x / l);
            let base = m.vertices.len() as u32;
            for pos in [a, b, c] {
                m.vertices.push(Vertex::new(pos, normal));
            }
            m.indices.extend([base, base + 1, base + 2]);
        }
        m
    }

    /// Unit-radius UV sphere.
    pub fn sphere(segments: u32, rings: u32) -> Mesh {
        let mut m = Mesh::default();
        for r in 0..=rings {
            let th = std::f32::consts::PI * r as f32 / rings as f32;
            for s in 0..=segments {
                let ph = 2.0 * std::f32::consts::PI * s as f32 / segments as f32;
                let n = [th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin()];
                m.vertices.push(Vertex::new(n, n));
            }
        }
        let w = segments + 1;
        for r in 0..rings {
            for s in 0..segments {
                let (a, b, c, d) = (r * w + s, r * w + s + 1, (r + 1) * w + s + 1, (r + 1) * w + s);
                if r != 0 {
                    m.indices.extend([a, b, d]);
                }
                if r != rings - 1 {
                    m.indices.extend([b, c, d]);
                }
            }
        }
        m.fix_winding();
        m
    }

    /// Capsule along y: hemispheres of `radius` at `±half_height`, joined by a cylinder. `rings`
    /// counts the rings of the full sphere (even).
    pub fn capsule(radius: f32, half_height: f32, segments: u32, rings: u32) -> Mesh {
        let mut m = Mesh::default();
        let half = rings / 2;
        // rows: the top hemisphere down to its equator, then the bottom one from its equator
        let mut rows: Vec<(f32, f32)> = (0..=half).map(|r| (std::f32::consts::PI * r as f32 / rings as f32, half_height)).collect();
        rows.extend((half..=rings).map(|r| (std::f32::consts::PI * r as f32 / rings as f32, -half_height)));
        for &(th, dy) in &rows {
            for s in 0..=segments {
                let ph = 2.0 * std::f32::consts::PI * s as f32 / segments as f32;
                let n = [th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin()];
                m.vertices.push(Vertex::new([radius * n[0], radius * n[1] + dy, radius * n[2]], n));
            }
        }
        let w = segments + 1;
        let nrows = rows.len() as u32;
        for r in 0..nrows - 1 {
            for s in 0..segments {
                let (a, b, c, d) = (r * w + s, r * w + s + 1, (r + 1) * w + s + 1, (r + 1) * w + s);
                if r != 0 {
                    m.indices.extend([a, b, d]);
                }
                if r != nrows - 2 {
                    m.indices.extend([b, c, d]);
                }
            }
        }
        m.fix_winding();
        m
    }

    /// UV sphere with `levels - 1` coarser levels (segments and rings halved per level, at
    /// least 6 × 4).
    pub fn sphere_lods(segments: u32, rings: u32, levels: u32) -> Mesh {
        let mut m = Mesh::sphere(segments, rings);
        let (mut s, mut r) = (segments, rings);
        for _ in 1..levels {
            s = (s / 2).max(6);
            r = (r / 2).max(4);
            m.lods.push(Mesh::sphere(s, r));
        }
        m
    }

    /// Square of side 1 in the XZ plane, facing +Y, `n` × `n` cells.
    pub fn plane(n: u32) -> Mesh {
        let mut m = Mesh::default();
        for z in 0..=n {
            for x in 0..=n {
                m.vertices.push(Vertex::new([x as f32 / n as f32 - 0.5, 0.0, z as f32 / n as f32 - 0.5], [0.0, 1.0, 0.0]));
            }
        }
        let w = n + 1;
        for z in 0..n {
            for x in 0..n {
                let (a, b, c, d) = (z * w + x, z * w + x + 1, (z + 1) * w + x + 1, (z + 1) * w + x);
                m.indices.extend([a, b, c, a, c, d]);
            }
        }
        m.fix_winding();
        m
    }

    /// Orients every triangle so its geometric normal agrees with its vertex normals.
    fn fix_winding(&mut self) {
        for t in self.indices.as_chunks_mut::<3>().0 {
            let (a, b, c) = (self.vertices[t[0] as usize], self.vertices[t[1] as usize], self.vertices[t[2] as usize]);
            let g = cross(sub(b.pos, a.pos), sub(c.pos, a.pos));
            let n =
                [a.normal[0] + b.normal[0] + c.normal[0], a.normal[1] + b.normal[1] + c.normal[1], a.normal[2] + b.normal[2] + c.normal[2]];
            if dot(g, n) < 0.0 {
                t.swap(1, 2);
            }
        }
    }

    /// Greedy meshlets in index order (≤ 64 vertices, ≤ 124 triangles each).
    pub fn meshlets(&self) -> Meshlets {
        let mut out = Meshlets { sphere: sphere_of(self.vertices.iter().map(|v| v.pos)), ..Default::default() };
        let mut local = vec![u32::MAX; self.vertices.len()];
        let mut verts: Vec<u32> = Vec::new();
        let mut tris: Vec<[u32; 3]> = Vec::new();
        let flush = |out: &mut Meshlets, verts: &mut Vec<u32>, tris: &mut Vec<[u32; 3]>, local: &mut [u32]| {
            if tris.is_empty() {
                return;
            }
            let pts = verts.iter().map(|&v| self.vertices[v as usize].pos);
            let sphere = sphere_of(pts);
            // normal cone: average face normal, cutoff from the widest deviation
            let normals: Vec<V3> = tris
                .iter()
                .map(|t| {
                    let p = |i: u32| self.vertices[verts[i as usize] as usize].pos;
                    norm(cross(sub(p(t[1]), p(t[0])), sub(p(t[2]), p(t[0]))))
                })
                .collect();
            let axis = norm(normals.iter().fold([0.0; 3], |a, n| [a[0] + n[0], a[1] + n[1], a[2] + n[2]]));
            let mindp = normals.iter().map(|&n| dot(n, axis)).fold(1.0f32, f32::min);
            let cone = if mindp <= 0.0 || axis == [0.0; 3] {
                [0.0, 0.0, 0.0, 1.0]
            } else {
                [axis[0], axis[1], axis[2], (1.0 - mindp * mindp).sqrt()]
            };
            out.meshlets.push(Meshlet {
                sphere,
                cone,
                vertex_offset: out.vertices.len() as u32,
                triangle_offset: out.triangles.len() as u32,
                vertex_count: verts.len() as u32,
                triangle_count: tris.len() as u32,
            });
            out.vertices.extend_from_slice(verts);
            out.triangles.extend(tris.iter().map(|t| t[0] | t[1] << 8 | t[2] << 16));
            for &v in verts.iter() {
                local[v as usize] = u32::MAX;
            }
            verts.clear();
            tris.clear();
        };
        for t in self.indices.as_chunks::<3>().0 {
            let new = t.iter().enumerate().filter(|&(i, &v)| local[v as usize] == u32::MAX && !t[..i].contains(&v)).count();
            if verts.len() + new > MAX_VERTICES || tris.len() + 1 > MAX_TRIANGLES {
                flush(&mut out, &mut verts, &mut tris, &mut local);
            }
            let mut lt = [0u32; 3];
            for (k, &v) in t.iter().enumerate() {
                if local[v as usize] == u32::MAX {
                    local[v as usize] = verts.len() as u32;
                    verts.push(v);
                }
                lt[k] = local[v as usize];
            }
            tris.push(lt);
        }
        flush(&mut out, &mut verts, &mut tris, &mut local);
        // groups of consecutive meshlets (the greedy order keeps them local), bounded by a sphere
        // around their meshlets' spheres
        for (g, chunk) in out.meshlets.chunks(GROUP_MESHLETS).enumerate() {
            let c = sphere_of(chunk.iter().map(|m| [m.sphere[0], m.sphere[1], m.sphere[2]]));
            let r = chunk
                .iter()
                .map(|m| {
                    dot(
                        sub([m.sphere[0], m.sphere[1], m.sphere[2]], [c[0], c[1], c[2]]),
                        sub([m.sphere[0], m.sphere[1], m.sphere[2]], [c[0], c[1], c[2]]),
                    )
                    .sqrt()
                        + m.sphere[3]
                })
                .fold(0.0f32, f32::max);
            out.groups.push(Group { sphere: [c[0], c[1], c[2], r], first: (g * GROUP_MESHLETS) as u32, count: chunk.len() as u32 });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meshlets_cover_every_triangle_within_limits() {
        for m in [Mesh::cube(), Mesh::sphere(24, 16), Mesh::plane(8), Mesh::capsule(0.25, 0.5, 16, 12)] {
            let ml = m.meshlets();
            assert_eq!(ml.groups.iter().map(|g| g.count).sum::<u32>() as usize, ml.meshlets.len());
            assert!(ml.groups.iter().all(|g| g.count as usize <= GROUP_MESHLETS));
            let mut rebuilt = Vec::new();
            for x in &ml.meshlets {
                assert!(x.vertex_count as usize <= MAX_VERTICES && x.triangle_count as usize <= MAX_TRIANGLES);
                for t in &ml.triangles[x.triangle_offset as usize..][..x.triangle_count as usize] {
                    for k in 0..3 {
                        let l = (t >> (8 * k)) & 0xFF;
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
        }
    }

    #[test]
    fn faces_point_outwards() {
        for m in [Mesh::cube(), Mesh::sphere(12, 8)] {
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
}
