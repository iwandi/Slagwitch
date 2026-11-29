// Slang-Eng GPU-driven scene pass (spec 07 §6, M8a). Compiled per project against its generated
// schema.slang: the cull reads Transform and Renderable straight from the fabric mirror with the
// same generated loaders the CPU jobs use (G1), walking the mirrored page tables by id (§4.1).
//
//   cullMain   compute, one thread per instance id: frustum test of the mesh's bounding sphere
//              and of each of its meshlet groups, one Draw per visible group (spec 07 §7)
//   taskMain   TASK_DRAWS draws per workgroup, one thread per draw: frustum + normal-cone culling
//              of the group's meshlets (<= 32), surviving meshlets go to the payload
// Geometry is read from the fabric mirror: the render module's mesh assets (Asset<T>, A0).
//   meshMain   one workgroup per meshlet, one thread per vertex (<= 64 vertices, <= 124 triangles)
//   fragMain   lambert + hemisphere ambient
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
    uint mesh_count;     // Mesh assets (valid Renderable.mesh values)
    uint flags;          // bit 0: meshlet cone culling, bit 1: meshlet frustum culling, bit 2: instance frustum culling,
                         // bit 3: task/mesh statistics (contended atomics: tests and diagnostics)
    uint draw_capacity;
    uint cull_row;       // ids per row of the 2D cull dispatch
    float lod_scale;     // projected radius in pixels = radius * lod_scale / distance
    float lod_px;        // level l + 1 is used below lod_px / 2^l pixels (0: no LOD)
    // index blocks of the mesh asset types in the mirror (Asset<T>)
    uint mesh_ix;
    uint vertex_ix;
    uint meshlet_ix;
    uint meshlet_vertex_ix;
    uint meshlet_triangle_ix;
    uint group_ix;
    uint material_ix;
};

public struct Draw
{
    float3 pos;
    uint mesh;
    float4 rot;
    float3 scale;
    uint color;          // rgba8 unorm (instance color times the material's base color)
    uint group;          // meshlet group of the mesh
};

// indirect[0..3]: task-group grid (x, y, z) written by finalizeMain; [3..7] stats: task groups
// run, meshlets in, meshlets drawn, triangles drawn; [7]: draws appended by the cull
[[vk::binding(0, 0)]] StructuredBuffer<uint> fab;
[[vk::binding(1, 0)]] StructuredBuffer<View> view;
[[vk::binding(2, 0)]] RWStructuredBuffer<Draw> draws;
[[vk::binding(3, 0)]] RWStructuredBuffer<uint> indirect;
[[vk::binding(4, 0)]] RWStructuredBuffer<uint> probe_out;

Asset<Mesh> meshes(View v) { return Asset<Mesh>(fab, v.shift, v.mesh_ix); }
Asset<MeshVertex> vertices(View v) { return Asset<MeshVertex>(fab, v.shift, v.vertex_ix); }
Asset<Meshlet> meshlets(View v) { return Asset<Meshlet>(fab, v.shift, v.meshlet_ix); }
Asset<MeshletVertex> meshlet_vertices(View v) { return Asset<MeshletVertex>(fab, v.shift, v.meshlet_vertex_ix); }
Asset<MeshletTriangle> meshlet_triangles(View v) { return Asset<MeshletTriangle>(fab, v.shift, v.meshlet_triangle_ix); }
Asset<MeshGroup> groups(View v) { return Asset<MeshGroup>(fab, v.shift, v.group_ix); }
Asset<Material> materials(View v) { return Asset<Material>(fab, v.shift, v.material_ix); }

static const uint STAT_VISIBLE = 3u;
static const uint STAT_MESHLETS_IN = 4u;
static const uint STAT_MESHLETS_OUT = 5u;
static const uint STAT_TRIANGLES = 6u;
static const uint DRAW_COUNT = 7u;
static const uint DRAWS_WANTED = 8u; // draws the cull appended before clamping (the CPU grows the buffer)
// task workgroups per grid row: devices wrap the X count at 2^16 whatever they report
static const uint TASK_ROW = 65535u;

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
// The instance test of one id: false if nothing of it is drawn; else the draw template (group 0)
// and its mesh record.
bool cull_one(View v, uint id, out Draw d, out Mesh m)
{
    d.pos = float3(0.0);
    d.mesh = 0u;
    d.rot = float4(0.0);
    d.scale = float3(0.0);
    d.color = 0u;
    d.group = 0u;
    m = Mesh.zero();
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
    m = meshes(v).get(r.mesh, 0u);
    float3 c = t.pos + qrot(t.rot, m.sphere.xyz * t.scale);
    float rad = m.sphere.w * max3(abs(t.scale));
    if ((v.flags & 4u) != 0u && !sphere_visible(v, c, rad))
        return false;
    // level of detail from the projected radius (spec 07 §6.2)
    uint mesh = r.mesh;
    float px = rad * v.lod_scale / max(length(c - v.camera.xyz), 1e-4);
    float limit = v.lod_px;
    uint lods = m.lod_count;
    uint first = m.lod_first;
    for (uint l = 0u; l < lods && px < limit; ++l)
    {
        mesh = first + l;
        limit *= 0.5;
    }
    if (mesh != r.mesh)
        m = meshes(v).get(mesh, 0u);
    float4 base = float4(1.0);
    if (m.material != 0xFFFFFFFFu)
        base = materials(v).get(m.material, 0u).base_color;
    d.pos = t.pos;
    d.mesh = mesh;
    d.rot = t.rot;
    d.scale = t.scale;
    d.color = pack_rgba8(r.color * base);
    return true;
}

// Group k of the draw's mesh is visible (instance frustum culling also culls groups).
bool group_visible(View v, Draw d, Mesh m, uint k)
{
    if ((v.flags & 4u) == 0u || m.group_count <= 1u)
        return true;
    MeshGroup g = groups(v).get(m.groups, k);
    return sphere_visible(v, d.pos + qrot(d.rot, g.sphere.xyz * d.scale), g.sphere.w * max3(abs(d.scale)));
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cullMain(uint3 dtid : SV_DispatchThreadID)
{
    View v = view[0];
    Draw d;
    Mesh m;
    bool keep = cull_one(v, dtid.y * v.cull_row + dtid.x, d, m);
    uint count = 0u;
    if (keep)
    {
        for (uint k = 0u; k < m.group_count; ++k)
            count += group_visible(v, d, m, k) ? 1u : 0u;
    }
    // one append per wave, not per instance (a single hot counter serializes the atomics)
    uint total = WaveActiveSum(count);
    if (total == 0u)
        return;
    uint base = 0u;
    if (WaveIsFirstLane())
        InterlockedAdd(indirect[DRAW_COUNT], total, base);
    base = WaveReadLaneFirst(base);
    uint i = base + WavePrefixSum(count);
    if (count == 0u)
        return;
    for (uint k = 0u; k < m.group_count; ++k)
    {
        if (!group_visible(v, d, m, k))
            continue;
        d.group = k;
        if (i < v.draw_capacity) // over the capacity: finalizeMain clamps the count
            draws[i] = d;
        i += 1u;
    }
}

// ---- task grid: draws -> (x, y) task workgroups of TASK_DRAWS draws each ------------------------
[shader("compute")]
[numthreads(1, 1, 1)]
void finalizeMain()
{
    indirect[DRAWS_WANTED] = indirect[DRAW_COUNT];
    uint n = min(indirect[DRAW_COUNT], view[0].draw_capacity);
    indirect[DRAW_COUNT] = n;
    uint groups = (n + TASK_DRAWS - 1u) / TASK_DRAWS;
    uint x = min(groups, TASK_ROW);
    indirect[0] = x;
    indirect[1] = x == 0u ? 1u : (groups + x - 1u) / x;
    indirect[2] = 1u;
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

// ---- task: meshlet culling ---------------------------------------------------------------------
// One workgroup per TASK_DRAWS draws, one thread per draw: each thread culls its draw's group of
// meshlets (<= 32) and appends the survivors as (draw in workgroup << 27 | meshlet of the mesh)
// to the payload. Few, well-filled task workgroups instead of one per instance.
static const uint TASK_DRAWS = 32u;

struct Payload
{
    uint base;
    uint items[TASK_DRAWS * 32];
};

groupshared Payload pl;
groupshared uint pl_count;

[shader("amplification")]
[numthreads(TASK_DRAWS, 1, 1)]
void taskMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID)
{
    uint base = (gid.y * indirect[0] + gid.x) * TASK_DRAWS;
    uint di = base + tid;
    bool valid = di < indirect[DRAW_COUNT];
    View v = view[0];
    if (tid == 0u)
    {
        pl_count = 0u;
        pl.base = base;
    }
    GroupMemoryBarrierWithGroupSync();
    uint count = 0u;
    uint kept = 0u;
    if (valid)
    {
        Draw d = draws[di];
        Mesh m = meshes(v).get(d.mesh, 0u);
        MeshGroup g = groups(v).get(m.groups, d.group);
        count = g.count;
        float s = max3(abs(d.scale));
        bool uniform_scale = abs(d.scale.x - d.scale.y) + abs(d.scale.y - d.scale.z) < 1e-3 * s;
        Asset<Meshlet> mls = meshlets(v);
        for (uint k = 0u; k < count; ++k)
        {
            uint mi = g.first + k;
            Meshlet ml = mls.get(m.meshlets, mi);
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
            {
                uint at;
                InterlockedAdd(pl_count, 1u, at);
                pl.items[at] = (tid << 27) | mi;
                kept += 1u;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint n = pl_count;
    if ((v.flags & 8u) != 0u)
    {
        uint vis = WaveActiveCountBits(valid);
        uint cin = WaveActiveSum(count);
        uint cout = WaveActiveSum(kept);
        if (WaveIsFirstLane())
        {
            InterlockedAdd(indirect[STAT_VISIBLE], vis);
            InterlockedAdd(indirect[STAT_MESHLETS_IN], cin);
            InterlockedAdd(indirect[STAT_MESHLETS_OUT], cout);
        }
    }
    DispatchMesh(n, 1, 1, pl);
}

// ---- mesh --------------------------------------------------------------------------------------
struct VOut
{
    float4 pos : SV_Position;
    float3 normal : NORMAL;
    float4 color : COLOR;
    float2 uv : TEXCOORD0;
};

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(64, 1, 1)]
void meshMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID, in payload Payload p, OutputVertices<VOut, 64> verts, OutputIndices<uint3, 124> tris)
{
    uint item = p.items[gid.x];
    Draw d = draws[p.base + (item >> 27)];
    View v = view[0];
    Mesh m = meshes(v).get(d.mesh, 0u);
    Meshlet ml = meshlets(v).get(m.meshlets, item & 0x7FFFFFFu);
    SetMeshOutputCounts(ml.vertex_count, ml.triangle_count);
    if (tid < ml.vertex_count)
    {
        MeshVertex x = vertices(v).get(m.vertices, meshlet_vertices(v).get(m.meshlet_vertices, ml.vertex_offset + tid).v);
        float3 w = d.pos + qrot(d.rot, x.pos * d.scale);
        float4 wp = float4(w, 1.0);
        VOut o;
        o.pos = float4(dot(v.vp[0], wp), dot(v.vp[1], wp), dot(v.vp[2], wp), dot(v.vp[3], wp));
        o.normal = qrot(d.rot, x.normal / d.scale);
        o.color = unpack_rgba8(d.color);
        o.uv = x.uv;
        verts[tid] = o;
    }
    Asset<MeshletTriangle> mt = meshlet_triangles(v);
    for (uint t = tid; t < ml.triangle_count; t += 64u)
    {
        uint e = mt.get(m.meshlet_triangles, ml.triangle_offset + t).t;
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
