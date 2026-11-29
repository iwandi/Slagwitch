// The gameplay module's jobs (spec 10). Projects that use them list phase "lifetime" in their
// pipeline (usually last).
import fabric;
import schema;

// §5.3: counts lifetimes down on the instance's phase clock and despawns at zero.
[Job("lifetime_tick")]
[Phase("lifetime")]
void lifetime_tick([Field("Lifetime.t")] inout float t, [Handle] uint64_t me, WorldCommands world, Frame frame)
{
    t -= frame.dt;
    if (t <= 0.0)
        world.despawn(me);
}
