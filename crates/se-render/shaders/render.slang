// Slang-Eng GPU-driven scene pass (spec 07 §6, M8a). Compiled per project against its generated
// schema.slang: the cull reads Transform and Renderable straight from the fabric mirror with the
// same generated loaders the CPU jobs use (G1), walking the mirrored page tables by id (§4.1).
//
//   cullMain           compute, one thread per instance id: frustum test of the mesh's bounding
//                      sphere, appends a Draw
//   finalizeMain       the draw count -> the meshlet-cull dispatch grid
//   meshletCullMain    compute, one thread per draw: frustum + normal-cone culling of its meshlets
//                      (<= 32 per mesh), survivors appended to `items` as (draw, meshlet)
//   finalizeItemsMain  the item count -> the mesh workgroup grid
//   meshMain           one workgroup per item, one thread per vertex (<= 64 vertices, <= 124 triangles)
//   fragMain           lambert + hemisphere ambient
//
// No task shader: on an NVIDIA RTX 4070 Ti (driver 596.49) mesh workgroups read task payload
// values the task shader never wrote, even for a 132-byte payload written by one invocation.
import fabric;
import schema;

// ---- data --------------------------------------------------------------------------------------
public struct View
{
    float4 vp[4];        // view-projection rows (reverse-Z, infinite far)
    float4 planes[5];    // left, right, bottom, top, near: dot(p.xyz, x) + p.w >= 0 inside
    float4 camera;       // xyz = eye
    float4 light;        // xyz = direction towards the light
    uint id_end;         // ids below this are walked
    uint shift;          // block shift (words)
    uint transform_l1;   // L1 page-table blocks of Transform and Renderable in the mirror
    uint renderable_l1;
    uint mesh_count;
    uint flags;          // bit 0: meshlet cone culling, bit 1: meshlet frustum culling, bit 2: instance frustum culling,
                         // bit 3: task/mesh statistics (contended atomics: tests and diagnostics)
    uint draw_capacity;
    uint cull_row;       // ids per row of the 2D cull dispatch
    float lod_scale;     // projected radius in pixels = radius * lod_scale / distance
    float lod_px;        // level l + 1 is used below lod_px / 2^l pixels (0: no LOD)
    uint item_capacity;  // (draw, meshlet) items that fit `items` and one mesh dispatch
};

public struct MeshInfo
{
    float4 sphere;       // local bounding sphere
    uint meshlet_offset;
    uint meshlet_count;  // <= 32
    uint lod_first;      // mesh-table entry of the next coarser level
    uint lod_count;      // number of coarser levels
};

public struct Meshlet
{
    float4 sphere;       // local bounding sphere
    float4 cone;         // xyz = axis, w = cutoff (cos of the cone half angle widened by 90°); w >= 1: no cone
    uint vertex_offset;  // into meshlet_vertices
    uint triangle_offset;// into meshlet_triangles (one u32 per triangle: 3 x u8 local indices)
    uint vertex_count;
    uint triangle_count;
};

public struct Vertex
{
    float3 pos;
    float3 normal;
};

public struct Draw
{
    float3 pos;
    uint mesh;
    float4 rot;
    float3 scale;
    uint color;          // rgba8 unorm
};

// indirect[0..3]: meshlet-cull grid (x, y, z) written by finalizeMain; [3..7] stats: draws culled
// by meshlet, meshlets in, meshlets drawn, triangles drawn; [7]: draws appended by the cull;
// [8..11]: mesh workgroup grid written by finalizeItemsMain; [11]: items appended by the meshlet cull
[[vk::binding(0, 0)]] StructuredBuffer<uint> fab;
[[vk::binding(1, 0)]] StructuredBuffer<View> view;
[[vk::binding(2, 0)]] StructuredBuffer<MeshInfo> meshes;
[[vk::binding(3, 0)]] StructuredBuffer<Meshlet> meshlets;
[[vk::binding(4, 0)]] StructuredBuffer<uint> meshlet_vertices;
[[vk::binding(5, 0)]] StructuredBuffer<uint> meshlet_triangles;
[[vk::binding(6, 0)]] StructuredBuffer<Vertex> vertices;
[[vk::binding(7, 0)]] RWStructuredBuffer<Draw> draws;
[[vk::binding(8, 0)]] RWStructuredBuffer<uint> indirect;
[[vk::binding(9, 0)]] RWStructuredBuffer<uint> probe_out;
[[vk::binding(10, 0)]] RWStructuredBuffer<uint2> items; // (draw, meshlet) per mesh workgroup

static const uint STAT_VISIBLE = 3u;
static const uint STAT_MESHLETS_IN = 4u;
static const uint STAT_MESHLETS_OUT = 5u;
static const uint STAT_TRIANGLES = 6u;
static const uint DRAW_COUNT = 7u;
static const uint MESH_GRID = 8u;
static const uint ITEM_COUNT = 11u;
// workgroups per grid row: devices wrap the X count at 2^16 whatever they report
static const uint GRID_ROW = 65535u;
// meshlet-cull threads per workgroup, one per draw
static const uint CULL_DRAWS = 64u;

// ---- math --------------------------------------------------------------------------------------
float3 qrot(float4 q, float3 v)
{
    float3 t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

float max3(float3 v) { return max(v.x, max(v.y, v.z)); }

bool sphere_visible(View v, float3 c, float r)
{
    [unroll]
    for (uint i = 0u; i < 5u; ++i)
    {
        if (dot(v.planes[i].xyz, c) + v.planes[i].w < -r)
            return false;
    }
    return true;
}

uint pack_rgba8(float4 c)
{
    uint4 u = uint4(saturate(c) * 255.0 + 0.5);
    return u.x | (u.y << 8) | (u.z << 16) | (u.w << 24);
}

float4 unpack_rgba8(uint c)
{
    return float4(float(c & 0xFFu), float((c >> 8) & 0xFFu), float((c >> 16) & 0xFFu), float(c >> 24)) / 255.0;
}

// ---- instance cull -----------------------------------------------------------------------------
// The test of one id; false if it is not drawn.
bool cull_one(View v, uint id, out Draw d)
{
    d.pos = float3(0.0);
    d.mesh = 0u;
    d.rot = float4(0.0);
    d.scale = float3(0.0);
    d.color = 0u;
    if (id >= v.id_end)
        return false;
    uint bw, slot;
    if (!fab_locate(fab, v.shift, v.renderable_l1, id, bw, slot))
        return false;
    Renderable r = Renderable.load(fab, bw, slot);
    if (r.mesh >= v.mesh_count)
        return false;
    if (!fab_locate(fab, v.shift, v.transform_l1, id, bw, slot))
        return false;
    Transform t = Transform.load(fab, bw, slot);
    MeshInfo m = meshes[r.mesh];
    float3 c = t.pos + qrot(t.rot, m.sphere.xyz * t.scale);
    float rad = m.sphere.w * max3(abs(t.scale));
    if ((v.flags & 4u) != 0u && !sphere_visible(v, c, rad))
        return false;
    // level of detail from the projected radius (spec 07 §6.2)
    uint mesh = r.mesh;
    float px = rad * v.lod_scale / max(length(c - v.camera.xyz), 1e-4);
    float limit = v.lod_px;
    for (uint l = 0u; l < m.lod_count && px < limit; ++l)
    {
        mesh = m.lod_first + l;
        limit *= 0.5;
    }
    d.pos = t.pos;
    d.mesh = mesh;
    d.rot = t.rot;
    d.scale = t.scale;
    d.color = pack_rgba8(r.color);
    return true;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cullMain(uint3 dtid : SV_DispatchThreadID)
{
    View v = view[0];
    Draw d;
    bool keep = cull_one(v, dtid.y * v.cull_row + dtid.x, d);
    // one append per wave, not per instance (a single hot counter serializes the atomics)
    uint n = WaveActiveCountBits(keep);
    if (n == 0u)
        return;
    uint base = 0u;
    if (WaveIsFirstLane())
        InterlockedAdd(indirect[DRAW_COUNT], n, base);
    base = WaveReadLaneFirst(base);
    uint i = base + WavePrefixCountBits(keep);
    if (keep && i < v.draw_capacity) // over the dispatch limit: finalizeMain clamps the count
        draws[i] = d;
}

// ---- grids: counts -> (x, y) workgroups in rows of GRID_ROW --------------------------------------
void write_grid(uint at, uint groups)
{
    uint x = min(groups, GRID_ROW);
    indirect[at] = x;
    indirect[at + 1u] = x == 0u ? 1u : (groups + x - 1u) / x;
    indirect[at + 2u] = 1u;
}

// draws -> meshlet-cull workgroups of CULL_DRAWS draws each
[shader("compute")]
[numthreads(1, 1, 1)]
void finalizeMain()
{
    uint n = min(indirect[DRAW_COUNT], view[0].draw_capacity);
    indirect[DRAW_COUNT] = n;
    write_grid(0u, (n + CULL_DRAWS - 1u) / CULL_DRAWS);
}

// items -> one mesh workgroup each
[shader("compute")]
[numthreads(1, 1, 1)]
void finalizeItemsMain()
{
    uint n = min(indirect[ITEM_COUNT], view[0].item_capacity);
    indirect[ITEM_COUNT] = n;
    write_grid(MESH_GRID, n);
}

// ---- mirror probe (tests) ----------------------------------------------------------------------
// probe_out[16 id ..]: flags (1 = Transform, 2 = Renderable), Transform pos/rot/scale and
// Renderable mesh/color as raw bits, loaded through the generated loaders from the mirror.
[shader("compute")]
[numthreads(64, 1, 1)]
void probeMain(uint3 dtid : SV_DispatchThreadID)
{
    View v = view[0];
    uint id = dtid.y * v.cull_row + dtid.x;
    if (id >= v.id_end)
        return;
    uint o = id * 16u;
    uint flags = 0u;
    uint bw, slot;
    if (fab_locate(fab, v.shift, v.transform_l1, id, bw, slot))
    {
        Transform t = Transform.load(fab, bw, slot);
        flags |= 1u;
        for (uint a = 0u; a < 3u; ++a)
        {
            probe_out[o + 1u + a] = asuint(t.pos[a]);
            probe_out[o + 8u + a] = asuint(t.scale[a]);
        }
        for (uint a = 0u; a < 4u; ++a)
            probe_out[o + 4u + a] = asuint(t.rot[a]);
    }
    if (fab_locate(fab, v.shift, v.renderable_l1, id, bw, slot))
    {
        Renderable r = Renderable.load(fab, bw, slot);
        flags |= 2u;
        probe_out[o + 11u] = r.mesh;
        for (uint a = 0u; a < 4u; ++a)
            probe_out[o + 12u + a] = asuint(r.color[a]);
    }
    probe_out[o] = flags;
}

// ---- meshlet culling ---------------------------------------------------------------------------
// One thread per draw: it culls its draw's meshlets (<= 32, one bit each in `keep_mask`) and
// appends the survivors to `items`. One global atomic per workgroup, none per meshlet.
groupshared uint mc_count;
groupshared uint mc_base;
groupshared uint mc_visible;
groupshared uint mc_in;

[shader("compute")]
[numthreads(CULL_DRAWS, 1, 1)]
void meshletCullMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID)
{
    uint di = (gid.y * indirect[0] + gid.x) * CULL_DRAWS + tid;
    bool valid = di < indirect[DRAW_COUNT];
    View v = view[0];
    if (tid == 0u)
    {
        mc_count = 0u;
        mc_visible = 0u;
        mc_in = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    uint count = 0u;
    uint first = 0u;
    uint keep_mask = 0u;
    if (valid)
    {
        Draw d = draws[di];
        MeshInfo m = meshes[d.mesh];
        count = m.meshlet_count;
        first = m.meshlet_offset;
        float s = max3(abs(d.scale));
        bool uniform_scale = abs(d.scale.x - d.scale.y) + abs(d.scale.y - d.scale.z) < 1e-3 * s;
        for (uint k = 0u; k < count; ++k)
        {
            Meshlet ml = meshlets[first + k];
            float3 c = d.pos + qrot(d.rot, ml.sphere.xyz * d.scale);
            float r = ml.sphere.w * s;
            bool keep = (v.flags & 2u) == 0u || sphere_visible(v, c, r);
            // normal cone (meshoptimizer convention); only under uniform scale
            if (keep && (v.flags & 1u) != 0u && ml.cone.w < 1.0 && uniform_scale)
            {
                float3 axis = qrot(d.rot, ml.cone.xyz);
                float3 to = c - v.camera.xyz;
                if (dot(to, axis) >= ml.cone.w * length(to) + r)
                    keep = false;
            }
            if (keep)
                keep_mask |= 1u << k;
        }
    }
    // this thread's slots within the workgroup, then the workgroup's slots in `items`
    uint kept = countbits(keep_mask);
    uint local = 0u;
    if (kept > 0u)
        InterlockedAdd(mc_count, kept, local);
    if (valid && (v.flags & 8u) != 0u)
    {
        InterlockedAdd(mc_visible, 1u);
        InterlockedAdd(mc_in, count);
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0u)
    {
        uint base = 0u;
        if (mc_count > 0u)
            InterlockedAdd(indirect[ITEM_COUNT], mc_count, base);
        mc_base = base;
        if ((v.flags & 8u) != 0u)
        {
            InterlockedAdd(indirect[STAT_VISIBLE], mc_visible);
            InterlockedAdd(indirect[STAT_MESHLETS_IN], mc_in);
            InterlockedAdd(indirect[STAT_MESHLETS_OUT], mc_count);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint at = mc_base + local;
    for (uint mask = keep_mask; mask != 0u; mask &= mask - 1u)
    {
        if (at < v.item_capacity) // over the dispatch limit: finalizeItemsMain clamps the count
            items[at] = uint2(di, first + firstbitlow(mask));
        at += 1u;
    }
}

// ---- mesh --------------------------------------------------------------------------------------
struct VOut
{
    float4 pos : SV_Position;
    float3 normal : NORMAL;
    float4 color : COLOR;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(64, 1, 1)]
void meshMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID, OutputVertices<VOut, 64> verts, OutputIndices<uint3, 124> tris)
{
    // the last grid row can run past the item count
    uint idx = gid.y * indirect[MESH_GRID] + gid.x;
    if (idx >= indirect[ITEM_COUNT])
    {
        SetMeshOutputCounts(0u, 0u);
        return;
    }
    uint2 item = items[idx];
    Meshlet ml = meshlets[item.y];
    Draw d = draws[item.x];
    View v = view[0];
    SetMeshOutputCounts(ml.vertex_count, ml.triangle_count);
    if (tid < ml.vertex_count)
    {
        Vertex x = vertices[meshlet_vertices[ml.vertex_offset + tid]];
        float3 w = d.pos + qrot(d.rot, x.pos * d.scale);
        float4 wp = float4(w, 1.0);
        VOut o;
        o.pos = float4(dot(v.vp[0], wp), dot(v.vp[1], wp), dot(v.vp[2], wp), dot(v.vp[3], wp));
        o.normal = qrot(d.rot, x.normal / d.scale);
        o.color = unpack_rgba8(d.color);
        verts[tid] = o;
    }
    for (uint t = tid; t < ml.triangle_count; t += 64u)
    {
        uint e = meshlet_triangles[ml.triangle_offset + t];
        tris[t] = uint3(e & 0xFFu, (e >> 8) & 0xFFu, (e >> 16) & 0xFFu);
    }
    if (tid == 0u && (v.flags & 8u) != 0u)
        InterlockedAdd(indirect[STAT_TRIANGLES], ml.triangle_count);
}

// ---- fragment ----------------------------------------------------------------------------------
[shader("fragment")]
float4 fragMain(VOut i) : SV_Target
{
    View v = view[0];
    float3 n = normalize(i.normal);
    float3 l = normalize(v.light.xyz);
    float diffuse = max(dot(n, l), 0.0);
    float hemi = 0.5 + 0.5 * n.y;
    float3 c = i.color.rgb * (0.15 + 0.15 * hemi + 0.8 * diffuse);
    return float4(c, i.color.a);
}
