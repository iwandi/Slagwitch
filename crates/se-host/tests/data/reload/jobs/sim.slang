// M5a reload fixture jobs (version 1).
import fabric;
import schema;

[Job("integrate")]
[Phase("simulate")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, float k, Frame frame)
{
    pos += vel * frame.dt * k;
}

[Job("spin")]
[Phase("simulate")]
void spin([Span("Wheels.angle")] RWSpan<float> angle, Frame frame)
{
    for (uint i = 0; i < angle.count(); ++i)
        angle.set(i, angle.get(i) + frame.dt);
}
