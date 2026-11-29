import fabric;
import schema;

[Job("fire")]
[Phase("act")]
void fire([Field("Target.h")] uint64_t target, CommandBuffer<Hit> hits)
{
    Hit h;
    h.amount = 1.0;
    h.target = target;
    h.source = 0;
    h.scale = 1.0;
    hits.record(h);
}

// Rejected by the solver: commands are delivered at sync points, so a consumer must run in a
// later phase than every producer.
[Job("apply")]
[Phase("act")]
void apply([Field("Health.hp")] inout float hp, Commands<Hit> queue)
{
    for (uint k = 0; k < queue.count(); ++k)
        hp -= queue.get(k).amount;
}
