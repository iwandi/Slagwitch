import fabric;
import schema;

// seek's twin: reads Health of other instances by handle.
[Job("watch")]
[Phase("steer")]
void watch([Field("Target.h")] uint64_t target, [Field("Velocity.linear")] inout float3 vel, Lookup<Health> health)
{
    Health h;
    if (health.get(target, h))
        vel *= h.hp / h.max;
}

// Writes Health in the same phase without an order: ambiguous with watch (spec 03 §4.1).
[Job("heal")]
[Phase("steer")]
void heal([Field("Health.hp")] inout float hp)
{
    hp += 1.0;
}
