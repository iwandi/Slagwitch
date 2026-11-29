// M8a: spinners turn about their local y axis; only their Transform pages change, so only those
// cross the bus (spec 07 G3).
import fabric;
import schema;

[Job("spin")]
[Phase("simulate")]
void spin([Field("Transform.rot")] inout float4 rot, [Field("Spin.speed")] float speed, Frame frame)
{
    float a = 0.5 * speed * frame.dt;
    float4 d = float4(0.0, sin(a), 0.0, cos(a));
    // rot = d * rot (Hamilton product)
    rot = float4(d.w * rot.xyz + rot.w * d.xyz + cross(d.xyz, rot.xyz), d.w * rot.w - dot(d.xyz, rot.xyz));
    rot = normalize(rot);
}
