// M2 test jobs: plain per-slot functions (spec 02 §1).
import fabric;
import schema;

[Job("drag")]
[Phase("simulate")]
[With("Alive")]
void drag([Field("Velocity.linear")] inout float3 vel, [Component("Health")] Health health, float k)
{
    vel *= 1.0 - k * (1.0 - health.hp / health.max);
}

[Job("integrate")]
[Phase("simulate")]
[With("Alive")]
[Without("Frozen")]
[After("drag")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

[Job("age")]
[Phase("simulate")]
[With("Alive")]
void age([Field("Age.ticks")] out uint ticks, [InstanceId] uint id, Frame frame)
{
    ticks = id * 3 + frame.index;
}
