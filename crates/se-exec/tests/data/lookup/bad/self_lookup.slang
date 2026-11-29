import fabric;
import schema;

// Rejected at build time: reads Transform by handle while its own batches write it.
[Job("chase")]
[Phase("steer")]
void chase([Field("Target.h")] uint64_t target, [Field("Transform.pos")] inout float3 pos, Lookup<Transform> transforms)
{
    Transform t;
    if (transforms.get(target, t))
        pos = t.pos;
}
