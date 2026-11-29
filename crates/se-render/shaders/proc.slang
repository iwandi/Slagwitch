// Slang-Eng procedural renderables (spec 12 §4). Compiled per project against its schema.slang
// when the schema has `Procedural { shape, segments, params }`. Shapes are generated in the mesh
// shader from their parameters every frame: no mesh assets.
//
//   procCullMain      compute, one thread per id of the pages holding Procedural: frustum test of
//                     the shape's bounding sphere, level of detail (segments halved while small on
//                     screen), one (instance, tile) item per tile, appended per wave
//   procFinalizeMain  the item count -> the mesh workgroup grid
//   procMeshMain      one workgroup per tile: smooth patches in tiles of up to 7 x 7 quads (shared
//                     vertices), flat patches in tiles of up to 16 quads (4 vertices each)
//   procFragMain      the scene's lighting
//
// A shape is a few patches: BOX one flat patch (6 faces); SPHERE, TORUS one smooth patch; FRUSTUM
// side, top and bottom (smooth); PRISM flat sides, top and bottom caps (smooth fans).
import fabric;
import schema;

public struct ProcView
{
    float4 vp[4];
    float4 planes[5];
    float4 camera;
    float4 light;
    uint shift;
    uint transform_l1;
    uint renderable_l1;
    uint proc_l1;
    uint proc_col;       // GPU column of Procedural (first word), 0xFFFFFFFF: mirrored
    uint proc_words;     // words per id in that column
    uint page_count;     // pages holding Procedural, listed after the view
    uint item_capacity;
    float lod_scale;     // projected radius in pixels = radius * lod_scale / distance
    float lod_px;        // segments halve below lod_px / 2^l pixels (0: no LOD)
    uint flags;          // bit 0: count triangles
    uint pad;
};
static const uint PROC_VIEW_WORDS = 56u;

static const uint SHAPE_BOX = 0u;
static const uint SHAPE_SPHERE = 1u;
static const uint SHAPE_TORUS = 2u;
static const uint SHAPE_FRUSTUM = 3u;
static const uint SHAPE_PRISM = 4u;

// proc_args: [0..3] mesh grid, [3] items, [4] items wanted, [5] triangles
static const uint PA_GRID = 0u;
static const uint PA_ITEMS = 3u;
static const uint PA_WANTED = 4u;
static const uint PA_TRIS = 5u;
static const uint GRID_ROW = 65535u;
static const uint SMOOTH_TILE = 7u;   // quads per side of a smooth tile
static const uint FLAT_TILE = 16u;    // quads of a flat tile

[[vk::binding(0, 0)]] StructuredBuffer<uint> fab;
[[vk::binding(10, 0)]] StructuredBuffer<ProcView> proc_view;
[[vk::binding(10, 0)]] StructuredBuffer<uint> proc_pages;
[[vk::binding(11, 0)]] RWStructuredBuffer<uint2> proc_items;   // (id, tile | segments << 16)
[[vk::binding(12, 0)]] RWStructuredBuffer<uint> proc_args;
[[vk::binding(13, 0)]] StructuredBuffer<uint> gcol;

static const float PI = 3.14159265;
static const float TAU = 6.2831853;

float3 qrot(float4 q, float3 v)
{
    float3 t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}

float max3(float3 v) { return max(v.x, max(v.y, v.z)); }

bool load_proc(ProcView v, uint id, out Procedural p)
{
    uint bw, slot;
    p = Procedural.zero();
    if (!fab_locate(fab, v.shift, v.proc_l1, id, bw, slot))
        return false;
    if (v.proc_col != 0xFFFFFFFFu)
        p = Procedural.load_c(gcol, v.proc_col + id * v.proc_words, 0u);
    else
        p = Procedural.load(fab, bw, slot);
    return true;
}

// ---- shapes ------------------------------------------------------------------------------------
struct Patch
{
    uint nu;
    uint nv;
    bool flat;
};

uint patch_count(uint shape)
{
    if (shape == SHAPE_FRUSTUM || shape == SHAPE_PRISM)
        return 3u;
    return 1u;
}

// outline vertices of a prism: `seg` points, doubled for a star
uint prism_n(float4 pr, uint seg) { return abs(pr.y - pr.x) > 1e-6 ? 2u * seg : seg; }

Patch patch_of(uint shape, float4 pr, uint seg, uint p)
{
    Patch r;
    r.flat = false;
    r.nu = seg;
    r.nv = 1u;
    if (shape == SHAPE_BOX)
    {
        r.nu = 6u;
        r.flat = true;
    }
    else if (shape == SHAPE_SPHERE)
        r.nv = max(seg / 2u, 2u);
    else if (shape == SHAPE_TORUS)
        r.nv = max(seg / 2u, 3u);
    else if (shape == SHAPE_PRISM)
    {
        r.nu = prism_n(pr, seg);
        r.flat = p == 0u;
    }
    return r;
}

uint patch_tiles(Patch pt)
{
    if (pt.flat)
        return (pt.nu * pt.nv + FLAT_TILE - 1u) / FLAT_TILE;
    return ((pt.nu + SMOOTH_TILE - 1u) / SMOOTH_TILE) * ((pt.nv + SMOOTH_TILE - 1u) / SMOOTH_TILE);
}

uint tile_count(uint shape, float4 pr, uint seg)
{
    uint n = 0u;
    for (uint p = 0u; p < patch_count(shape); ++p)
        n += patch_tiles(patch_of(shape, pr, seg, p));
    return n;
}

float bound_radius(uint shape, float4 pr)
{
    if (shape == SHAPE_BOX)
        return length(pr.xyz);
    if (shape == SHAPE_SPHERE)
        return pr.x;
    if (shape == SHAPE_TORUS)
        return pr.x + pr.y;
    if (shape == SHAPE_FRUSTUM)
        return length(float2(max(pr.x, pr.y), 0.5 * pr.z));
    return length(float2(max(pr.x, pr.y), 0.5 * pr.z)); // prism
}

uint min_segments(uint shape) { return shape == SHAPE_PRISM ? 0xFFFFu : 6u; }

float2 prism_outline(float4 pr, uint seg, uint k)
{
    uint n = prism_n(pr, seg);
    k = k % n;
    bool star = n != seg;
    float r = (star && (k & 1u) != 0u) ? pr.y : pr.x;
    float a = TAU * float(k) / float(n) + ((star && (k & 1u) != 0u) ? pr.w : 0.0);
    return float2(r * sin(a), r * cos(a)); // x, z: the first point on +Z
}

// A smooth patch's vertex (iu, iv) of its grid.
void surface(uint shape, float4 pr, uint seg, uint p, uint iu, uint iv, Patch pt, out float3 pos, out float3 nrm)
{
    float u = float(iu) / float(pt.nu);
    float v = float(iv) / float(pt.nv);
    pos = float3(0.0);
    nrm = float3(0.0, 1.0, 0.0);
    if (shape == SHAPE_SPHERE)
    {
        float th = PI * v, ph = TAU * u;
        nrm = float3(sin(th) * cos(ph), cos(th), sin(th) * sin(ph));
        pos = nrm * pr.x;
    }
    else if (shape == SHAPE_TORUS)
    {
        float ph = TAU * u, th = TAU * v;
        nrm = float3(cos(th) * cos(ph), sin(th), cos(th) * sin(ph));
        pos = float3((pr.x + pr.y * cos(th)) * cos(ph), pr.y * sin(th), (pr.x + pr.y * cos(th)) * sin(ph));
    }
    else if (shape == SHAPE_FRUSTUM)
    {
        float ph = TAU * u;
        float2 dir = float2(cos(ph), sin(ph));
        float h = 0.5 * pr.z;
        if (p == 0u)
        {
            float r = lerp(pr.x, pr.y, v);
            pos = float3(dir.x * r, lerp(-h, h, v), dir.y * r);
            nrm = normalize(float3(dir.x, (pr.x - pr.y) / max(pr.z, 1e-6), dir.y));
        }
        else
        {
            // caps: center (v = 0) to rim (v = 1)
            bool top = p == 1u;
            float r = (top ? pr.y : pr.x) * v;
            pos = float3(dir.x * r, top ? h : -h, dir.y * r);
            nrm = float3(0.0, top ? 1.0 : -1.0, 0.0);
        }
    }
    else if (shape == SHAPE_PRISM)
    {
        bool top = p == 1u;
        float2 o = prism_outline(pr, seg, iu) * v;
        pos = float3(o.x, top ? 0.5 * pr.z : -0.5 * pr.z, o.y);
        nrm = float3(0.0, top ? 1.0 : -1.0, 0.0);
    }
}

// Corner c (0..3, around) of quad q of a flat patch.
float3 flat_corner(uint shape, float4 pr, uint seg, uint q, uint c)
{
    if (shape == SHAPE_BOX)
    {
        // face q: normal axis q / 2, sign; corners around it
        uint ax = q >> 1;
        float s = (q & 1u) != 0u ? -1.0 : 1.0;
        float2 uv = float2(c == 1u || c == 2u ? 1.0 : -1.0, c >= 2u ? 1.0 : -1.0);
        float3 p = float3(0.0);
        p[ax] = s;
        p[(ax + 1u) % 3u] = uv.x;
        p[(ax + 2u) % 3u] = uv.y;
        return p * pr.xyz;
    }
    // prism side q: outline k = q .. q + 1, top then bottom
    float2 o = prism_outline(pr, seg, c == 0u || c == 3u ? q : q + 1u);
    float y = c < 2u ? 0.5 * pr.z : -0.5 * pr.z;
    return float3(o.x, y, o.y);
}

// Away from the solid: the face center for a box, the outline edge's outer side for a prism (the
// outline runs clockwise in x, z).
float3 flat_outward(uint shape, float4 pr, uint seg, uint q)
{
    float3 c0 = flat_corner(shape, pr, seg, q, 0u);
    float3 c1 = flat_corner(shape, pr, seg, q, 1u);
    if (shape == SHAPE_BOX)
        return 0.5 * (c0 + flat_corner(shape, pr, seg, q, 2u));
    return float3(-(c1.z - c0.z), 0.0, c1.x - c0.x);
}

// ---- cull --------------------------------------------------------------------------------------
bool sphere_visible(ProcView v, float3 c, float r)
{
    [unroll]
    for (uint i = 0u; i < 5u; ++i)
    {
        if (dot(v.planes[i].xyz, c) + v.planes[i].w < -r)
            return false;
    }
    return true;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void procCullMain(uint3 dtid : SV_DispatchThreadID)
{
    ProcView v = proc_view[0];
    uint k = dtid.x >> 8;
    uint count = 0u;
    uint id = 0u;
    uint seg = 0u;
    if (k < v.page_count)
    {
        id = (proc_pages[PROC_VIEW_WORDS + k] << 8) | (dtid.x & 255u);
        Procedural p;
        uint bw, slot;
        if (load_proc(v, id, p) && fab_locate(fab, v.shift, v.transform_l1, id, bw, slot) && p.shape <= SHAPE_PRISM)
        {
            Transform t = Transform.load(fab, bw, slot);
            float rad = bound_radius(p.shape, p.params) * max3(abs(t.scale));
            if (sphere_visible(v, t.pos, rad) && fab_locate(fab, v.shift, v.renderable_l1, id, bw, slot))
            {
                seg = clamp(p.segments, 3u, 4096u);
                if (v.lod_px > 0.0)
                {
                    float px = rad * v.lod_scale / max(length(t.pos - v.camera.xyz), 1e-4);
                    float limit = v.lod_px;
                    uint lo = min(min_segments(p.shape), seg);
                    while (px < limit && seg / 2u >= lo)
                    {
                        seg /= 2u;
                        limit *= 0.5;
                    }
                }
                count = tile_count(p.shape, p.params, seg);
            }
        }
    }
    uint total = WaveActiveSum(count);
    if (total == 0u)
        return;
    uint base = 0u;
    if (WaveIsFirstLane())
        InterlockedAdd(proc_args[PA_WANTED], total, base);
    base = WaveReadLaneFirst(base);
    uint at = base + WavePrefixSum(count);
    for (uint t = 0u; t < count; ++t)
    {
        if (at + t < v.item_capacity)
            proc_items[at + t] = uint2(id, t | (seg << 16));
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void procFinalizeMain()
{
    uint n = min(proc_args[PA_WANTED], proc_view[0].item_capacity);
    proc_args[PA_ITEMS] = n;
    uint x = min(n, GRID_ROW);
    proc_args[PA_GRID] = x;
    proc_args[PA_GRID + 1u] = x == 0u ? 1u : (n + x - 1u) / x;
    proc_args[PA_GRID + 2u] = 1u;
}

// ---- mesh --------------------------------------------------------------------------------------
struct VOut
{
    float4 pos : SV_Position;
    float3 normal : NORMAL;
    float4 color : COLOR;
};

struct TileRef
{
    uint patch;
    Patch pt;
    uint local;   // tile within the patch
};

TileRef find_tile(uint shape, float4 pr, uint seg, uint tile)
{
    TileRef r;
    r.patch = 0u;
    r.local = tile;
    r.pt = patch_of(shape, pr, seg, 0u);
    for (uint p = 0u; p < patch_count(shape); ++p)
    {
        Patch pt = patch_of(shape, pr, seg, p);
        uint n = patch_tiles(pt);
        if (r.local < n)
        {
            r.patch = p;
            r.pt = pt;
            return r;
        }
        r.local -= n;
    }
    return r;
}

float4 project(ProcView v, float3 w)
{
    float4 wp = float4(w, 1.0);
    return float4(dot(v.vp[0], wp), dot(v.vp[1], wp), dot(v.vp[2], wp), dot(v.vp[3], wp));
}

[shader("mesh")]
[outputtopology("triangle")]
[numthreads(64, 1, 1)]
void procMeshMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID, OutputVertices<VOut, 64> verts, OutputIndices<uint3, 124> tris)
{
    uint idx = gid.y * proc_args[PA_GRID] + gid.x;
    if (idx >= proc_args[PA_ITEMS])
    {
        SetMeshOutputCounts(0u, 0u);
        return;
    }
    ProcView v = proc_view[0];
    uint2 item = proc_items[idx];
    uint id = item.x;
    uint tile = item.y & 0xFFFFu;
    uint seg = item.y >> 16;
    Procedural p;
    load_proc(v, id, p);
    uint bw, slot;
    fab_locate(fab, v.shift, v.transform_l1, id, bw, slot);
    Transform t = Transform.load(fab, bw, slot);
    fab_locate(fab, v.shift, v.renderable_l1, id, bw, slot);
    float4 color = Renderable.load(fab, bw, slot).color;
    TileRef tr = find_tile(p.shape, p.params, seg, tile);
    uint ntri = 0u;
    if (tr.pt.flat)
    {
        uint q0 = tr.local * FLAT_TILE;
        uint nq = min(FLAT_TILE, tr.pt.nu * tr.pt.nv - q0);
        ntri = 2u * nq;
        SetMeshOutputCounts(4u * nq, 2u * nq);
        if (tid < 4u * nq)
        {
            uint q = q0 + tid / 4u;
            float3 c0 = flat_corner(p.shape, p.params, seg, q, 0u);
            float3 c1 = flat_corner(p.shape, p.params, seg, q, 1u);
            float3 c3 = flat_corner(p.shape, p.params, seg, q, 3u);
            // outward: away from the shape's axis (prism sides) or its center (box faces)
            float3 n = normalize(cross(c1 - c0, c3 - c0));
            if (dot(n, flat_outward(p.shape, p.params, seg, q)) < 0.0)
                n = -n;
            float3 lp = flat_corner(p.shape, p.params, seg, q, tid % 4u);
            VOut o;
            o.pos = project(v, t.pos + qrot(t.rot, lp * t.scale));
            o.normal = qrot(t.rot, n / t.scale);
            o.color = color;
            verts[tid] = o;
        }
        if (tid < 2u * nq)
        {
            uint q = q0 + tid / 2u;
            uint b = 4u * (tid / 2u);
            uint3 tri = (tid & 1u) == 0u ? uint3(b, b + 1u, b + 2u) : uint3(b, b + 2u, b + 3u);
            float3 c0 = flat_corner(p.shape, p.params, seg, q, 0u);
            float3 c1 = flat_corner(p.shape, p.params, seg, q, 1u);
            float3 c3 = flat_corner(p.shape, p.params, seg, q, 3u);
            if (dot(cross(c1 - c0, c3 - c0), flat_outward(p.shape, p.params, seg, q)) < 0.0)
                tri = tri.xzy;
            tris[tid] = tri;
        }
    }
    else
    {
        uint tiles_u = (tr.pt.nu + SMOOTH_TILE - 1u) / SMOOTH_TILE;
        uint u0 = (tr.local % tiles_u) * SMOOTH_TILE;
        uint v0 = (tr.local / tiles_u) * SMOOTH_TILE;
        uint qu = min(SMOOTH_TILE, tr.pt.nu - u0);
        uint qv = min(SMOOTH_TILE, tr.pt.nv - v0);
        uint w = qu + 1u;
        ntri = 2u * qu * qv;
        SetMeshOutputCounts(w * (qv + 1u), 2u * qu * qv);
        if (tid < w * (qv + 1u))
        {
            float3 lp, n;
            surface(p.shape, p.params, seg, tr.patch, u0 + tid % w, v0 + tid / w, tr.pt, lp, n);
            VOut o;
            o.pos = project(v, t.pos + qrot(t.rot, lp * t.scale));
            o.normal = qrot(t.rot, n / t.scale);
            o.color = color;
            verts[tid] = o;
        }
        for (uint k = tid; k < 2u * qu * qv; k += 64u)
        {
            uint q = k / 2u;
            uint a = (q / qu) * w + q % qu;
            uint3 tri = (k & 1u) == 0u ? uint3(a, a + 1u, a + w + 1u) : uint3(a, a + w + 1u, a + w);
            // orient by the vertex normals (outward, counter-clockwise seen from outside)
            float3 pa, pb, pc, na, nb, nc;
            surface(p.shape, p.params, seg, tr.patch, u0 + tri.x % w, v0 + tri.x / w, tr.pt, pa, na);
            surface(p.shape, p.params, seg, tr.patch, u0 + tri.y % w, v0 + tri.y / w, tr.pt, pb, nb);
            surface(p.shape, p.params, seg, tr.patch, u0 + tri.z % w, v0 + tri.z / w, tr.pt, pc, nc);
            if (dot(cross(pb - pa, pc - pa), na + nb + nc) < 0.0)
                tri = tri.xzy;
            tris[k] = tri;
        }
    }
    if (tid == 0u && (v.flags & 1u) != 0u)
        InterlockedAdd(proc_args[PA_TRIS], ntri);
}

[shader("fragment")]
float4 procFragMain(VOut i) : SV_Target
{
    ProcView v = proc_view[0];
    float3 n = normalize(i.normal);
    float3 l = normalize(v.light.xyz);
    float diffuse = max(dot(n, l), 0.0);
    float hemi = 0.5 + 0.5 * n.y;
    return float4(i.color.rgb * (0.15 + 0.15 * hemi + 0.8 * diffuse), i.color.a);
}
