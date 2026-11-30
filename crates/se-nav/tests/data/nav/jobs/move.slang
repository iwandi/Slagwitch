// agents walk at their desired velocity (no collisions)
import fabric;
import schema;

[Job("walk")]
[Phase("move")]
[With("NavAgent")]
void walk([Field("Transform.pos")] inout float3 pos, [Field("NavAgent.desired")] float3 desired, Frame frame)
{
    pos += desired * frame.dt;
}
