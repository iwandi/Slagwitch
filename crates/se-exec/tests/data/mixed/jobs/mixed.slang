// M4a mixed-format jobs: the same per-slot functions run Direct, Masked or Indexed depending
// on where their components live.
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
[Without("Stunned")]
[After("drag")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

[Job("burn")]
[Phase("late")]
void burn([Field("OnFire.burn")] float rate, [Field("OnFire.ticks")] inout uint ticks, [Field("Health.hp")] inout float hp, [InstanceId] uint id)
{
    hp -= rate;
    ticks += 1 + (id & 1);
}

[Job("stun_decay")]
[Phase("late")]
void stun_decay([Field("Stunned.t")] inout float t, Frame frame)
{
    t -= frame.dt;
}
