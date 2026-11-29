import fabric;
import schema;

// Records two commands per slot with the default [PerSlot(1)]: the second one overflows.
[Job("spray")]
[Phase("act")]
void spray([Field("Target.h")] uint64_t target, [InstanceId] uint id, CommandBuffer<Hit> hits)
{
    Hit h;
    h.amount = 1.0;
    h.target = target;
    h.source = id;
    h.scale = 1.0;
    hits.record(h);
    hits.record(h);
}
