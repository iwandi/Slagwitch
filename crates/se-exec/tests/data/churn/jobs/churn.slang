// G0: steady-state churn. Every emitter spawns `rate` sparks a frame; sparks move, age and
// despawn after a fixed number of frames, so the live count settles.
import fabric;
import schema;

[Job("emit")]
[Phase("emit")]
void emit([Field("Transform.pos")] float3 pos, [Field("Emitter.rate")] uint rate, [InstanceId] uint id,
          [PerSlot(64)] WorldCommands world, Frame frame, float life)
{
    for (uint i = 0u; i < rate; ++i)
    {
        uint64_t h = world.spawn(PATTERN_spark);
        Transform t;
        t.pos = pos;
        world.add_value(h, t);
        Velocity v;
        v.linear = float3(float(i), float(id & 7u), float(frame.index & 3u));
        world.add_value(h, v);
        Life l;
        l.t = life;
        world.add_value(h, l);
    }
}

[Job("age")]
[Phase("age")]
void age([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, [Field("Life.t")] inout float t,
         [Handle] uint64_t me, WorldCommands world, Frame frame)
{
    pos += vel * frame.dt;
    t -= frame.dt;
    if (t <= 0.0)
        world.despawn(me);
}
