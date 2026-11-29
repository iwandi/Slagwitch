// M4d: change detection plus structural commands. burn writes Health.hp of burning instances;
// watch visits only pages where Health.hp changed, and records despawns, value adds and
// removals for the sync point.
import fabric;
import schema;

[Job("burn")]
[Phase("act")]
void burn([Field("Health.hp")] inout float hp, [Field("Burning.rate")] float rate)
{
    hp -= rate;
}

[Job("watch")]
[Phase("detect")]
[Changed("Health.hp")]
void watch([Field("Health.hp")] float hp, [Field("Checks.n")] inout uint n, [Handle] uint64_t me,
           Lookup<Shield> shields, [PerSlot(2)] WorldCommands world, CommandBuffer<Death> deaths, Frame frame)
{
    n += 1u;
    if (hp <= 0.0)
    {
        world.despawn(me);
        Death d;
        d.who = me;
        d.at = frame.index;
        deaths.record(d);
    }
    else if (hp < 30.0 && !shields.has(me))
    {
        Shield s;
        s.strength = hp * 2.0;
        s.kind = uint16_t(instance_id(me) % 5u);
        world.add_value(me, s);
        world.remove(me, COMP_Burning);
    }
}
