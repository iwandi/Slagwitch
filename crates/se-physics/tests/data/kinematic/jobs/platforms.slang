// Kinematic resolvers (spec 09 §4.3, §5): animated kinematic bodies get the velocities that reach
// their animation's targets in the next world step; physics moves them.
import fabric;
import schema;
import physics_lib;

[Job("move_platform")]
[Phase("resolve")]
[With("Kinematic")]
void move_platform([Field("Transform.pos")] float3 pos, [Field("Body.state")] inout float4x4 b, Contributions<Anim_Transform_pos> c, Frame frame)
{
    b[0].xyz = kinematic_velocity(pos, anim_blend_Transform_pos(pos, c), frame.dt_of(CLOCK_WORLD));
}

[Job("turn_platform")]
[Phase("resolve")]
[With("Kinematic")]
[After("move_platform")]
void turn_platform([Field("Transform.rot")] float4 rot, [Field("Body.state")] inout float4x4 b, Contributions<Anim_Transform_rot> c, Frame frame)
{
    b[1].xyz = kinematic_spin(rot, anim_blend_Transform_rot(rot, c), frame.dt_of(CLOCK_WORLD));
}

// everything else ignores position tracks (a resolver must cover every instance tracks reach)
[Job("ignore_tracks")]
[Phase("resolve")]
[Without("Kinematic")]
void ignore_tracks(Contributions<Anim_Transform_pos> c)
{
}
