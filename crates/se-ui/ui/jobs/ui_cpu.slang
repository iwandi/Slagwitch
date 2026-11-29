// The UI module's layout as a CPU job (spec 11 §6.2): the same computation as the GPU job, with
// UiLayout written through records only when it changed (it is then a mirrored component, and the
// UI pass reads it from the mirror). The host sets the screen and the camera (`Ui::set_view`).
// For projects that keep the layout on the CPU, or to compare: `se_ui::module_jobs_cpu()`.
//   ui  ui_layout
import fabric;
import schema;

#include "ui_layout.inc"

[Job("ui_layout")]
[Phase("ui")]
void ui_layout([Component("UiRect")] UiRect rect, [Component("UiNode")] UiNode node, [Handle] uint64_t me,
               Lookup<UiRect> rects, Lookup<UiNode> nodes, Lookup<UiStack> stacks, Lookup<UiWorld> worlds, Lookup<Transform> xf,
               float2 screen, float4 vp0, float4 vp1, float4 vp2, float4 vp3,
               [Field("UiLayout.rect")] float4 cur_rect, [Field("UiLayout.clip")] float4 cur_clip,
               [Field("UiLayout.key")] uint64_t cur_key, [Field("UiLayout.alpha")] float cur_alpha,
               [PerSlot(4)] WorldCommands world)
{
    float4 vp[4] = { vp0, vp1, vp2, vp3 };
    UiLayout l = ui_compute(rect, node, me, rects, nodes, stacks, worlds, xf, screen, vp);
    if (any(l.rect != cur_rect))
        world.set(me, FIELD_UiLayout_rect, l.rect);
    if (any(l.clip != cur_clip))
        world.set(me, FIELD_UiLayout_clip, l.clip);
    if (l.key != cur_key)
        world.set(me, FIELD_UiLayout_key, l.key);
    if (l.alpha != cur_alpha)
        world.set(me, FIELD_UiLayout_alpha, l.alpha);
}
