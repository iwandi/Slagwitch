// M6a: neighbor queries over the `world` domain. Neighbors (positions, velocities) come from the
// domain index built at the start of the phase.
import fabric;
import schema;

[Job("flock")]
[Phase("steer")]
void flock([Field("Transform.pos")] float3 pos, [Field("Velocity.linear")] inout float3 vel, [InstanceId] uint id,
           Region_world near, float radius)
{
    float3 sep = float3(0.0, 0.0, 0.0);
    float3 ali = float3(0.0, 0.0, 0.0);
    float3 coh = float3(0.0, 0.0, 0.0);
    uint n = 0u;
    Query_world q = near.sphere(pos, radius);
    uint k;
    while (q.next(k))
    {
        if (near.id(k) == id)
            continue;
        float3 p = near.Transform_pos(k);
        sep += pos - p;
        ali += near.Velocity_linear(k);
        coh += p;
        n += 1u;
    }
    if (n > 0u)
    {
        float inv = 1.0 / float(n);
        vel = vel + sep * 0.05 + (ali * inv - vel) * 0.1 + (coh * inv - pos) * 0.01;
    }
}

[Job("move")]
[Phase("move")]
void move([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}
