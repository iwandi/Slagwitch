// Relation policy (spec 10 §8.2, spec 14 P3): when a parent despawns, the runtime posts Orphaned
// to each of its children (inside the sync point, before the despawn); this job decides per the
// relation's config: the child goes too (`on_parent_despawn: Despawn`, cascading through its own
// children the same way) or it is detached (`Detach`: its parent field becomes null).
//   sync  relation_policy (run by the runtime inside sync points, not in a phase)
import fabric;
import schema;

[Job("relation_policy")]
[Phase("sync")]
void relation_policy(Commands<Orphaned> q, [Handle] uint64_t me, Asset<RelationPolicy> policy, [PerSlot(4)] WorldCommands world)
{
    for (uint k = 0u; k < q.count(); ++k)
    {
        RelationPolicy p = policy.get(0u, q.get(k).relation);
        if (p.cascade != 0u)
        {
            world.despawn(me);
            return;
        }
        world.set(me, p.child_field, INSTANCE_NULL);
    }
}
