// M3 exit benchmark job: integrate only.
import fabric;
import schema;

[Job("integrate")]
[Phase("simulate")]
[With("Alive")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}
