// Pool release (spec 10 §6.2, spec 14 P4): a despawned pooled instance stays in the fabric as an
// inactive spare. The runtime bumps its generation (old handles go stale) and posts Released; this
// job adds the Inactive tag and writes the pattern's inactive values (PoolValue blob `pattern`);
// the instance joins the pool's free list after the sync point.
//   sync  pool_release (run by the runtime inside sync points, not in a phase)
import fabric;
import schema;

[Job("pool_release")]
[Phase("sync")]
void pool_release(Commands<Released> q, [Handle] uint64_t me, Asset<PoolValue> values, [PerSlot(24)] WorldCommands world)
{
    uint p = q.get(0u).pattern;
    world.add(me, COMP_Inactive);
    for (uint k = 0u; k < values.count(p); ++k)
    {
        PoolValue v = values.get(p, k);
        world.set_words(me, v.field, v.count, v.v0, v.v1, v.v2, v.v3);
    }
}
