//! Joint setup from the host (P3a, P3c): joints are instances of the physics module's `joint` pattern.
use se_fabric::{Fabric, Handle};

/// Joint kinds (`Joint.kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointKind {
    /// Ball and socket, optional cone and twist limits.
    Spherical = 0,
    /// Hinge about frame A's z axis: limit, motor, spring.
    Revolute = 1,
    Weld = 2,
    /// Rope or rod between the anchors (`min_length` .. `max_length`), optional spring.
    Distance = 3,
    /// Slider along frame A's x axis, rotation locked: limit (`lower` .. `upper` in m), motor (m/s,
    /// N), spring to `target`.
    Prismatic = 4,
    /// Vehicle wheel (P3c): suspension along frame A's x (spring to `target`, limits `lower` ..
    /// `upper`), spin about frame B's z (motor: rad/s, N m), steering about frame A's x
    /// (`JOINT_STEER`: a spring to `steer_angle`, torque up to `max_steer`; `JOINT_STEER_LIMIT`).
    Wheel = 5,
}

/// `Joint.flags`
pub const JOINT_LIMIT: u32 = 1;
pub const JOINT_MOTOR: u32 = 2;
pub const JOINT_SPRING: u32 = 4;
pub const JOINT_CONE: u32 = 8;
pub const JOINT_TWIST: u32 = 16;
pub const JOINT_STEER: u32 = 32;
pub const JOINT_STEER_LIMIT: u32 = 64;

/// A joint between bodies `a` and `b`. Frames are local to the bodies (origin = center).
#[derive(Clone, Copy, Debug)]
pub struct JointDef {
    pub kind: JointKind,
    pub flags: u32,
    pub frame_a: ([f32; 3], [f32; 4]),
    pub frame_b: ([f32; 3], [f32; 4]),
    pub lower: f32,
    pub upper: f32,
    pub cone: f32,
    pub motor_speed: f32,
    pub max_motor: f32,
    pub hertz: f32,
    pub damping: f32,
    pub target: f32,
    pub rest_length: f32,
    pub min_length: f32,
    pub max_length: f32,
    pub steer_angle: f32,
    pub steer_hertz: f32,
    pub steer_damping: f32,
    pub max_steer: f32,
    pub steer_lower: f32,
    pub steer_upper: f32,
}

impl JointDef {
    /// A joint with anchors `anchor_a` / `anchor_b` in the bodies' frames, identity rotations.
    pub fn new(kind: JointKind, anchor_a: [f32; 3], anchor_b: [f32; 3]) -> JointDef {
        let q = [0.0, 0.0, 0.0, 1.0];
        JointDef {
            kind,
            flags: 0,
            frame_a: (anchor_a, q),
            frame_b: (anchor_b, q),
            lower: 0.0,
            upper: 0.0,
            cone: 0.0,
            motor_speed: 0.0,
            max_motor: 0.0,
            hertz: 0.0,
            damping: 0.0,
            target: 0.0,
            rest_length: 0.0,
            min_length: 0.0,
            max_length: 0.0,
            steer_angle: 0.0,
            steer_hertz: 0.0,
            steer_damping: 0.0,
            max_steer: 0.0,
            steer_lower: 0.0,
            steer_upper: 0.0,
        }
    }
}

/// Spawns joints (pattern `joint`) between the given bodies.
pub fn spawn_joints(f: &mut Fabric, joints: &[(Handle, Handle, JointDef)]) -> Vec<u32> {
    let p = f.schema().find_pattern("joint").expect("the physics module's joint pattern");
    let mut ids = Vec::new();
    f.spawn(p, joints.len() as u32, |r| ids.extend(r)).unwrap();
    let names = [
        "JointPair.a",
        "JointPair.b",
        "Joint.kind",
        "Joint.flags",
        "Joint.frame_a_pos",
        "Joint.frame_a_rot",
        "Joint.frame_b_pos",
        "Joint.frame_b_rot",
        "Joint.lower",
        "Joint.upper",
        "Joint.cone",
        "Joint.motor_speed",
        "Joint.max_motor",
        "Joint.hertz",
        "Joint.damping",
        "Joint.target",
        "Joint.rest_length",
        "Joint.min_length",
        "Joint.max_length",
        "Joint.steer_angle",
        "Joint.steer_hertz",
        "Joint.steer_damping",
        "Joint.max_steer",
        "Joint.steer_lower",
        "Joint.steer_upper",
    ];
    let fs: Vec<_> = names.iter().map(|n| f.field(n).unwrap_or_else(|| panic!("physics needs {n}"))).collect();
    for (&id, (a, b, d)) in ids.iter().zip(joints) {
        f.write(id, fs[0], a.0);
        f.write(id, fs[1], b.0);
        f.write(id, fs[2], d.kind as u32);
        f.write(id, fs[3], d.flags);
        f.write(id, fs[4], d.frame_a.0);
        f.write(id, fs[5], d.frame_a.1);
        f.write(id, fs[6], d.frame_b.0);
        f.write(id, fs[7], d.frame_b.1);
        let scalars = [
            d.lower,
            d.upper,
            d.cone,
            d.motor_speed,
            d.max_motor,
            d.hertz,
            d.damping,
            d.target,
            d.rest_length,
            d.min_length,
            d.max_length,
            d.steer_angle,
            d.steer_hertz,
            d.steer_damping,
            d.max_steer,
            d.steer_lower,
            d.steer_upper,
        ];
        for (k, v) in scalars.into_iter().enumerate() {
            f.write(id, fs[8 + k], v);
        }
    }
    // joined bodies do not collide: each body lists the other (if it has JointEdges)
    if let (Some(c), Some(other)) = (f.schema().find_component("JointEdges"), f.field("JointEdges.other")) {
        for (a, b, _) in joints {
            for (x, y) in [(a, b), (b, a)] {
                if f.has(x.id(), c)
                    && let Ok(Some(k)) = f.list_push(x.id(), c)
                {
                    f.write_at(x.id(), other, k, y.0);
                }
            }
        }
    }
    ids
}
