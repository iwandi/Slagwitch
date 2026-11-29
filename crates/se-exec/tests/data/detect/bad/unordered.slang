import fabric;
import schema;

// Rejected: a detector reads what it watches, so a writer in the same phase needs an order.
[Job("burn")]
[Phase("act")]
void burn([Field("Health.hp")] inout float hp, [Field("Burning.rate")] float rate)
{
    hp -= rate;
}

[Job("watch")]
[Phase("act")]
[Changed("Health.hp")]
void watch([Field("Checks.n")] inout uint n)
{
    n += 1u;
}
