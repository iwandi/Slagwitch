// M4b: random reads by handle. seek reads the target's Transform, Health and Beacon through
// Lookup<C>; stale, null and foreign handles take the `else` path.
import fabric;
import schema;

[Job("move")]
[Phase("simulate")]
void move([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

[Job("seek")]
[Phase("steer")]
void seek([Field("Target.h")] uint64_t target, [Field("Transform.pos")] float3 pos,
          [Field("Velocity.linear")] inout float3 vel,
          Lookup<Transform> transforms, Lookup<Health> health, Lookup<Beacon> beacons, float gain)
{
    Transform t;
    if (transforms.get(target, t))
    {
        float3 d = t.pos - pos;
        Health h;
        if (health.get(target, h))
            d = d * (h.hp / h.max);
        Beacon b;
        if (beacons.get(target, b))
            d = d * float(b.weight) + b.offset * float(b.kind);
        vel = vel * 0.5 + d * gain;
    }
    else
    {
        vel = vel * 0.25;
    }
}

// Writes Health in a later phase than seek reads it: no conflict.
[Job("bite")]
[Phase("late")]
void bite([Field("Health.hp")] inout float hp, [InstanceId] uint id)
{
    hp -= 1.0 + float(id & 3u);
}
