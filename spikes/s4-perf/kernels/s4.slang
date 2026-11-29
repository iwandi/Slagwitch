// Spike S4: kernel shapes for CPU throughput.
// All variants compute pos += vel * dt over `count` slots.

struct Frame { float dt; uint count; };

// ---------------------------------------------------------------------------
// A. per-thread (the S1 / spec model): numthreads(64), one slot per thread
// ---------------------------------------------------------------------------
[shader("compute")]
[numthreads(64, 1, 1)]
void aos_thread(uint3 tid : SV_DispatchThreadID,
                uniform RWStructuredBuffer<float3> pos,
                uniform StructuredBuffer<float3>   vel,
                uniform Frame frame)
{
    uint i = tid.x;
    if (i >= frame.count) return;
    pos[i] = pos[i] + vel[i] * frame.dt;
}

// ---------------------------------------------------------------------------
// B. batch loop: one "thread" per batch, the loop lives inside the kernel
// ---------------------------------------------------------------------------
[shader("compute")]
[numthreads(1, 1, 1)]
void aos_loop(uniform RWStructuredBuffer<float3> pos,
              uniform StructuredBuffer<float3>   vel,
              uniform Frame frame)
{
    for (uint i = 0; i < frame.count; ++i)
        pos[i] = pos[i] + vel[i] * frame.dt;
}

// ---------------------------------------------------------------------------
// C. batch loop with locals: hoist buffers + uniforms out of the param block
//    (tests whether aliasing with the param block blocks vectorization)
// ---------------------------------------------------------------------------
[shader("compute")]
[numthreads(1, 1, 1)]
void aos_loop_local(uniform RWStructuredBuffer<float3> pos,
                    uniform StructuredBuffer<float3>   vel,
                    uniform Frame frame)
{
    RWStructuredBuffer<float3> p = pos;
    StructuredBuffer<float3>   v = vel;
    float dt = frame.dt;
    uint n = frame.count;
    for (uint i = 0; i < n; ++i)
        p[i] = p[i] + v[i] * dt;
}

// ---------------------------------------------------------------------------
// D. SoA scalar columns (x, y, z separate): SIMD across instances
// ---------------------------------------------------------------------------
[shader("compute")]
[numthreads(64, 1, 1)]
void soa_thread(uint3 tid : SV_DispatchThreadID,
                uniform RWStructuredBuffer<float> px, uniform RWStructuredBuffer<float> py, uniform RWStructuredBuffer<float> pz,
                uniform StructuredBuffer<float>   vx, uniform StructuredBuffer<float>   vy, uniform StructuredBuffer<float>   vz,
                uniform Frame frame)
{
    uint i = tid.x;
    if (i >= frame.count) return;
    px[i] = px[i] + vx[i] * frame.dt;
    py[i] = py[i] + vy[i] * frame.dt;
    pz[i] = pz[i] + vz[i] * frame.dt;
}

[shader("compute")]
[numthreads(1, 1, 1)]
void soa_loop_local(uniform RWStructuredBuffer<float> px, uniform RWStructuredBuffer<float> py, uniform RWStructuredBuffer<float> pz,
                    uniform StructuredBuffer<float>   vx, uniform StructuredBuffer<float>   vy, uniform StructuredBuffer<float>   vz,
                    uniform Frame frame)
{
    RWStructuredBuffer<float> a = px; RWStructuredBuffer<float> b = py; RWStructuredBuffer<float> c = pz;
    StructuredBuffer<float>   x = vx; StructuredBuffer<float>   y = vy; StructuredBuffer<float>   z = vz;
    float dt = frame.dt;
    uint n = frame.count;
    for (uint i = 0; i < n; ++i)
    {
        a[i] = a[i] + x[i] * dt;
        b[i] = b[i] + y[i] * dt;
        c[i] = c[i] + z[i] * dt;
    }
}

// ---------------------------------------------------------------------------
// E/F/G. raw pointers (Slang CPU/CUDA/SPIR-V pointer support). Pointer values can
//        live in locals, so the compiler no longer has to reload them through the
//        param block after every store.
// ---------------------------------------------------------------------------
[shader("compute")]
[numthreads(1, 1, 1)]
void aos_ptr_loop(uniform float3* pos, uniform float3* vel, uniform Frame frame)
{
    float3* p = pos;
    float3* v = vel;
    float dt = frame.dt;
    uint n = frame.count;
    for (uint i = 0; i < n; ++i)
        p[i] = p[i] + v[i] * dt;
}

[shader("compute")]
[numthreads(1, 1, 1)]
void soa_ptr_loop(uniform float* px, uniform float* py, uniform float* pz,
                  uniform float* vx, uniform float* vy, uniform float* vz,
                  uniform Frame frame)
{
    float* a = px; float* b = py; float* c = pz;
    float* x = vx; float* y = vy; float* z = vz;
    float dt = frame.dt;
    uint n = frame.count;
    for (uint i = 0; i < n; ++i)
    {
        a[i] = a[i] + x[i] * dt;
        b[i] = b[i] + y[i] * dt;
        c[i] = c[i] + z[i] * dt;
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void aos_ptr_thread(uint3 tid : SV_DispatchThreadID, uniform float3* pos, uniform float3* vel, uniform Frame frame)
{
    uint i = tid.x;
    if (i >= frame.count) return;
    pos[i] = pos[i] + vel[i] * frame.dt;
}

// ---------------------------------------------------------------------------
// H/I. batch loop in a [noinline] body: buffers arrive as *function arguments*,
//      which are true locals in C++, so nothing is reloaded through the param block.
//      Keeps the StructuredBuffer ABI (S1) unchanged.
// ---------------------------------------------------------------------------
[noinline]
void aos_body(RWStructuredBuffer<float3> p, StructuredBuffer<float3> v, float dt, uint n)
{
    for (uint i = 0; i < n; ++i)
        p[i] = p[i] + v[i] * dt;
}

[shader("compute")]
[numthreads(1, 1, 1)]
void aos_loop_fn(uniform RWStructuredBuffer<float3> pos, uniform StructuredBuffer<float3> vel, uniform Frame frame)
{
    aos_body(pos, vel, frame.dt, frame.count);
}

[noinline]
void soa_body(RWStructuredBuffer<float> a, RWStructuredBuffer<float> b, RWStructuredBuffer<float> c,
              StructuredBuffer<float> x, StructuredBuffer<float> y, StructuredBuffer<float> z, float dt, uint n)
{
    for (uint i = 0; i < n; ++i)
    {
        a[i] = a[i] + x[i] * dt;
        b[i] = b[i] + y[i] * dt;
        c[i] = c[i] + z[i] * dt;
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void soa_loop_fn(uniform RWStructuredBuffer<float> px, uniform RWStructuredBuffer<float> py, uniform RWStructuredBuffer<float> pz,
                 uniform StructuredBuffer<float>   vx, uniform StructuredBuffer<float>   vy, uniform StructuredBuffer<float>   vz,
                 uniform Frame frame)
{
    soa_body(px, py, pz, vx, vy, vz, frame.dt, frame.count);
}

// ---------------------------------------------------------------------------
// K. ENGINE SHAPE: what fabric.slang + codegen would produce.
//    - storage: vector fields split into scalar lane columns (pos.x, pos.y, pos.z)
//    - view:    presents float3 to user code (get/set gather/scatter the lanes)
//    - user:    writes a per-slot function, no loop, no thread ids
//    - codegen: [noinline] batch loop taking views by value + numthreads(1) entry
// ---------------------------------------------------------------------------
struct LanesIn3  { StructuredBuffer<float>   x; StructuredBuffer<float>   y; StructuredBuffer<float>   z;
                   float3 get(uint i) { return float3(x[i], y[i], z[i]); } };
struct LanesOut3 { RWStructuredBuffer<float> x; RWStructuredBuffer<float> y; RWStructuredBuffer<float> z;
                   float3 get(uint i) { return float3(x[i], y[i], z[i]); }
                   void set(uint i, float3 v) { x[i] = v.x; y[i] = v.y; z[i] = v.z; } };

// --- user code ---
void integrate_slot(uint i, LanesOut3 pos, LanesIn3 vel, float dt)
{
    pos.set(i, pos.get(i) + vel.get(i) * dt);
}

// --- generated ---
[noinline]
void integrate_batch(LanesOut3 pos, LanesIn3 vel, float dt, uint n)
{
    for (uint i = 0; i < n; ++i)
        integrate_slot(i, pos, vel, dt);
}

[shader("compute")]
[numthreads(1, 1, 1)]
void engine_lanes(uniform LanesOut3 pos, uniform LanesIn3 vel, uniform Frame frame)
{
    integrate_batch(pos, vel, frame.dt, frame.count);
}

// K2. Same as K, but codegen FLATTENS view structs into separate buffer arguments
//     (Slang passes resource-bearing structs by pointer into the param block, which
//     brings the aliasing back; single buffers are passed by value).
[noinline]
void integrate_batch_flat(RWStructuredBuffer<float> px, RWStructuredBuffer<float> py, RWStructuredBuffer<float> pz,
                          StructuredBuffer<float> vx, StructuredBuffer<float> vy, StructuredBuffer<float> vz,
                          float dt, uint n)
{
    LanesOut3 pos = { px, py, pz };
    LanesIn3  vel = { vx, vy, vz };
    for (uint i = 0; i < n; ++i)
        integrate_slot(i, pos, vel, dt);
}

[shader("compute")]
[numthreads(1, 1, 1)]
void engine_lanes_flat(uniform LanesOut3 pos, uniform LanesIn3 vel, uniform Frame frame)
{
    integrate_batch_flat(pos.x, pos.y, pos.z, vel.x, vel.y, vel.z, frame.dt, frame.count);
}

// ---------------------------------------------------------------------------
// L. VALUE MODEL: user writes a pure function over component VALUES (inout = written);
//    codegen emits the batch loop that loads lanes, calls it, stores lanes back.
//    No view structs inside the loop -> nothing for MSVC to alias.
// ---------------------------------------------------------------------------
// --- user code ---
void integrate_value(inout float3 pos, float3 vel, float dt)
{
    pos = pos + vel * dt;
}

// --- generated: SoA lane columns ---
[noinline]
void integrate_value_batch(RWStructuredBuffer<float> px, RWStructuredBuffer<float> py, RWStructuredBuffer<float> pz,
                           StructuredBuffer<float> vx, StructuredBuffer<float> vy, StructuredBuffer<float> vz,
                           float dt, uint n)
{
    for (uint i = 0; i < n; ++i)
    {
        float3 pos = float3(px[i], py[i], pz[i]);
        float3 vel = float3(vx[i], vy[i], vz[i]);
        integrate_value(pos, vel, dt);
        px[i] = pos.x; py[i] = pos.y; pz[i] = pos.z;
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void engine_value_lanes(uniform LanesOut3 pos, uniform LanesIn3 vel, uniform Frame frame)
{
    integrate_value_batch(pos.x, pos.y, pos.z, vel.x, vel.y, vel.z, frame.dt, frame.count);
}

// --- generated: AoS float3 column (value model over H shape) ---
[noinline]
void integrate_value_batch_aos(RWStructuredBuffer<float3> p, StructuredBuffer<float3> v, float dt, uint n)
{
    for (uint i = 0; i < n; ++i)
    {
        float3 pos = p[i];
        integrate_value(pos, v[i], dt);
        p[i] = pos;
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void engine_value_aos(uniform RWStructuredBuffer<float3> pos, uniform StructuredBuffer<float3> vel, uniform Frame frame)
{
    integrate_value_batch_aos(pos, vel, frame.dt, frame.count);
}
