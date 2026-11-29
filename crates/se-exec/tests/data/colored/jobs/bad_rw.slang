import fabric;
import schema;
// RWLookup without [Colored]: a build error
[Job("bad")]
[Phase("solve")]
void bad([Field("Link.a")] uint64_t a, RWLookup<Mass> m)
{
    Mass v;
    if (m.get(a, v))
        m.set(a, v);
}
