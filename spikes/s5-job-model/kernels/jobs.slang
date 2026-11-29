// Spike S5: USER job code. Plain per-slot functions over component values.
//  - [Field("C.f")] / [Component("C")] parameters are per-slot data.
//    Direction is the access: in (default) = read, inout = read/write, out = write-only.
//  - [InstanceId] uint receives the slot's instance id.
//  - Any other parameter is a per-batch uniform (frame data, job params).
import fabric;
import schema;

[Job("drag")]
[Phase("simulate")]
[With("Alive")]
void drag([Field("Velocity.linear")] inout float3 vel,
          [Component("Health")] Health health,
          float k)
{
    // wounded units are slowed more
    vel *= 1.0 - k * (1.0 - health.hp / health.max);
}

[Job("integrate")]
[Phase("simulate")]
[With("Alive")]
[Without("Frozen")]
[After("drag")]
[BatchBytes(32768)]
void integrate([Field("Transform.pos")] inout float3 pos,
               [Field("Velocity.linear")] float3 vel,
               Frame frame)
{
    pos += vel * frame.dt;
}

[Job("age")]
[Phase("simulate")]
[With("Alive")]
void age([Field("Age.ticks")] out uint ticks,
         [InstanceId] uint id,
         Frame frame)
{
    ticks = id * 3 + frame.index;
}
