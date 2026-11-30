//! Slang-Eng physics (spec 08). The simulation is engine content: the `physics/` module (schema,
//! contact pattern, Slang jobs) that projects add with `modules: [...]` in `engine.ron`. This
//! crate locates it and sets up bodies (mass properties, colliders) from the host.
use se_fabric::{Fabric, FieldRef};
use std::path::PathBuf;
use std::sync::Arc;

mod hull;
mod joint;
mod ragdoll;
mod vehicle;
pub use hull::{Hull, MAX_HULL_POINTS, sync_hulls};
pub use joint::{
    JOINT_CONE, JOINT_LIMIT, JOINT_MOTOR, JOINT_SPRING, JOINT_STEER, JOINT_STEER_LIMIT, JOINT_TWIST, JointDef, JointKind, spawn_joints,
};
pub use ragdoll::{Part, Ragdoll, ragdoll};
pub use vehicle::{Vehicle, drive, vehicle};

/// The physics module directory (`schema/`, `patterns/`, `jobs/`).
pub fn module_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("physics")
}

/// The physics module's job files (body setup and the solver; build them with the project's own
/// jobs). Projects on the app shell get them from `module.ron`.
pub fn job_files() -> Vec<PathBuf> {
    ["jobs/setup.slang", "jobs/physics.slang"].iter().map(|f| module_dir().join(f)).collect()
}

/// Sets the physics world (`PhysicsWorld`, spec 14 S3): gravity, the largest bounding radius of
/// any body that can move (it bounds the broadphase query box; pairs of larger bodies with larger
/// statics would be missed) and of any static body (continuous collision queries the static grid
/// with it). Spawns the world singleton when no host did (projects without the gameplay install);
/// the defaults are (0, -10, 0), 1 and 100.
pub fn configure(rt: &mut se_exec::runtime::Runtime, gravity: [f32; 3], max_radius: f32, max_static_radius: f32) -> Result<(), String> {
    let f = rt.fabric();
    let c = f.schema().find_component("PhysicsWorld").ok_or("no PhysicsWorld: add the physics module")?;
    let fr = |n: &str| f.field(&format!("PhysicsWorld.{n}")).ok_or_else(|| format!("no PhysicsWorld.{n}"));
    let (g, mr, ms) = (fr("gravity")?, fr("max_radius")?, fr("max_static_radius")?);
    let h = match rt.executor().global(c).filter(|&h| rt.fabric().is_alive(h)) {
        Some(h) => h,
        None => {
            let p = rt.fabric().schema().find_pattern("physics_world").ok_or("no pattern physics_world")?;
            let mut ids = Vec::new();
            rt.fabric_mut().spawn(p, 1, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
            let h = rt.fabric().handle(ids[0]);
            rt.executor_mut().set_global(c, h);
            h
        }
    };
    rt.write(h.id(), g, gravity);
    rt.write(h.id(), mr, max_radius);
    rt.write(h.id(), ms, max_static_radius);
    Ok(())
}

/// Collider shapes (`Collider.shape`).
#[derive(Clone, Debug)]
pub enum Shape {
    Sphere(f32),
    /// Half extents.
    Box([f32; 3]),
    /// A sphere of `radius` swept along the local y axis from `-half_height` to `half_height`.
    Capsule {
        radius: f32,
        half_height: f32,
    },
    /// A convex hull (P3e) in its body frame: place bodies with [`Hull::place`].
    Hull(Arc<Hull>),
}

impl Shape {
    fn code(&self) -> u32 {
        match self {
            Shape::Sphere(_) => 0,
            Shape::Box(_) => 1,
            Shape::Capsule { .. } => 2,
            Shape::Hull(_) => 3,
        }
    }
    fn extent(&self) -> [f32; 3] {
        match *self {
            Shape::Sphere(r) => [r, r, r],
            Shape::Box(h) => h,
            Shape::Capsule { radius, half_height } => [radius, half_height, 0.0],
            Shape::Hull(ref h) => h.extent(),
        }
    }
    /// Bounding sphere radius (broadphase).
    pub fn radius(&self) -> f32 {
        match *self {
            Shape::Sphere(r) => r,
            Shape::Box(h) => (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt(),
            Shape::Capsule { radius, half_height } => radius + half_height,
            Shape::Hull(ref h) => h.radius(),
        }
    }
    /// Mass and principal moments of inertia at `density`.
    pub fn mass_properties(&self, density: f32) -> (f32, [f32; 3]) {
        match *self {
            Shape::Sphere(r) => {
                let m = density * 4.0 / 3.0 * std::f32::consts::PI * r * r * r;
                let i = 0.4 * m * r * r;
                (m, [i; 3])
            }
            Shape::Box([x, y, z]) => {
                let m = density * 8.0 * x * y * z;
                (m, [m / 3.0 * (y * y + z * z), m / 3.0 * (x * x + z * z), m / 3.0 * (x * x + y * y)])
            }
            Shape::Capsule { radius: r, half_height: h } => {
                // cylinder of length 2h plus two hemispheres (a sphere), axis y
                let pi = std::f32::consts::PI;
                let (l, mc) = (2.0 * h, density * pi * r * r * 2.0 * h);
                let ms = density * 4.0 / 3.0 * pi * r * r * r;
                let iy = mc * r * r / 2.0 + ms * 0.4 * r * r;
                let ix = mc * (l * l / 12.0 + r * r / 4.0) + ms * (0.4 * r * r + l * l / 4.0 + 3.0 * l * r / 8.0);
                (mc + ms, [ix, iy, ix])
            }
            Shape::Hull(ref h) => (density * h.volume, h.inertia.map(|i| density * i)),
        }
    }
}

/// A body to set up on an instance that has the physics components.
#[derive(Clone, Debug)]
pub struct BodyDef {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub shape: Shape,
    /// kg/m³; ignored for static instances (without `Mass`).
    pub density: f32,
    pub friction: f32,
    pub restitution: f32,
    pub velocity: [f32; 3],
    /// Collision group: bodies of one non-zero group never collide.
    pub group: u32,
    /// A kinematic body (spec 09 §5): moved by its velocity only; the instance needs `Kinematic`.
    pub kinematic: bool,
}

impl BodyDef {
    pub fn new(pos: [f32; 3], shape: Shape) -> BodyDef {
        BodyDef {
            pos,
            rot: [0.0, 0.0, 0.0, 1.0],
            shape,
            density: 1000.0,
            friction: 0.6,
            restitution: 0.0,
            velocity: [0.0; 3],
            group: 0,
            kinematic: false,
        }
    }
}

pub(crate) fn qrot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let t = cross(u, v).map(|x| 2.0 * x);
    let c = cross(u, t);
    [v[0] + q[3] * t[0] + c[0], v[1] + q[3] * t[1] + c[1], v[2] + q[3] * t[2] + c[2]]
}

pub(crate) fn qmul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + b[3] * a[0] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] + b[3] * a[1] + a[2] * b[0] - a[0] * b[2],
        a[3] * b[2] + b[3] * a[2] + a[0] * b[1] - a[1] * b[0],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

pub(crate) fn qconj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Field handles of the physics components, resolved once.
pub struct Fields {
    pos: FieldRef,
    rot: FieldRef,
    shape: FieldRef,
    extent: FieldRef,
    radius: FieldRef,
    friction: FieldRef,
    restitution: FieldRef,
    group: FieldRef,
    density: FieldRef,
    hull: Option<(u32, FieldRef, FieldRef, FieldRef)>,
    kinematic: Option<u32>,
    inv_mass: Option<FieldRef>,
    inv_inertia: Option<FieldRef>,
    inv_inertia_world: Option<FieldRef>,
    body: Option<FieldRef>,
    mass: Option<u32>,
}

impl Fields {
    pub fn new(f: &Fabric) -> Fields {
        let r = |p: &str| f.field(p).unwrap_or_else(|| panic!("physics needs {p}"));
        Fields {
            pos: r("Transform.pos"),
            rot: r("Transform.rot"),
            shape: r("Collider.shape"),
            extent: r("Collider.extent"),
            radius: r("Collider.radius"),
            friction: r("Collider.friction"),
            restitution: r("Collider.restitution"),
            group: r("Collider.group"),
            density: r("Collider.density"),
            hull: f.schema().find_component("Hull").map(|c| (c, r("Hull.count"), r("Hull.inner"), r("Hull.points"))),
            inv_mass: f.field("Mass.inv_mass"),
            inv_inertia: f.field("Mass.inv_inertia"),
            inv_inertia_world: f.field("Mass.inv_inertia_world"),
            body: f.field("Body.state"),
            mass: f.schema().find_component("Mass"),
            kinematic: f.schema().find_component("Kinematic"),
        }
    }

    /// Writes transform and collider (shape, extent, density). The bounding radius and the mass
    /// properties follow in the physics module's `body_setup` jobs (spec 14 S3); hulls and
    /// kinematic bodies are set up here.
    pub fn write(&self, f: &mut Fabric, id: u32, d: &BodyDef) {
        f.write(id, self.pos, d.pos);
        f.write(id, self.rot, d.rot);
        f.write(id, self.shape, d.shape.code());
        f.write(id, self.extent, d.shape.extent());
        f.write(id, self.radius, if matches!(d.shape, Shape::Hull(_)) { d.shape.radius() } else { 0.0 });
        f.write(id, self.density, d.density);
        f.write(id, self.friction, d.friction);
        f.write(id, self.restitution, d.restitution);
        f.write(id, self.group, d.group);
        if let Shape::Hull(h) = &d.shape {
            let (c, count, inner, points) = self.hull.expect("hull bodies need the physics module's Hull component");
            if !f.has(id, c) {
                f.add_component(f.handle(id), c).expect("Hull must be an optional component of the body's pattern");
            }
            // the points are the hull's shared asset blob in the fabric
            sync_hulls(f).expect("hull points upload");
            f.write(id, count, h.points.len() as u32);
            f.write(id, inner, h.inner);
            f.write(id, points, h.id);
        }
        if d.kinematic {
            // zero inverse mass and inertia: moved by its velocity, never pushed (spec 09 §5)
            assert!(self.mass.is_some_and(|m| f.has(id, m)), "kinematic bodies need Body and Mass");
            let k = self.kinematic.expect("kinematic bodies need the physics module's Kinematic tag");
            if !f.has(id, k) {
                f.add_component(f.handle(id), k).expect("Kinematic must be a component of the body's pattern");
            }
            f.write(id, self.inv_mass.unwrap(), 0.0f32);
            f.write(id, self.inv_inertia.unwrap(), [0.0f32; 3]);
            f.write(id, self.inv_inertia_world.unwrap(), [0.0f32; 9]);
            let v = d.velocity;
            let state: [f32; 16] = [v[0], v[1], v[2], 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
            f.write(id, self.body.unwrap(), state);
        } else if self.mass.is_some_and(|m| f.has(id, m)) && d.density > 0.0 {
            let v = d.velocity;
            let state: [f32; 16] = [v[0], v[1], v[2], 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
            f.write(id, self.body.unwrap(), state);
            if !matches!(d.shape, Shape::Hull(_)) {
                return;
            }
            let (m, i) = d.shape.mass_properties(d.density);
            let ii = i.map(|x| 1.0 / x);
            f.write(id, self.inv_mass.unwrap(), 1.0 / m);
            f.write(id, self.inv_inertia.unwrap(), ii);
            // world inverse inertia R diag(ii) R^T, rows
            let c = [qrot(d.rot, [1.0, 0.0, 0.0]), qrot(d.rot, [0.0, 1.0, 0.0]), qrot(d.rot, [0.0, 0.0, 1.0])];
            let mut w = [0.0f32; 9];
            for r in 0..3 {
                for k in 0..3 {
                    w[r * 3 + k] = ii[0] * c[0][r] * c[0][k] + ii[1] * c[1][r] * c[1][k] + ii[2] * c[2][r] * c[2][k];
                }
            }
            f.write(id, self.inv_inertia_world.unwrap(), w);
            let v = d.velocity;
            let state: [f32; 16] = [v[0], v[1], v[2], 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
            f.write(id, self.body.unwrap(), state);
        }
    }
}
