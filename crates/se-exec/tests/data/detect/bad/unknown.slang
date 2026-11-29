import fabric;
import schema;

[Job("watch")]
[Phase("detect")]
[Changed("Health.armor")]
void watch([Field("Checks.n")] inout uint n)
{
    n += 1u;
}
