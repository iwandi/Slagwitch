// Alone: Transform.pos resolves only instances without Body; bodies (animators and tracks reach
// them) and every other channel have no resolver.
import fabric;
import schema;

[Job("place")]
[Phase("resolve")]
[Without("Body")]
void place([Field("Transform.pos")] inout float3 pos, Contributions<Anim_Transform_pos> c)
{
    pos = anim_blend_Transform_pos(pos, c);
}
