import fabric;
import schema;
// writes a [Colored] field of relax: a solve error
[Job("retarget")]
[Phase("prep")]
void retarget([Field("Link.a")] inout uint64_t a)
{
    a = a;
}
