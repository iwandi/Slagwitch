// A CPU job reading a GPU-resident component: the build rejects it (spec 12 §2).
import fabric;
import schema;

[Job("peek")]
[Phase("a")]
void peek([Field("Out.value")] float4 value, [Field("Seed.k")] inout float k)
{
    k = value.x;
}
