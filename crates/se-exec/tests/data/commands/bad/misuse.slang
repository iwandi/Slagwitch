import fabric;
import schema;

// Rejected: Kill has no key field, so it cannot be delivered to a Commands<Kill> job.
[Job("count_kills")]
[Phase("resolve")]
void count_kills([Field("Health.hp")] inout float hp, Commands<Kill> kills)
{
    hp += float(kills.count());
}

// Rejected: commands are not components.
[Job("read_hit")]
[Phase("act")]
void read_hit([Field("Hit.amount")] inout float amount)
{
    amount = 0.0;
}
