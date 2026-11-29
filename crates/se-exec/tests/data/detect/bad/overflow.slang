import fabric;
import schema;

// 3 records of 4 words per slot, but [PerSlot(1)] reserves 1 x (4 + 2) words per slot.
[Job("strip")]
[Phase("act")]
void strip([Field("Checks.n")] uint n, [Handle] uint64_t me, WorldCommands world)
{
    world.remove(me, COMP_Burning);
    world.remove(me, COMP_Shield);
    world.remove(me, COMP_Burning);
}
