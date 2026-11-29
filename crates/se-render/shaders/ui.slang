// Slang-Eng UI pass (spec 11 §7). Compiled per project against its generated schema.slang when
// the schema has the UI module's components; reads UI elements and SDF atlases from the fabric
// mirror, builds the frame's quads on the GPU and draws them blended over the scene.
//
//   uiGatherMain  compute, one thread per id of the pages holding UI elements: a visible element
//                 (UiLayout, alpha > 0) appends (draw key, id, quad count) to `ui_elems`
//   uiLocalSortMain, uiMergeMain, uiScanMain   sort by (key, id) in chunks and merge passes (a
//                 total order: the same draw order every frame), prefix sum of the quad
//                 counts, the emit grid and the indirect draw
//   uiEmitMain    compute, one workgroup per sorted element: its quads (shadow, panel, icon, image,
//                 one per character: glyphs looked up in parallel, word wrap, alignment, kerning)
//   uiVertexMain / uiFragMain   one instance per quad; analytic rounded rectangles, MTSDF glyphs
//                 and icons (fill, outline, glow), images; premultiplied alpha
import fabric;
import schema;

public struct UiView
{
    float2 screen;       // pixels
    uint id_end;
    uint shift;
    uint layout_l1;      // L1 page-table blocks of the UI components in the mirror (0: none)
    uint style_l1;
    uint text_l1;
    uint icon_l1;
    uint image_l1;
    uint atlas_ix;       // index blocks of the SDF asset types
    uint glyph_ix;
    uint kerning_ix;
    uint page_count;     // id pages holding UI elements, listed after the view (ui_pages)
    uint max_quads;      // capacity of `ui_quads`
    uint atlas_count;
    uint layout_col;     // UiLayout's GPU column (first word; 0xFFFFFFFF: mirrored), spec 12 §5
    uint layout_words;   // words per id in it
    uint pad0;
    uint pad1;
    uint pad2;
};

public struct UiQuad
{
    float4 rect;         // pixels: x0, y0, x1, y1
    float4 uv;           // normalized texture coordinates (u0, v0, u1, v1)
    float4 color;        // fill (straight alpha)
    float4 color2;       // text: outline, panel: border
    float4 color3;       // text: glow, shadow: its color
    float4 clip;         // pixels
    float4 params;       // text/icon: px range, outline px, glow px; panel: radius, border px, blur px
    uint kind;
    uint texture;
    uint pad0;
    uint pad1;
};

static const uint QUAD_PANEL = 0u;
static const uint QUAD_SHADOW = 1u;
static const uint QUAD_SDF = 2u;
static const uint QUAD_IMAGE = 3u;

// ui_args: [0] elements appended, [1] quads wanted, [2..6] indirect draw (vertices, instances,
// first vertex, first instance), [6..9] emit grid, [9] elements sorted
static const uint ARG_ELEMS = 0u;
static const uint ARG_QUADS = 1u;
static const uint ARG_DRAW = 2u;
static const uint ARG_GRID = 6u;
static const uint ARG_SORTED = 9u;
// elements sorted per frame (one workgroup, groupshared keys)
static const uint MAX_ELEMS = 16384u;
static const uint TEXT_CHARS = 64u;

[[vk::binding(0, 0)]] StructuredBuffer<uint> fab;
[[vk::binding(6, 0)]] StructuredBuffer<UiView> ui_view;
// the same buffer as words: the id pages to gather start after the view (16 words)
[[vk::binding(6, 0)]] StructuredBuffer<uint> ui_pages;
static const uint UI_VIEW_WORDS = 20u;
[[vk::binding(13, 0)]] StructuredBuffer<uint> gcol;

// The element's layout: from the GPU column the layout job wrote, or the mirror.
UiLayout load_layout(UiView v, uint id, uint bw, uint slot)
{
    if (v.layout_col != 0xFFFFFFFFu)
        return UiLayout.load_c(gcol, v.layout_col + id * v.layout_words, 0u);
    return UiLayout.load(fab, bw, slot);
}
// ui_elems: gathered (key lo, key hi, id, quads), sort scratch, and from 2 MAX_ELEMS the elements
// in draw order (id, first quad, quads); see the sort below
[[vk::binding(7, 0)]] RWStructuredBuffer<uint4> ui_elems;
[[vk::binding(8, 0)]] RWStructuredBuffer<UiQuad> ui_quads;
// the same buffer read-only, for the draw (no stores from vertex and fragment shaders)
[[vk::binding(8, 0)]] StructuredBuffer<UiQuad> ui_quads_ro;
[[vk::binding(9, 0)]] RWStructuredBuffer<uint> ui_args;
[[vk::binding(0, 1)]] Sampler2D textures[];

Asset<SdfAtlas> atlases(UiView v) { return Asset<SdfAtlas>(fab, v.shift, v.atlas_ix); }
Asset<SdfGlyph> glyphs(UiView v) { return Asset<SdfGlyph>(fab, v.shift, v.glyph_ix); }
Asset<SdfKerning> kernings(UiView v) { return Asset<SdfKerning>(fab, v.shift, v.kerning_ix); }

bool locate(UiView v, uint l1, uint id, out uint bw, out uint slot)
{
    bw = 0u;
    slot = 0u;
    return l1 != 0u && fab_locate(fab, v.shift, l1, id, bw, slot);
}

uint text_char(UiText t, uint i)
{
    uint4 w = i < 16u ? t.c0 : (i < 32u ? t.c1 : (i < 48u ? t.c2 : t.c3));
    return (w[(i >> 2) & 3u] >> ((i & 3u) * 8u)) & 0xFFu;
}
uint text_len(UiText t) { return min(t.len, TEXT_CHARS); }

bool has_shadow(UiStyle s) { return s.shadow_color.a > 0.0; }

// ---- gather ------------------------------------------------------------------------------------
[shader("compute")]
[numthreads(64, 1, 1)]
void uiGatherMain(uint3 dtid : SV_DispatchThreadID)
{
    UiView v = ui_view[0];
    uint k = dtid.x >> 8;
    if (k >= v.page_count)
        return;
    uint id = (ui_pages[UI_VIEW_WORDS + k] << 8) | (dtid.x & 255u);
    if (id >= v.id_end)
        return;
    uint bw, slot;
    if (!locate(v, v.layout_l1, id, bw, slot))
        return;
    UiLayout l = load_layout(v, id, bw, slot);
    if (l.alpha <= 0.0 || l.rect.z <= l.rect.x || l.rect.w <= l.rect.y)
        return;
    uint n = 0u;
    if (locate(v, v.style_l1, id, bw, slot))
        n += has_shadow(UiStyle.load(fab, bw, slot)) ? 2u : 1u;
    if (locate(v, v.icon_l1, id, bw, slot))
        n += 1u;
    if (locate(v, v.image_l1, id, bw, slot))
        n += 1u;
    if (locate(v, v.text_l1, id, bw, slot))
        n += text_len(UiText.load(fab, bw, slot));
    if (n == 0u)
        return;
    uint i;
    InterlockedAdd(ui_args[ARG_ELEMS], 1u, i);
    if (i < MAX_ELEMS)
        ui_elems[i] = uint4(uint(l.key & 0xFFFFFFFFull), uint(l.key >> 32), id, n);
}

// ---- sort + scan -------------------------------------------------------------------------------
// The gathered elements (in no particular order) are sorted by (key, id): a total order, so the
// draw order is the same every frame. Chunks of SORT_CHUNK are sorted in groupshared memory, then
// merged pairwise (each element finds its rank in the partner run by binary search), then one
// workgroup sums the quad counts.
//   region A = ui_elems[0, MAX): gathered, then the merge passes' even inputs
//   region B = ui_elems[MAX, 2 MAX): sorted chunks, odd inputs
//   region C = ui_elems[2 MAX, 3 MAX): (id, first quad, quads) in draw order
static const uint SORT_CHUNK = 2048u;
static const uint MERGE_LEVELS = 3u; // MAX_ELEMS / SORT_CHUNK = 2^3
groupshared uint4 s_rec[SORT_CHUNK];
groupshared uint s_sum[1024];

struct UiSortPush { uint level; };
[[vk::push_constant]] ConstantBuffer<UiSortPush> ui_push;

// (key hi, key lo, id) of a < b
bool rec_less(uint4 a, uint4 b)
{
    if (a.y != b.y)
        return a.y < b.y;
    if (a.x != b.x)
        return a.x < b.x;
    return a.z < b.z;
}

uint sorted_count() { return min(ui_args[ARG_ELEMS], MAX_ELEMS); }

// One workgroup per chunk: bitonic sort of up to SORT_CHUNK records, A -> B.
[shader("compute")]
[numthreads(1024, 1, 1)]
void uiLocalSortMain(uint tid : SV_GroupThreadID, uint3 gid : SV_GroupID)
{
    uint n = sorted_count();
    uint base = gid.x * SORT_CHUNK;
    if (base >= n)
        return;
    uint m = min(SORT_CHUNK, n - base);
    for (uint i = tid; i < SORT_CHUNK; i += 1024u)
        s_rec[i] = i < m ? ui_elems[base + i] : uint4(0xFFFFFFFFu, 0xFFFFFFFFu, 0xFFFFFFFFu, 0u);
    GroupMemoryBarrierWithGroupSync();
    for (uint k = 2u; k <= SORT_CHUNK; k <<= 1u)
    {
        for (uint j = k >> 1u; j > 0u; j >>= 1u)
        {
            for (uint i = tid; i < SORT_CHUNK; i += 1024u)
            {
                uint p = i ^ j;
                if (p > i)
                {
                    bool up = (i & k) == 0u;
                    uint4 a = s_rec[i], b = s_rec[p];
                    if (up ? rec_less(b, a) : rec_less(a, b))
                    {
                        s_rec[i] = b;
                        s_rec[p] = a;
                    }
                }
            }
            GroupMemoryBarrierWithGroupSync();
        }
    }
    for (uint i = tid; i < m; i += 1024u)
        ui_elems[MAX_ELEMS + base + i] = s_rec[i];
}

// Merge level `level` (runs of SORT_CHUNK << level): one thread per element, from B to A on even
// levels, A to B on odd ones.
[shader("compute")]
[numthreads(64, 1, 1)]
void uiMergeMain(uint3 dtid : SV_DispatchThreadID)
{
    uint n = sorted_count();
    uint p = dtid.x;
    if (p >= n)
        return;
    uint level = ui_push.level;
    uint src = (level & 1u) == 0u ? MAX_ELEMS : 0u;
    uint dst = (level & 1u) == 0u ? 0u : MAX_ELEMS;
    uint run = SORT_CHUNK << level;
    uint base = (p / (2u * run)) * 2u * run;
    uint local = p - base;
    bool second = local >= run;
    uint other = second ? base : base + run;
    uint other_len = other >= n ? 0u : min(run, n - other);
    uint4 e = ui_elems[src + p];
    // elements of the partner run before e
    uint lo = 0u, hi = other_len;
    while (lo < hi)
    {
        uint mid = (lo + hi) >> 1u;
        if (rec_less(ui_elems[src + other + mid], e))
            lo = mid + 1u;
        else
            hi = mid;
    }
    uint own = second ? local - run : local;
    ui_elems[dst + base + own + lo] = e;
}

// One workgroup: prefix sum of the quad counts in draw order (the sorted records end in A after
// MERGE_LEVELS levels), the emit grid and the indirect draw.
[shader("compute")]
[numthreads(1024, 1, 1)]
void uiScanMain(uint tid : SV_GroupThreadID)
{
    UiView v = ui_view[0];
    uint n = sorted_count();
    uint src = (MERGE_LEVELS & 1u) == 0u ? MAX_ELEMS : 0u;
    uint per = (n + 1023u) / 1024u;
    uint a = tid * per;
    uint sum = 0u;
    for (uint i = a; i < min(a + per, n); ++i)
        sum += ui_elems[src + i].w;
    s_sum[tid] = sum;
    GroupMemoryBarrierWithGroupSync();
    for (uint off = 1u; off < 1024u; off <<= 1u)
    {
        uint x = tid >= off ? s_sum[tid - off] : 0u;
        GroupMemoryBarrierWithGroupSync();
        s_sum[tid] += x;
        GroupMemoryBarrierWithGroupSync();
    }
    uint first = s_sum[tid] - sum;
    for (uint i = a; i < min(a + per, n); ++i)
    {
        uint4 e = ui_elems[src + i];
        ui_elems[2u * MAX_ELEMS + i] = uint4(e.z, first, e.w, 0u);
        first += e.w;
    }
    if (tid == 1023u)
    {
        uint total = s_sum[1023];
        ui_args[ARG_QUADS] = total;
        ui_args[ARG_DRAW] = 6u;
        ui_args[ARG_DRAW + 1u] = min(total, v.max_quads);
        ui_args[ARG_DRAW + 2u] = 0u;
        ui_args[ARG_DRAW + 3u] = 0u;
        ui_args[ARG_GRID] = n; // a workgroup per element
        ui_args[ARG_GRID + 1u] = 1u;
        ui_args[ARG_GRID + 2u] = 1u;
        ui_args[ARG_SORTED] = n;
    }
}

// ---- emit --------------------------------------------------------------------------------------
UiQuad quad(uint kind, float4 rect, float4 clip, float4 color)
{
    UiQuad q;
    q.rect = rect;
    q.uv = float4(0.0);
    q.color = color;
    q.color2 = float4(0.0);
    q.color3 = float4(0.0);
    q.clip = clip;
    q.params = float4(0.0);
    q.kind = kind;
    q.texture = 0u;
    q.pad0 = 0u;
    q.pad1 = 0u;
    return q;
}

void put(UiView v, inout uint at, UiQuad q)
{
    if (at < v.max_quads)
        ui_quads[at] = q;
    at += 1u;
}

bool find_glyph(UiView v, SdfAtlas a, uint key, out SdfGlyph g)
{
    Asset<SdfGlyph> gs = glyphs(v);
    uint lo = 0u, hi = a.glyph_count;
    while (lo < hi)
    {
        uint mid = (lo + hi) >> 1u;
        SdfGlyph x = gs.get(a.glyphs, mid);
        if (x.key == key)
        {
            g = x;
            return true;
        }
        if (x.key < key)
            lo = mid + 1u;
        else
            hi = mid;
    }
    g = SdfGlyph.zero();
    return false;
}

float kerning(UiView v, SdfAtlas a, uint c0, uint c1)
{
    if (a.kerning_count == 0u)
        return 0.0;
    uint pair = (c0 << 16) | c1;
    Asset<SdfKerning> ks = kernings(v);
    uint lo = 0u, hi = a.kerning_count;
    while (lo < hi)
    {
        uint mid = (lo + hi) >> 1u;
        SdfKerning x = ks.get(a.kerning, mid);
        if (x.pair == pair)
            return x.k;
        if (x.pair < pair)
            lo = mid + 1u;
        else
            hi = mid;
    }
    return 0.0;
}

// One workgroup per element, one thread per character (spec 11 §7 step 3): every thread looks
// its glyph up in parallel, thread 0 breaks the lines and aligns them in groupshared memory, then
// every thread writes its character's quad. Thread 0 also writes the shadow, panel, icon and image.
static const uint NO_LINE = 0xFFFFFFFFu;
groupshared uint e_char[TEXT_CHARS];
groupshared float e_adv[TEXT_CHARS];     // advance with kerning (em)
groupshared float4 e_plane[TEXT_CHARS];
groupshared float4 e_uv[TEXT_CHARS];
groupshared uint e_line[TEXT_CHARS];     // NO_LINE: no quad drawn (newline, wrapped space, missing glyph)
groupshared float e_pen[TEXT_CHARS];     // pen x (em, then pixels after alignment)
groupshared float e_lw[TEXT_CHARS];      // width of each line (em)
groupshared uint e_lines;

// Thread 0: lines at '\n' and, with `wrap` > 0 em, before a word that would pass it; then the
// pen positions in pixels from the left of the rect.
void break_lines(uint n, float wrap)
{
    uint line = 0u;
    float x = 0.0;
    uint last_space = NO_LINE;
    float width_at_space = 0.0;
    for (uint i = 0u; i < n; ++i)
    {
        uint c = e_char[i];
        if (c == 10u)
        {
            e_line[i] = NO_LINE;
            e_lw[line] = x;
            line = min(line + 1u, TEXT_CHARS - 1u);
            x = 0.0;
            last_space = NO_LINE;
            continue;
        }
        if (c == 32u)
        {
            last_space = i;
            width_at_space = x;
        }
        float adv = e_adv[i];
        if (wrap > 0.0 && x + adv > wrap && c != 32u && last_space != NO_LINE)
        {
            // the word after the last space moves to a new line; the space is dropped
            e_lw[line] = width_at_space;
            e_line[last_space] = NO_LINE;
            line = min(line + 1u, TEXT_CHARS - 1u);
            x = 0.0;
            for (uint j = last_space + 1u; j < i; ++j)
            {
                e_line[j] = line;
                e_pen[j] = x;
                x += e_adv[j];
            }
            last_space = NO_LINE;
        }
        e_line[i] = line;
        e_pen[i] = x;
        x += adv;
    }
    e_lw[line] = x;
    e_lines = line + 1u;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void uiEmitMain(uint3 gid : SV_GroupID, uint tid : SV_GroupThreadID)
{
    uint k = gid.x;
    if (k >= ui_args[ARG_SORTED])
        return;
    UiView v = ui_view[0];
    uint4 e = ui_elems[2u * MAX_ELEMS + k];
    uint id = e.x;
    uint at = e.y;
    uint bw, slot;
    locate(v, v.layout_l1, id, bw, slot);
    UiLayout l = load_layout(v, id, bw, slot);
    float alpha = saturate(l.alpha);
    float4 r = l.rect;
    // shadow, panel, icon, image (thread 0); `at` advances the same in every thread
    if (locate(v, v.style_l1, id, bw, slot))
    {
        UiStyle s = UiStyle.load(fab, bw, slot);
        if (has_shadow(s))
        {
            float blur = max(s.shadow, 0.5);
            float4 sr = r + float4(s.shadow_offset, s.shadow_offset) + float4(-blur, -blur, blur, blur);
            UiQuad q = quad(QUAD_SHADOW, sr, l.clip, float4(s.shadow_color.rgb, s.shadow_color.a * alpha));
            q.params = float4(s.radius, 0.0, blur, 0.0);
            if (tid == 0u)
                put(v, at, q);
            else
                at += 1u;
        }
        UiQuad q = quad(QUAD_PANEL, r, l.clip, float4(s.color.rgb, s.color.a * alpha));
        q.color2 = float4(s.border_color.rgb, s.border_color.a * alpha);
        q.params = float4(s.radius, s.border, 0.0, 0.0);
        if (tid == 0u)
            put(v, at, q);
        else
            at += 1u;
    }
    if (locate(v, v.icon_l1, id, bw, slot))
    {
        if (tid == 0u)
        {
            UiIcon ic = UiIcon.load(fab, bw, slot);
            UiQuad q = quad(QUAD_SDF, float4(0.0), l.clip, float4(ic.color.rgb, ic.color.a * alpha));
            SdfGlyph g;
            if (ic.atlas < v.atlas_count)
            {
                SdfAtlas a = atlases(v).get(ic.atlas, 0u);
                if (find_glyph(v, a, ic.icon, g) && g.uv.z > g.uv.x)
                {
                    // the icon box (0..1 em, y up) fills the element, centered at its aspect
                    float side = min(r.z - r.x, r.w - r.y);
                    float2 o = float2(0.5 * (r.x + r.z - side), 0.5 * (r.y + r.w + side));
                    q.rect = float4(o.x + g.plane.x * side, o.y - g.plane.w * side, o.x + g.plane.z * side, o.y - g.plane.y * side);
                    float2 inv = 1.0 / max(a.size, float2(1.0));
                    q.uv = float4(g.uv.xy * inv, g.uv.zw * inv);
                    q.texture = a.texture;
                    q.params = float4(a.range * side / max(a.em, 1.0), 0.0, 0.0, 0.0);
                }
            }
            put(v, at, q);
        }
        else
            at += 1u;
    }
    if (locate(v, v.image_l1, id, bw, slot))
    {
        if (tid == 0u)
        {
            UiImage im = UiImage.load(fab, bw, slot);
            UiQuad q = quad(QUAD_IMAGE, r, l.clip, float4(im.color.rgb, im.color.a * alpha));
            q.uv = im.uv;
            q.texture = im.texture;
            put(v, at, q);
        }
        else
            at += 1u;
    }
    if (!locate(v, v.text_l1, id, bw, slot))
        return;
    UiText t = UiText.load(fab, bw, slot);
    uint n = text_len(t);
    bool known = t.font < v.atlas_count;
    SdfAtlas a = known ? atlases(v).get(t.font, 0u) : SdfAtlas.zero();
    float size = t.size;
    // this thread's character
    if (tid < n)
    {
        uint c = text_char(t, tid);
        SdfGlyph g;
        bool have = known && c != 10u && find_glyph(v, a, c, g);
        e_char[tid] = c;
        e_adv[tid] = have ? g.advance + (tid + 1u < n ? kerning(v, a, c, text_char(t, tid + 1u)) : 0.0) : 0.0;
        e_plane[tid] = have ? g.plane : float4(0.0);
        e_uv[tid] = have && g.uv.z > g.uv.x ? g.uv : float4(0.0);
    }
    GroupMemoryBarrierWithGroupSync();
    if (tid == 0u)
        break_lines(n, (t.wrap != 0u && size > 0.0) ? (r.z - r.x) / size : 0.0);
    GroupMemoryBarrierWithGroupSync();
    if (tid >= n)
        return;
    uint line = e_line[tid];
    float4 uv = e_uv[tid];
    UiQuad q = quad(QUAD_SDF, float4(0.0), l.clip, float4(0.0));
    if (known && line != NO_LINE && uv.z > uv.x)
    {
        uint halign = t.align & 3u;
        uint valign = (t.align >> 2) & 3u;
        float lh = a.line_height * size;
        float block = (a.ascender - a.descender) * size + float(e_lines - 1u) * lh;
        float top = valign == 1u ? 0.5 * (r.y + r.w - block) : (valign == 2u ? r.w - block : r.y);
        float baseline = top + a.ascender * size + float(line) * lh;
        float w = e_lw[line] * size;
        float x = (halign == 1u ? 0.5 * (r.x + r.z - w) : (halign == 2u ? r.z - w : r.x)) + e_pen[tid] * size;
        float4 p = e_plane[tid];
        float px_range = a.range * size / max(a.em, 1.0);
        // the field reaches range/2 texels beyond the outline: outlines and glow stop there
        float reach = 0.5 * px_range;
        float2 inv = 1.0 / max(a.size, float2(1.0));
        q.rect = float4(x + p.x * size, baseline - p.w * size, x + p.z * size, baseline - p.y * size);
        q.uv = float4(uv.xy * inv, uv.zw * inv);
        q.texture = a.texture;
        q.color = float4(t.color.rgb, t.color.a * alpha);
        q.color2 = float4(t.outline_color.rgb, t.outline_color.a * alpha);
        q.color3 = float4(t.glow_color.rgb, t.glow_color.a * alpha);
        q.params = float4(px_range, min(t.outline * size, reach), min(t.glow * size, reach), 0.0);
    }
    at += tid;
    put(v, at, q);
}

// ---- draw --------------------------------------------------------------------------------------
struct UiOut
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
    float2 local : TEXCOORD1;     // pixels from the quad's center
    nointerpolation uint quad_index : TEXCOORD2;
};

[shader("vertex")]
UiOut uiVertexMain(uint vid : SV_VertexID, uint iid : SV_InstanceID)
{
    UiView v = ui_view[0];
    UiQuad q = ui_quads_ro[iid];
    // two triangles: (0, 1, 2), (2, 1, 3) over corners 0 = x0y0, 1 = x1y0, 2 = x0y1, 3 = x1y1
    uint c = vid < 3u ? vid : (vid == 3u ? 2u : (vid == 4u ? 1u : 3u));
    float2 t = float2(float(c & 1u), float(c >> 1));
    float2 p = lerp(q.rect.xy, q.rect.zw, t);
    UiOut o;
    o.pos = float4(p / v.screen * 2.0 - 1.0, 0.0, 1.0);
    o.uv = lerp(q.uv.xy, q.uv.zw, t);
    o.local = p - 0.5 * (q.rect.xy + q.rect.zw);
    o.quad_index = iid;
    return o;
}

float median3(float3 c) { return max(min(c.r, c.g), min(max(c.r, c.g), c.b)); }

float rounded_box(float2 p, float2 half_size, float r)
{
    r = min(r, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// `src` (premultiplied) over `dst` (premultiplied)
float4 over(float4 dst, float4 src) { return src + dst * (1.0 - src.a); }
float4 premul(float4 c, float a) { return float4(c.rgb, 1.0) * (c.a * a); }

[shader("fragment")]
float4 uiFragMain(UiOut i) : SV_Target
{
    UiQuad q = ui_quads_ro[i.quad_index];
    float2 px = i.pos.xy;
    if (px.x < q.clip.x || px.y < q.clip.y || px.x >= q.clip.z || px.y >= q.clip.w)
        discard;
    float2 half_size = 0.5 * (q.rect.zw - q.rect.xy);
    if (q.kind == QUAD_PANEL)
    {
        float d = rounded_box(i.local, half_size, q.params.x);
        float fill = saturate(0.5 - d);
        float4 c = premul(q.color, fill);
        if (q.params.y > 0.0)
        {
            // the border: the band of width `border` inside the edge
            float band = saturate(0.5 - d) * saturate(d + q.params.y + 0.5);
            c = over(c, premul(q.color2, band));
        }
        return c;
    }
    if (q.kind == QUAD_SHADOW)
    {
        float blur = q.params.z;
        float d = rounded_box(i.local, half_size - blur, q.params.x);
        return premul(q.color, 1.0 - smoothstep(-blur, blur, d));
    }
    float4 tex = textures[NonUniformResourceIndex(q.texture)].Sample(i.uv);
    if (q.kind == QUAD_IMAGE)
        return premul(q.color * tex, 1.0);
    // MTSDF: the shape from the median of RGB, outline and glow from the true distance in A
    float range = max(q.params.x, 1e-3);
    float d = (median3(tex.rgb) - 0.5) * range;
    float dt = (tex.a - 0.5) * range;
    float fill = saturate(d + 0.5);
    float4 c = float4(0.0);
    if (q.params.z > 0.0)
        c = premul(q.color3, saturate(1.0 + dt / q.params.z) * (1.0 - fill));
    if (q.params.y > 0.0)
        c = over(c, premul(q.color2, saturate(dt + q.params.y + 0.5)));
    return over(c, premul(q.color, fill));
}
