// P3d test: kinematic characters walked with the physics_lib mover (gravity, step-up, slopes).
import fabric;
import schema;
import physics_lib;

[Job("walk")]
[Phase("probe")]
[After("probe")]
void walk([Field("Transform.pos")] inout float3 pos, [Component("Character")] inout Character c, [InstanceId] uint id, Region_physics bodies,
          Region_static statics, Lookup<Hull> hull_refs, Asset<HullPoint> hull_points, Frame frame, Global<PhysicsWorld> world)
{
    float max_radius = world.value().max_radius;
    float max_static_radius = world.value().max_static_radius;
    Hulls hulls = Hulls(hull_refs, hull_points);
    c.vertical -= 10.0 * frame.dt;
    float3 delta = float3(c.velocity.x, c.vertical, c.velocity.z) * frame.dt;
    Mover mv;
    mv.bodies = bodies;
    mv.statics = statics;
    mv.hulls = hulls;
    mv.radius = c.radius;
    mv.half_height = c.half_height;
    mv.min_ground_y = 0.7; // walkable up to 45 degrees
    mv.max_radius = max_radius;
    mv.max_static_radius = max_static_radius;
    mv.ignore = id;
    Move m = move_character(mv, pos, delta, c.step, c.grounded != 0u);
    pos = m.pos;
    c.grounded = m.grounded ? 1u : 0u;
    if ((m.grounded && c.vertical < 0.0) || (m.ceiling && c.vertical > 0.0))
        c.vertical = 0.0;
}
