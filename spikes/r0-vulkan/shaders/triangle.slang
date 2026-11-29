// Spike R0: hot-reloadable triangle. Edit and save while the app runs.

struct PushConstants
{
    float time;
    float aspect;
};

[vk::push_constant]
ConstantBuffer<PushConstants> pc;

struct VsOut
{
    float4 pos : SV_Position;
    float3 color : COLOR0;
};

[shader("vertex")]
VsOut vsMain(uint vid : SV_VertexID)
{
    float2 p[3] = { float2(0.0, -0.6), float2(0.6, 0.5), float2(-0.6, 0.5) };
    float3 c[3] = { float3(1.0, 0.25, 0.2), float3(0.2, 1.0, 0.35), float3(0.25, 0.45, 1.0) };
    float s = sin(pc.time * 0.8);
    float k = cos(pc.time * 0.8);
    float2 q = float2(p[vid].x * k - p[vid].y * s, p[vid].x * s + p[vid].y * k);
    VsOut o;
    o.pos = float4(q.x / pc.aspect, q.y, 0.0, 1.0);
    o.color = c[vid];
    return o;
}

[shader("fragment")]
float4 psMain(VsOut i) : SV_Target
{
    return float4(i.color, 1.0);
}
