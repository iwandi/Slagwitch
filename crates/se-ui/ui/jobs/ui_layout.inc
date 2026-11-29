// The UI layout (spec 11 §6.2, spec 12 §5), shared by the GPU job (ui.slang) and the CPU job
// (ui_cpu.slang). Every element walks up its ancestors (at most six) and places itself from the
// screen down: anchors and offsets in the parent's rect, or the parent's stack slot. A root with
// `UiWorld` starts from its target's projected world position instead of the screen: its offsets
// are pixels around that point; it is hidden when the target is gone or behind the camera.

// the draw key (spec 11 §6.2, made unique in spec 12 §9.2): layer (6 bits) | the root's order
// (6) | the root's instance id (24) | the order of each level below the root (4 levels, 7 bits),
// so a tree draws contiguously, parents before children, siblings in order, the same every frame
static const uint UI_MAX_DEPTH = 5u;

float4 ui_place(float4 parent, UiRect r)
{
    float2 size = parent.zw - parent.xy;
    return float4(parent.xy + r.anchor_min * size + r.offset_min, parent.xy + r.anchor_max * size + r.offset_max);
}

float4 ui_stack_slot(float4 parent, UiStack s, uint order)
{
    float2 step = s.axis == 1u ? float2(s.item.x + s.spacing, 0.0) : float2(0.0, s.item.y + s.spacing);
    float2 a = parent.xy + step * float(order);
    return float4(a, a + s.item);
}

float4 ui_intersect(float4 a, float4 b) { return float4(max(a.xy, b.xy), min(a.zw, b.zw)); }

// The pixel position of a world point (false: behind the camera).
bool ui_project(float3 p, float2 screen, float4 vp[4], out float2 px)
{
    float4 w = float4(p, 1.0);
    float4 c = float4(dot(vp[0], w), dot(vp[1], w), dot(vp[2], w), dot(vp[3], w));
    px = (c.xy / max(c.w, 1e-6) * 0.5 + 0.5) * screen;
    return c.w > 1e-4;
}

UiLayout ui_compute(UiRect rect, UiNode node, uint64_t me, Lookup<UiRect> rects, Lookup<UiNode> nodes, Lookup<UiStack> stacks,
                    Lookup<UiWorld> worlds, Lookup<Transform> xf, float2 screen, float4 vp[4])
{
    // the chain from this element (0) up to its root
    UiRect rs[UI_MAX_DEPTH];
    UiNode ns[UI_MAX_DEPTH];
    uint64_t hs[UI_MAX_DEPTH];
    rs[0] = rect;
    ns[0] = node;
    hs[0] = me;
    uint depth = 1u;
    bool visible = node.visible != 0u;
    float alpha = node.alpha;
    uint64_t h = node.parent;
    while (h != INSTANCE_NULL && depth < UI_MAX_DEPTH)
    {
        UiNode pn;
        UiRect pr;
        if (!nodes.get(h, pn) || !rects.get(h, pr))
            break;
        rs[depth] = pr;
        ns[depth] = pn;
        hs[depth] = h;
        visible = visible && pn.visible != 0u;
        alpha *= pn.alpha;
        depth += 1u;
        h = pn.parent;
    }
    // from the screen (or the root's world anchor) down
    float4 r = float4(0.0, 0.0, screen);
    UiWorld wa;
    if (worlds.get(hs[depth - 1u], wa))
    {
        Transform t;
        float2 px = float2(0.0);
        visible = visible && xf.get(wa.target, t) && ui_project(t.pos + wa.offset, screen, vp, px);
        r = float4(px, px);
    }
    float4 clip = float4(0.0, 0.0, screen);
    uint64_t root = hs[depth - 1u];
    uint64_t key = (uint64_t(min(ns[depth - 1u].layer, 63u)) << 58) | (uint64_t(min(ns[depth - 1u].order + 1u, 63u)) << 52)
        | (uint64_t(uint(root) & 0xFFFFFFu) << 28);
    for (uint k = 0u; k < depth; ++k)
    {
        uint i = depth - 1u - k;
        float4 parent = r;
        UiStack st;
        if (i + 1u < depth && stacks.get(hs[i + 1u], st) && st.axis != 0u)
            r = ui_stack_slot(parent, st, ns[i].order);
        else
            r = ui_place(parent, rs[i]);
        if (k > 0u)
            key |= uint64_t(min(ns[i].order + 1u, 127u)) << (28u - 7u * k);
        // a clipping ancestor clips its descendants
        if (i > 0u && ns[i].clip != 0u)
            clip = ui_intersect(clip, r);
    }
    UiLayout l;
    l.rect = r;
    l.clip = clip;
    l.key = key;
    l.alpha = visible ? saturate(alpha) : 0.0;
    return l;
}
