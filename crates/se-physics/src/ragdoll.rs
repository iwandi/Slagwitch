//! A ragdoll from boxes and joints (P3a sample): pelvis, torso, head, upper and lower arms and
//! legs; cone-limited ball joints at the waist, neck, shoulders and hips, limited hinges at the
//! elbows and knees. The caller spawns the bodies (with its own render components) and then the
//! joints between them.
use crate::{BodyDef, JOINT_CONE, JOINT_LIMIT, JointDef, JointKind, Shape};

/// Body index into `Ragdoll::bodies`.
pub type Part = usize;

pub struct Ragdoll {
    pub bodies: Vec<BodyDef>,
    /// (body a, body b, joint)
    pub joints: Vec<(Part, Part, JointDef)>,
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// A standing ragdoll (1.8 m) with its feet at `origin`.
pub fn ragdoll(origin: [f32; 3]) -> Ragdoll {
    let at = |x: f32, y: f32| [origin[0] + x, origin[1] + y, origin[2]];
    let boxed = |p: [f32; 3], h: [f32; 3]| BodyDef { density: 1000.0, friction: 0.6, ..BodyDef::new(p, Shape::Box(h)) };
    let mut bodies = vec![
        boxed(at(0.0, 1.0), [0.15, 0.1, 0.1]),   // 0 pelvis
        boxed(at(0.0, 1.35), [0.18, 0.25, 0.1]), // 1 torso
        boxed(at(0.0, 1.72), [0.1, 0.1, 0.1]),   // 2 head
    ];
    for side in [-1.0f32, 1.0] {
        bodies.push(boxed(at(side * 0.26, 1.43), [0.06, 0.15, 0.06])); // upper arm
        bodies.push(boxed(at(side * 0.26, 1.13), [0.05, 0.15, 0.05])); // lower arm
        bodies.push(boxed(at(side * 0.09, 0.7), [0.07, 0.2, 0.07])); // upper leg
        bodies.push(boxed(at(side * 0.09, 0.3), [0.06, 0.2, 0.06])); // lower leg
    }
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let up = [-s2, 0.0, 0.0, s2]; // frame z -> +y
    let down = [s2, 0.0, 0.0, s2]; // frame z -> -y
    let side_axis = [0.0, s2, 0.0, s2]; // frame z -> +x: hinges bend forward
    let ball = |a: Part, b: Part, anchor: [f32; 3], q: [f32; 4], cone: f32, bodies: &[BodyDef]| {
        let mut j = JointDef::new(JointKind::Spherical, sub(anchor, bodies[a].pos), sub(anchor, bodies[b].pos));
        j.frame_a.1 = q;
        j.frame_b.1 = q;
        j.flags = JOINT_CONE;
        j.cone = cone;
        (a, b, j)
    };
    let hinge = |a: Part, b: Part, anchor: [f32; 3], lower: f32, upper: f32, bodies: &[BodyDef]| {
        let mut j = JointDef::new(JointKind::Revolute, sub(anchor, bodies[a].pos), sub(anchor, bodies[b].pos));
        j.frame_a.1 = side_axis;
        j.frame_b.1 = side_axis;
        j.flags = JOINT_LIMIT;
        j.lower = lower;
        j.upper = upper;
        (a, b, j)
    };
    let mut joints = vec![ball(0, 1, at(0.0, 1.1), up, 0.4, &bodies), ball(1, 2, at(0.0, 1.62), up, 0.5, &bodies)];
    for (k, side) in [-1.0f32, 1.0].into_iter().enumerate() {
        let b = 3 + 4 * k;
        joints.push(ball(1, b, at(side * 0.26, 1.58), down, 1.2, &bodies)); // shoulder
        joints.push(hinge(b, b + 1, at(side * 0.26, 1.28), -2.3, 0.0, &bodies)); // elbow
        joints.push(ball(0, b + 2, at(side * 0.09, 0.9), down, 0.9, &bodies)); // hip
        joints.push(hinge(b + 2, b + 3, at(side * 0.09, 0.5), 0.0, 2.3, &bodies)); // knee
    }
    // tidy: equal friction, a little damping keeps limbs from flailing forever
    for b in &mut bodies {
        b.friction = 0.7;
    }
    Ragdoll { bodies, joints }
}
