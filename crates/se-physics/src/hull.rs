//! Convex hulls (P3e): built from points on the host, stored in a body's `Hull` component.
//!
//! The hull's vertices are kept in the body frame (origin at the center of mass, axes along the
//! principal axes of inertia), so the solver's diagonal inertia applies. `center` and `rotation`
//! place that frame in the frame of the input points; [`Hull::place`] turns a placement of the input
//! frame into the body's transform.

/// Vertices a hull may have (the `Hull` component holds 32 points).
pub const MAX_HULL_POINTS: usize = 64;

/// Every hull built in this process, by id: its points (A0: jobs read them from a `HullPoint` asset
/// blob with the same id; `sync_hulls` uploads the ones a fabric does not have yet).
static REGISTRY: std::sync::Mutex<Vec<Vec<[f32; 3]>>> = std::sync::Mutex::new(Vec::new());

/// Uploads into the fabric the points of every hull built so far that it does not have yet, so
/// blob ids equal hull ids (`Fields::write` calls it for hull bodies).
pub fn sync_hulls(f: &mut se_fabric::Fabric) -> Result<(), String> {
    let s = f.schema();
    let ty = s.find_component("HullPoint").filter(|&c| s.is_asset(c)).ok_or("the physics module's HullPoint asset type is missing")?;
    let have = f.asset_count(ty) as usize;
    let all = REGISTRY.lock().unwrap();
    for pts in &all[have.min(all.len())..] {
        let bytes = unsafe { std::slice::from_raw_parts(pts.as_ptr() as *const u8, pts.len() * 12) };
        f.add_asset(ty, bytes).map_err(|e| format!("{e:?}"))?;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Hull {
    /// Vertices in the body frame.
    pub points: Vec<[f32; 3]>,
    /// Triangles over `points`, counter-clockwise seen from outside.
    pub triangles: Vec<[u32; 3]>,
    /// The body frame in the input frame: input = rotation * body + center.
    pub center: [f32; 3],
    pub rotation: [f32; 4],
    pub volume: f32,
    /// Principal moments of inertia per unit density.
    pub inertia: [f32; 3],
    /// Radius of the largest sphere at the center inside the hull (continuous collision core).
    pub inner: f32,
    /// Id of the hull's point blob (`Hull.points`), the same in every executor (`sync_hulls`).
    pub id: u32,
}

type V = [f64; 3];

fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: V) -> f64 {
    dot(a, a).sqrt()
}

/// Signed distance of `x` above the plane of triangle `f` (outward normal by winding).
fn above(p: &[V], f: [usize; 3], x: V) -> f64 {
    let n = cross(sub(p[f[1]], p[f[0]]), sub(p[f[2]], p[f[0]]));
    let l = len(n);
    if l == 0.0 { 0.0 } else { dot(n, sub(x, p[f[0]])) / l }
}

/// Incremental convex hull: outward-wound triangles over the input indices.
fn convex_hull(p: &[V]) -> Result<Vec<[usize; 3]>, String> {
    if p.len() < 4 {
        return Err("a hull needs at least 4 points".into());
    }
    let scale = p.iter().flat_map(|x| x.iter()).fold(0.0f64, |m, &c| m.max(c.abs())).max(1e-9);
    let eps = 1e-7 * scale;
    let i0 = (0..p.len()).min_by(|&a, &b| p[a][0].total_cmp(&p[b][0])).unwrap();
    let i1 = (0..p.len()).max_by(|&a, &b| len(sub(p[a], p[i0])).total_cmp(&len(sub(p[b], p[i0])))).unwrap();
    let line = |x: V| len(cross(sub(p[i1], p[i0]), sub(x, p[i0])));
    let i2 = (0..p.len()).max_by(|&a, &b| line(p[a]).total_cmp(&line(p[b]))).unwrap();
    let plane = |x: V| dot(cross(sub(p[i1], p[i0]), sub(p[i2], p[i0])), sub(x, p[i0]));
    let i3 = (0..p.len()).max_by(|&a, &b| plane(p[a]).abs().total_cmp(&plane(p[b]).abs())).unwrap();
    if len(sub(p[i1], p[i0])) < eps || line(p[i2]) < eps * scale || plane(p[i3]).abs() < eps * scale * scale {
        return Err("the points are flat: a hull needs volume".into());
    }
    let c = [0, 1, 2].map(|k| (p[i0][k] + p[i1][k] + p[i2][k] + p[i3][k]) / 4.0);
    let mut faces: Vec<[usize; 3]> = [[i0, i1, i2], [i0, i3, i1], [i0, i2, i3], [i1, i3, i2]]
        .into_iter()
        .map(|f| if above(p, f, c) > 0.0 { [f[0], f[2], f[1]] } else { f })
        .collect();
    for k in 0..p.len() {
        if [i0, i1, i2, i3].contains(&k) {
            continue;
        }
        let visible: Vec<bool> = faces.iter().map(|&f| above(p, f, p[k]) > eps).collect();
        if !visible.contains(&true) {
            continue; // inside
        }
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for (f, _) in faces.iter().zip(&visible).filter(|x| *x.1) {
            for e in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
                match edges.iter().position(|&(a, b)| a == e.1 && b == e.0) {
                    Some(i) => {
                        edges.swap_remove(i);
                    }
                    None => edges.push(e),
                }
            }
        }
        let mut keep = visible.iter();
        faces.retain(|_| !*keep.next().unwrap());
        faces.extend(edges.into_iter().map(|(a, b)| [a, b, k]));
    }
    Ok(faces)
}

/// Eigen decomposition of a symmetric 3x3 matrix (Jacobi): eigenvalues and eigenvectors (columns).
fn jacobi(mut a: [[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..50 {
        let (mut p, mut q, mut big) = (0, 1, 0.0);
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            if a[i][j].abs() > big {
                (p, q, big) = (i, j, a[i][j].abs());
            }
        }
        if big < 1e-15 * (a[0][0].abs() + a[1][1].abs() + a[2][2].abs()).max(1e-300) {
            break;
        }
        // the rotation in the (p, q) plane that zeroes a[p][q] (A' = J^T A J)
        let theta = 0.5 * (a[q][q] - a[p][p]) / a[p][q];
        let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
        let c = 1.0 / (t * t + 1.0).sqrt();
        let s = t * c;
        let mut b = a;
        for k in 0..3 {
            b[k][p] = c * a[k][p] - s * a[k][q];
            b[k][q] = s * a[k][p] + c * a[k][q];
        }
        a = b;
        for k in 0..3 {
            b[p][k] = c * a[p][k] - s * a[q][k];
            b[q][k] = s * a[p][k] + c * a[q][k];
        }
        a = b;
        for row in &mut v {
            let (x, y) = (row[p], row[q]);
            row[p] = c * x - s * y;
            row[q] = s * x + c * y;
        }
    }
    ([a[0][0], a[1][1], a[2][2]], v)
}

/// Quaternion (x, y, z, w) of a rotation matrix given by rows.
fn quat_of(m: [[f64; 3]; 3]) -> [f32; 4] {
    let tr = m[0][0] + m[1][1] + m[2][2];
    let q = if tr > 0.0 {
        let s = (tr + 1.0).sqrt() * 2.0;
        [(m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s]
    } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
        let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
        [0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s]
    } else if m[1][1] > m[2][2] {
        let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
        [(m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s]
    } else {
        let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
        [(m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s]
    };
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    q.map(|x| (x / l) as f32)
}

impl Hull {
    /// The convex hull of `points` (interior points are dropped). Errors for fewer than 4 points,
    /// flat point sets and hulls with more than [`MAX_HULL_POINTS`] vertices.
    pub fn new(points: &[[f32; 3]]) -> Result<Hull, String> {
        let p: Vec<V> = points.iter().map(|x| x.map(|c| c as f64)).collect();
        let faces = convex_hull(&p)?;
        let mut used: Vec<usize> = faces.iter().flatten().copied().collect();
        used.sort_unstable();
        used.dedup();
        if used.len() > MAX_HULL_POINTS {
            return Err(format!("the hull has {} vertices, at most {MAX_HULL_POINTS} are supported", used.len()));
        }
        let index = |i: usize| used.binary_search(&i).unwrap() as u32;
        // mass properties from tetrahedra to a reference point inside
        let r0 = [0, 1, 2].map(|k| used.iter().map(|&i| p[i][k]).sum::<f64>() / used.len() as f64);
        let (mut vol, mut com, mut cov) = (0.0f64, [0.0f64; 3], [[0.0f64; 3]; 3]);
        for f in &faces {
            let (a, b, c) = (sub(p[f[0]], r0), sub(p[f[1]], r0), sub(p[f[2]], r0));
            let v = dot(a, cross(b, c)) / 6.0;
            vol += v;
            let s = [a[0] + b[0] + c[0], a[1] + b[1] + c[1], a[2] + b[2] + c[2]];
            for k in 0..3 {
                com[k] += v * s[k] / 4.0;
            }
            for (i, row) in cov.iter_mut().enumerate() {
                for (j, x) in row.iter_mut().enumerate() {
                    *x += v / 20.0 * (a[i] * a[j] + b[i] * b[j] + c[i] * c[j] + s[i] * s[j]);
                }
            }
        }
        com = com.map(|x| x / vol);
        let mut inertia = [[0.0f64; 3]; 3];
        let tr = (0..3).map(|k| cov[k][k] - vol * com[k] * com[k]).sum::<f64>();
        for (i, row) in inertia.iter_mut().enumerate() {
            for (j, x) in row.iter_mut().enumerate() {
                let c = cov[i][j] - vol * com[i] * com[j];
                *x = if i == j { tr - c } else { -c };
            }
        }
        let (moments, mut r) = jacobi(inertia);
        // a proper rotation (columns: principal axes)
        let det = dot([r[0][0], r[1][0], r[2][0]], cross([r[0][1], r[1][1], r[2][1]], [r[0][2], r[1][2], r[2][2]]));
        if det < 0.0 {
            for row in &mut r {
                row[2] = -row[2];
            }
        }
        let center = [r0[0] + com[0], r0[1] + com[1], r0[2] + com[2]];
        let body = |x: V| {
            let d = sub(x, center);
            [0, 1, 2].map(|k| (r[0][k] * d[0] + r[1][k] * d[1] + r[2][k] * d[2]) as f32)
        };
        let pts: Vec<[f32; 3]> = used.iter().map(|&i| body(p[i])).collect();
        let triangles: Vec<[u32; 3]> = faces.iter().map(|f| f.map(index)).collect();
        let inner = triangles
            .iter()
            .map(|t| {
                let q = t.map(|i| pts[i as usize].map(|c| c as f64));
                let n = cross(sub(q[1], q[0]), sub(q[2], q[0]));
                dot(n, q[0]) / len(n)
            })
            .fold(f64::MAX, f64::min);
        let id = {
            let mut r = REGISTRY.lock().unwrap();
            r.push(pts.clone());
            r.len() as u32 - 1
        };
        Ok(Hull {
            id,
            points: pts,

            triangles,
            center: center.map(|c| c as f32),
            rotation: quat_of(r),
            volume: vol as f32,
            inertia: moments.map(|m| m as f32),
            inner: inner.max(0.0) as f32,
        })
    }

    /// The body transform for the input points placed at `pos` with rotation `rot`.
    pub fn place(&self, pos: [f32; 3], rot: [f32; 4]) -> ([f32; 3], [f32; 4]) {
        let c = crate::qrot(rot, self.center);
        ([pos[0] + c[0], pos[1] + c[1], pos[2] + c[2]], crate::qmul(rot, self.rotation))
    }

    /// Largest |coordinate| per axis (the AABB half extents the broadphase rotates like a box's).
    pub fn extent(&self) -> [f32; 3] {
        let mut e = [0.0f32; 3];
        for p in &self.points {
            for k in 0..3 {
                e[k] = e[k].max(p[k].abs());
            }
        }
        e
    }

    /// Bounding sphere radius about the center of mass.
    pub fn radius(&self) -> f32 {
        self.points.iter().map(|p| (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt()).fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_hull_has_the_box_mass_properties() {
        // a 2 x 1 x 0.5 box off the origin, with interior and face points that must be dropped
        let mut pts = Vec::new();
        for i in 0..8 {
            pts.push([
                3.0 + if i & 1 != 0 { 1.0 } else { -1.0 },
                1.0 + if i & 2 != 0 { 0.5 } else { -0.5 },
                if i & 4 != 0 { 0.25 } else { -0.25 },
            ]);
        }
        pts.extend([[3.0, 1.0, 0.0], [3.5, 1.0, 0.25], [2.5, 1.2, -0.1]]);
        let h = Hull::new(&pts).unwrap();
        assert_eq!(h.points.len(), 8);
        assert_eq!(h.triangles.len(), 12);
        assert!((h.volume - 1.0).abs() < 1e-5, "volume {}", h.volume);
        assert!((h.center[0] - 3.0).abs() < 1e-5 && (h.center[1] - 1.0).abs() < 1e-5 && h.center[2].abs() < 1e-5);
        // box inertia per unit density: V/12 (b^2 + c^2) with full lengths 2, 1, 0.5
        let mut want = [1.0 / 12.0 * (1.0 + 0.25), 1.0 / 12.0 * (4.0 + 0.25), 1.0 / 12.0 * (4.0 + 1.0)];
        let mut got = h.inertia;
        want.sort_by(f32::total_cmp);
        got.sort_by(f32::total_cmp);
        for k in 0..3 {
            assert!((got[k] - want[k]).abs() < 1e-5, "inertia {got:?} vs {want:?}");
        }
        assert!((h.inner - 0.25).abs() < 1e-5, "inner {}", h.inner);
        // the body frame maps back onto the input points
        for p in &h.points {
            let w = crate::qrot(h.rotation, *p);
            let x = [w[0] + h.center[0], w[1] + h.center[1], w[2] + h.center[2]];
            assert!(pts.iter().any(|q| (0..3).all(|k| (q[k] - x[k]).abs() < 1e-4)), "{x:?} is not an input corner");
        }
    }

    #[test]
    fn hulls_reject_flat_and_oversized_point_sets() {
        assert!(Hull::new(&[[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 1.0, 0.0]]).is_err());
        let ring: Vec<[f32; 3]> = (0..80)
            .map(|k| {
                let a = k as f32 * 0.0785;
                [a.cos(), (k % 2) as f32, a.sin()]
            })
            .collect();
        assert!(Hull::new(&ring).is_err());
    }
}
