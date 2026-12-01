//! Convex hulls (P3e): built from points by the physics module's kernel `hull_build` (spec 15
//! C2), stored in a body's `Hull` component.
//!
//! The hull's vertices are kept in the body frame (origin at the center of mass, axes along the
//! principal axes of inertia), so the solver's diagonal inertia applies. `center` and `rotation`
//! place that frame in the frame of the input points; [`Hull::place`] turns a placement of the input
//! frame into the body's transform. Mass follows in the `hull_mass_setup` job from the volume and
//! inertia here.
use se_slang::kernel::KernelLib;

/// Vertices a hull may have (`hull.slang` `HULL_MAX_POINTS`).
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

/// `hull_build`'s `HullInfo` (C layout, 64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct HullInfo {
    center: [f32; 3],
    rotation: [f32; 4],
    volume: f32,
    inertia: [f32; 3],
    inner: f32,
    extent: [f32; 3],
    radius: f32,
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
    /// Per unit density.
    pub volume: f32,
    /// Principal moments of inertia per unit density.
    pub inertia: [f32; 3],
    /// Radius of the largest sphere at the center inside the hull (continuous collision core).
    pub inner: f32,
    /// Largest |coordinate| per axis (the AABB half extents the broadphase rotates like a box's).
    pub extent: [f32; 3],
    /// Bounding sphere radius about the center of mass.
    pub radius: f32,
    /// Id of the hull's point blob (`Hull.points`), the same in every executor (`sync_hulls`).
    pub id: u32,
}

impl Hull {
    /// The convex hull of `points` (interior points are dropped) with the kernel `hull_build`.
    /// Errors for fewer than 4 points, flat point sets and hulls with more than
    /// [`MAX_HULL_POINTS`] vertices.
    pub fn new(k: &mut KernelLib, points: &[[f32; 3]]) -> Result<Hull, String> {
        let out = match k.call("hull_build")?.input("input", points)?.run() {
            Ok(o) => o,
            Err(e) if e.ends_with("error 1") => return Err("a hull needs at least 4 points".into()),
            Err(e) if e.ends_with("error 2") => return Err("the points are flat: a hull needs volume".into()),
            Err(e) if e.ends_with("error 3") => return Err(format!("the hull has more than {MAX_HULL_POINTS} vertices")),
            Err(e) => return Err(e),
        };
        let info = out.get::<HullInfo>("info")?.first().copied().ok_or("hull_build wrote no info")?;
        let pts: Vec<[f32; 3]> = out.get("points")?;
        let triangles: Vec<[u32; 3]> = out.get("triangles")?;
        let id = {
            let mut r = REGISTRY.lock().unwrap();
            r.push(pts.clone());
            r.len() as u32 - 1
        };
        Ok(Hull {
            id,
            points: pts,
            triangles,
            center: info.center,
            rotation: info.rotation,
            volume: info.volume,
            inertia: info.inertia,
            inner: info.inner,
            extent: info.extent,
            radius: info.radius,
        })
    }

    /// The body transform for the input points placed at `pos` with rotation `rot`.
    pub fn place(&self, pos: [f32; 3], rot: [f32; 4]) -> ([f32; 3], [f32; 4]) {
        let c = crate::qrot(rot, self.center);
        ([pos[0] + c[0], pos[1] + c[1], pos[2] + c[2]], crate::qmul(rot, self.rotation))
    }
}
