// M6c: flocking without moving: only Velocity (a group field, not the key) changes, so the
// domain index is updated in place instead of rebuilt.
import fabric;
import schema;

[Job("flock")]
[Phase("steer")]
void flock([Field("Transform.pos")] float3 pos, [Field("Velocity.linear")] inout float3 vel, [InstanceId] uint id,
           Region_world near, float radius)
{
    float3 ali = float3(0.0, 0.0, 0.0);
    uint n = 0u;
    Query_world q = near.sphere(pos, radius);
    uint k;
    while (q.next(k))
    {
        if (near.id(k) == id)
            continue;
        ali += near.Velocity_linear(k);
        n += 1u;
    }
    if (n > 0u)
        vel = vel * 0.5 + ali * (0.5 / float(n));
}
