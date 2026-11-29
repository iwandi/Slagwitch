// Spike S1: Slang CPU ABI probe kernels.
// Goal: confirm how entry-point params, structured buffers, vector types and
// group ranges are laid out when Slang compiles compute shaders for the CPU.

struct Frame
{
    float dt;
    uint  count;   // valid slots in this batch; threads >= count early-out
};

// Global uniform: checks what lands in the `globalParams` pointer.
uniform float g_scale;

// --- 1. SoA integrate: two float3 columns + a uniform struct -----------------
[shader("compute")]
[numthreads(64, 1, 1)]
void integrate(uint3 tid : SV_DispatchThreadID,
               uniform RWStructuredBuffer<float3> pos,
               uniform StructuredBuffer<float3>   vel,
               uniform Frame                      frame)
{
    uint i = tid.x;
    if (i >= frame.count)
        return;
    pos[i] = pos[i] + vel[i] * (frame.dt * g_scale);
}

// --- 2. AoS: a component struct in one buffer ---------------------------------
struct Transform
{
    float3 pos;
    float4 rot;
};

[shader("compute")]
[numthreads(64, 1, 1)]
void aos_touch(uint3 tid : SV_DispatchThreadID,
               uniform RWStructuredBuffer<Transform> xf,
               uniform uint count)
{
    uint i = tid.x;
    if (i >= count)
        return;
    Transform t = xf[i];
    t.pos += float3(1.0, 2.0, 3.0);
    t.rot = t.rot.wxyz;               // rotate lanes so every field is touched
    xf[i] = t;
}

// --- 3. Layout probe: what Slang itself believes about sizes -------------------
[shader("compute")]
[numthreads(1, 1, 1)]
void layout_probe(uniform RWStructuredBuffer<uint> outp)
{
    outp[0] = sizeof(float3);
    outp[1] = alignof(float3);
    outp[2] = sizeof(float4);
    outp[3] = alignof(float4);
    outp[4] = sizeof(Transform);
    outp[5] = alignof(Transform);
    outp[6] = sizeof(Frame);
    // structured buffer count as seen by the kernel
    uint n, stride;
    outp.GetDimensions(n, stride);
    outp[7] = n;
    outp[8] = stride;
}

// --- 4. Group id probe: records SV_DispatchThreadID and SV_GroupID -------------
[shader("compute")]
[numthreads(64, 1, 1)]
void id_probe(uint3 tid : SV_DispatchThreadID,
              uint3 gid : SV_GroupID,
              uint3 lid : SV_GroupThreadID,
              uniform RWStructuredBuffer<uint4> outp)
{
    uint i = tid.x;
    uint n, stride;
    outp.GetDimensions(n, stride);
    if (i >= n)
        return;
    outp[i] = uint4(tid.x, gid.x, lid.x, 0xC0FFEEu);
}
