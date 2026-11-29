//! A four-wheeled vehicle (P3c sample): a box chassis on wheel joints, capsule wheels lying along
//! their axles. Suspension springs and limits on all wheels, all-wheel drive through the spin
//! motors (they brake at speed 0), steering on the front wheels. The caller spawns the bodies
//! (with its own render components), then the joints, and drives with [`drive`].
use crate::{
    BodyDef, JOINT_LIMIT, JOINT_MOTOR, JOINT_SPRING, JOINT_STEER, JOINT_STEER_LIMIT, JointDef, JointKind, Part, Shape, qconj, qmul, qrot,
};
use se_fabric::Fabric;

pub struct Vehicle {
    /// 0 chassis; 1, 2 front wheels; 3, 4 rear wheels.
    pub bodies: Vec<BodyDef>,
    /// (chassis, wheel, joint)
    pub joints: Vec<(Part, Part, JointDef)>,
    pub wheel_radius: f32,
}

/// A car (2.4 m x 1.2 m chassis, 0.35 m wheels) standing on the ground at `origin`, facing +x
/// turned by `yaw` about +y.
pub fn vehicle(origin: [f32; 3], yaw: f32) -> Vehicle {
    let (radius, half_height) = (0.35f32, 0.12f32);
    let qy = [0.0, (0.5 * yaw).sin(), 0.0, (0.5 * yaw).cos()];
    let at = |local: [f32; 3]| {
        let w = qrot(qy, local);
        [origin[0] + w[0], origin[1] + w[1], origin[2] + w[2]]
    };
    let drop = 0.45; // wheel centers below the chassis center
    let chassis = BodyDef { rot: qy, density: 300.0, ..BodyDef::new(at([0.0, radius + drop, 0.0]), Shape::Box([1.2, 0.25, 0.6])) };
    let s2 = std::f32::consts::FRAC_1_SQRT_2;
    let wheel_rot = qmul(qy, [s2, 0.0, 0.0, s2]); // capsule axis (local y) along the car's z
    // frame A on the chassis: x up (suspension, steering), z = -axle, so that a positive spin
    // rolls forward (+x); a half turn about (1, 1, 0)
    let frame_a_rot = [s2, s2, 0.0, 0.0];
    // frame B on the wheel: the same world rotation as frame A at the start (the joint keeps
    // them apart only by the spin about z and the steering about x)
    let frame_b_rot = qmul(qconj(wheel_rot), qmul(qy, frame_a_rot));
    let mut bodies = vec![chassis];
    let mut joints = Vec::new();
    for (front, x) in [(true, 0.85f32), (false, -0.85)] {
        for z in [-1.1f32, 1.1] {
            let shape = Shape::Capsule { radius, half_height };
            bodies.push(BodyDef { rot: wheel_rot, density: 400.0, friction: 1.0, ..BodyDef::new(at([x, radius, z]), shape) });
            let mut j = JointDef::new(JointKind::Wheel, [x, -drop, z], [0.0; 3]);
            j.frame_a.1 = frame_a_rot;
            j.frame_b.1 = frame_b_rot;
            j.flags = JOINT_SPRING | JOINT_LIMIT | JOINT_MOTOR;
            (j.hertz, j.damping) = (5.0, 0.7);
            (j.lower, j.upper) = (-0.2, 0.2);
            j.max_motor = 400.0;
            if front {
                j.flags |= JOINT_STEER | JOINT_STEER_LIMIT;
                (j.steer_hertz, j.steer_damping, j.max_steer) = (5.0, 0.9, 500.0);
                (j.steer_lower, j.steer_upper) = (-0.6, 0.6);
            }
            joints.push((0, bodies.len() - 1, j));
        }
    }
    Vehicle { bodies, joints, wheel_radius: radius }
}

/// Sets the wheel spin (rad/s; positive drives forward, 0 brakes) and the steering target (rad;
/// positive turns left) on a vehicle's wheel joints (the ids `spawn_joints` returned). A running
/// motor wakes a sleeping vehicle.
pub fn drive(f: &mut Fabric, joints: &[u32], spin: f32, steer: f32) {
    let (speed, angle) = (f.field("Joint.motor_speed").unwrap(), f.field("Joint.steer_angle").unwrap());
    for &id in joints {
        f.write(id, speed, spin);
        f.write(id, angle, steer);
    }
}
