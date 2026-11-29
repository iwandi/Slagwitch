// With jobs/anim.slang: a second resolver of Transform.pos without filters covers crates and
// bodies again (spec 09 §4.3: exactly one resolver per instance).
import fabric;
import schema;

[Job("place_all")]
[Phase("resolve")]
void place_all([Field("Transform.pos")] inout float3 pos, Contributions<Anim_Transform_pos> c)
{
    pos = anim_blend_Transform_pos(pos, c);
}
