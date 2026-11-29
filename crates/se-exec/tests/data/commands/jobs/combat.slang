// M4c: commands. fire buffers keyed Hit commands (up to two per shooter); apply receives them in
// its target's Commands in record order and records unkeyed Kill commands.
import fabric;
import schema;

[Job("fire")]
[Phase("act")]
void fire([Field("Target.h")] uint64_t target, [Field("Weapon.damage")] float dmg, [InstanceId] uint id,
          [PerSlot(2)] CommandBuffer<Hit> hits)
{
    Hit h;
    h.amount = dmg;
    h.target = target;
    h.source = id;
    h.scale = 1.0 + double(id & 7u) * 0.125;
    hits.record(h);
    if ((id % 3u) == 0u)
    {
        h.amount = dmg * 0.5;
        hits.record(h);
    }
}

[Job("apply")]
[Phase("resolve")]
void apply([Field("Health.hp")] inout float hp, Commands<Hit> queue, [InstanceId] uint id, Frame frame, CommandBuffer<Kill> kills)
{
    bool was_alive = hp > 0.0;
    for (uint k = 0; k < queue.count(); ++k)
    {
        Hit h = queue.get(k);
        hp -= h.amount * float(h.scale);
    }
    if (was_alive && hp <= 0.0)
    {
        Kill e;
        e.victim = id;
        e.frame = frame.index;
        kills.record(e);
    }
}
