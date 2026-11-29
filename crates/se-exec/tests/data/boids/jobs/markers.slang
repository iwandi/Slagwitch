// M6b: box queries over a 2D domain with a fine grid (binary-search rows).
import fabric;
import schema;

[Job("count")]
[Phase("steer")]
void count_hits([Field("Ui.origin")] float2 at, [Field("Hits.n")] out uint n, Region_ui near, float half)
{
    n = 0u;
    Query_ui q = near.box(at - half, at + half);
    uint k;
    while (q.next(k))
        n += 1u;
}

// M6c: the three nearest other markers within 40 units.
[Job("nearest3")]
[Phase("steer")]
void nearest3([Field("Ui.origin")] float2 at, [InstanceId] uint id, [Component("Near")] out Near nr, Region_ui near)
{
    Nearest_ui q = near.nearest(at, 3u, 40.0, id);
    nr.n = q.count();
    nr.a = q.count() > 0u ? near.id(q.entry(0u)) : 0xFFFFFFFFu;
    nr.b = q.count() > 1u ? near.id(q.entry(1u)) : 0xFFFFFFFFu;
    nr.c = q.count() > 2u ? near.id(q.entry(2u)) : 0xFFFFFFFFu;
}
