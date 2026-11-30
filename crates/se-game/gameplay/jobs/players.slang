// The player table (spec 14 §6): every player reports its slot, the table is rebuilt from the
// reports. A table nobody reports to keeps its old entries, which no longer resolve once their
// players are gone (`Players<C>` checks that a slot's player is alive).
//   player_scan  player_scan
//   players      player_table
import fabric;
import schema;

[Job("player_scan")]
[Phase("player_scan")]
[With("Player")]
void player_scan([Field("Player.slot")] uint slot, [Handle] uint64_t me, Global<PlayerSlots> table, [PerSlot(1)] CommandBuffer<SlotOf> out)
{
    SlotOf s;
    s.table = table.handle();
    s.slot = slot;
    s.player = me;
    out.record(s);
}

[Job("player_table")]
[Phase("players")]
[With("PlayerSlots")]
void player_table([Component("PlayerSlots")] inout PlayerSlots t, Commands<SlotOf> q)
{
    PlayerSlots n;
    for (uint k = 0u; k < 8u; ++k)
        slot_set(n, k, INSTANCE_NULL);
    n.mask = 0u;
    for (uint k = 0u; k < q.count(); ++k)
    {
        SlotOf e = q.get(k);
        if (e.slot < 8u)
        {
            slot_set(n, e.slot, e.player);
            n.mask |= 1u << e.slot;
        }
    }
    t = n;
}
