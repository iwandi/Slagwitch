// Spec 14 K4: a job spawns a prefab (the generated spawn_prefab_ragdoll) on frame 2 when armed.
// Not one of the stack module's jobs: the prefab test builds it.
import fabric;
import schema;

[Job("drop_ragdoll")]
[Phase("probe")]
[With("PhysicsWorld")]
void drop_ragdoll(uint armed, [Handle] uint64_t me, Global<PhysicsWorld> physics, [Spawns(32, 8)] WorldCommands world, Frame frame)
{
    // once: on the published physics world (a test may hold a second one)
    if (armed == 0u || frame.index != 2u || me != physics.handle())
        return;
    spawn_prefab_ragdoll(world, float3(0.0, 3.0, 0.0));
}
