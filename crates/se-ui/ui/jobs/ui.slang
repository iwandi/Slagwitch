// The UI module's layout as a GPU job (spec 12 §5): one GPU thread per element, every frame; the
// result stays on the GPU (UiLayout is GPU-resident) and nothing is uploaded for it. The camera
// for world-anchored elements comes with GpuView (this frame's).
//   ui  ui_layout (GPU)
import fabric;
import schema;

#include "ui_layout.inc"

[GpuJob("ui_layout")]
[Phase("ui")]
void ui_layout([Component("UiRect")] UiRect rect, [Component("UiNode")] UiNode node, [Handle] uint64_t me,
               Lookup<UiRect> rects, Lookup<UiNode> nodes, Lookup<UiStack> stacks, Lookup<UiWorld> worlds, Lookup<Transform> xf,
               GpuView view, [Component("UiLayout")] out UiLayout layout)
{
    layout = ui_compute(rect, node, me, rects, nodes, stacks, worlds, xf, view.screen, view.vp);
}
