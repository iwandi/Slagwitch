// GPU jobs (spec 12 W1): a value from mirrored fields, a lookup through a link, a uniform and the
// engine view; a later phase doubles it into a second GPU-resident component.
import fabric;
import schema;

[GpuJob("compute_out")]
[Phase("a")]
void compute_out([Field("Transform.pos")] float3 pos, [Field("Seed.k")] float k, [Field("Link.to")] uint64_t to, [InstanceId] uint id,
                 Lookup<Transform> xf, float gain, GpuView view, [Field("Out.value")] out float4 value)
{
    Transform t;
    float3 other = xf.get(to, t) ? t.pos : float3(0.0);
    value = float4(pos * k * gain + other, float(id) + view.screen.x);
}

[GpuJob("double_out")]
[Phase("b")]
[With("Seed")]
void double_out([Field("Out.value")] float4 value, [Field("Out2.n")] inout uint n, [Field("Out2.v")] out float4 v)
{
    v = value * 2.0;
    n += 1u;
}
