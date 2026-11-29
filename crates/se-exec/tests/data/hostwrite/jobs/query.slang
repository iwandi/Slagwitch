// G0: Transform.pos is written only by the host; the query and the detector read it.
import fabric;
import schema;

[Job("near")]
[Phase("query")]
void near([Field("Transform.pos")] float3 pos, [Field("Near.n")] out uint n, [InstanceId] uint id, Region_world world)
{
    n = 0u;
    Query_world q = world.sphere(pos, 4.0);
    uint k;
    while (q.next(k))
    {
        if (world.id(k) != id && length(world.Transform_pos(k) - pos) <= 4.0)
            n += 1u;
    }
}

[Job("seen")]
[Phase("query")]
[Changed("Transform.pos")]
void seen([Field("Seen.n")] inout uint n)
{
    n += 1u;
}
