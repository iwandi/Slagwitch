// M4f: per-instance lists. tick walks each instance's buffs; expire removes expired ones,
// pushes a buff with a value when health is low and clears long lists, all through
// WorldCommands (applied at the sync point, in record order).
import fabric;
import schema;

[Job("tick")]
[Phase("simulate")]
void tick([Field("Health.hp")] inout float hp, [Span("Buffs.t")] RWSpan<float> t, [Span("Buffs.power")] Span<float> power, Frame frame)
{
    for (uint k = 0; k < t.count(); ++k)
    {
        hp += power.get(k) * frame.dt;
        t.set(k, t.get(k) - frame.dt);
    }
}

[Job("expire")]
[Phase("late")]
void expire([Field("Health.hp")] float hp, [Span("Buffs.t")] Span<float> t, [Handle] uint64_t me, [PerSlot(8)] WorldCommands world)
{
    uint n = t.count();
    if (n >= 6u)
    {
        world.clear(me, COMP_Buffs);
        return;
    }
    // from the back, so the indices of the remaining ones stay valid
    for (uint j = 0; j < n; ++j)
    {
        uint k = n - 1u - j;
        if (t.get(k) <= 0.0)
            world.remove_at(me, COMP_Buffs, k);
    }
    if (hp < 60.0 && n < 3u)
    {
        Buffs b;
        b.kind = uint16_t(instance_id(me) % 4u);
        b.t = 0.5;
        b.power = 30.0;
        world.push_value(me, b);
    }
}
