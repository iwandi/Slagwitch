// M6b: the same flocking as boids.slang, iterating entry ranges (`next_range`, one per row of cells) with the distance
// test in a plain loop. Same visiting order and math, so the results are identical.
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
    float r2 = radius * radius;
    Query_world q = near.sphere(pos, radius);
    uint first, last;
    while (q.next_range(first, last))
    {
        for (uint k = first; k < last; ++k)
        {
            float3 p = near.Transform_pos(k);
            float3 d = p - pos;
            if (d.x * d.x + d.y * d.y + d.z * d.z > r2 || near.id(k) == id)
                continue;
            sep += pos - p;
            ali += near.Velocity_linear(k);
            coh += p;
            n += 1u;
        }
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
