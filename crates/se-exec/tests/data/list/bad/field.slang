import fabric;
import schema;

// Rejected: Buffs is LookupN, so a single-value [Field] cannot bind it.
[Job("peek")]
[Phase("simulate")]
void peek([Field("Buffs.t")] inout float t)
{
    t = 0.0;
}
