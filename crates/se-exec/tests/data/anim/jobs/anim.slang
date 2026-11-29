// Spec 09 §4 test: resolvers (one per animated field and kind of instance), a mock physics step,
// an event consumer and a job sampling a shared asset.
import fabric;
import schema;

[Job("door")]
[Phase("resolve")]
void door([Field("Door.open")] inout float open, Contributions<Anim_Door_open> c)
{
    open = anim_blend_Door_open(open, c);
}

[Job("light")]
[Phase("resolve")]
void light([Field("Light.color")] inout float4 color, Contributions<Anim_Light_color> c)
{
    color = anim_blend_Light_color(color, c);
}

[Job("glow")]
[Phase("resolve")]
void glow([Field("Light.intensity")] inout float intensity, Contributions<Anim_Light_intensity> c)
{
    intensity = anim_blend_Light_intensity(intensity, c);
}

[Job("widget")]
[Phase("resolve")]
void widget([Field("Widget.pos")] inout float2 pos, Contributions<Anim_Widget_pos> c)
{
    pos = anim_blend_Widget_pos(pos, c);
}

[Job("spinner")]
[Phase("resolve")]
void spinner([Field("Spinner.rot")] inout float4 rot, Contributions<Anim_Spinner_rot> c)
{
    rot = anim_blend_Spinner_rot(rot, c);
}

[Job("sprite")]
[Phase("resolve")]
void sprite([Field("Sprite.frame")] inout uint frame, Contributions<Anim_Sprite_frame> c)
{
    frame = anim_blend_Sprite_frame(frame, c);
}

// plain instances: the blended value is written
[Job("place")]
[Phase("resolve")]
[Without("Body")]
void place([Field("Transform.pos")] inout float3 pos, Contributions<Anim_Transform_pos> c)
{
    pos = anim_blend_Transform_pos(pos, c);
}

// bodies are driven kinematically: a velocity that reaches the target in the next world step,
// so a body animated on the game clock keeps its speed in bullet time (spec 09 §5)
[Job("drive")]
[Phase("resolve")]
[With("Body")]
void drive([Field("Transform.pos")] float3 pos, [Field("Body.vel")] out float3 vel, Contributions<Anim_Transform_pos> c, Frame frame)
{
    float3 target = anim_blend_Transform_pos(pos, c);
    float dt = frame.dt_of(CLOCK_WORLD);
    vel = dt > 0.0 ? (target - pos) / dt : float3(0.0, 0.0, 0.0);
}

[Job("integrate")]
[Phase("physics")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Body.vel")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

// animation events (keys crossed while sampling) reach the animated instance
[Job("hear")]
[Phase("react")]
void hear([Field("Door.knocks")] inout uint knocks, [Field("Door.last")] out uint last, Commands<AnimEvent> ev)
{
    knocks += ev.count();
    last = ev.get(ev.count() - 1u).event;
}

// gameplay crossfades a widget's animation into the requested clip over half a second
[Job("request_widget")]
[Phase("react")]
void request_widget([Field("Widget.request")] inout uint request, [Component("Animator_Widget_pos")] inout Animator_Widget_pos an)
{
    if (request == 0u)
        return;
    anim_crossfade_Widget_pos(an, request - 1u, 0.5);
    request = 0u;
}

// A0: a curve shared by every sampler, read by id
[Job("sample_curve")]
[Phase("react")]
void sample_curve([Component("Sampler")] inout Sampler s, Asset<Curve> curves)
{
    uint n = curves.count(s.curve);
    s.keys = n;
    if (n == 0u)
    {
        s.value = -1.0;
        return;
    }
    Curve a = curves.get(s.curve, 0u);
    s.value = a.v;
    for (uint k = 1u; k < n; ++k)
    {
        Curve b = curves.get(s.curve, k);
        if (s.at <= b.t)
        {
            if (s.at > a.t)
                s.value = a.v + (b.v - a.v) * (s.at - a.t) / (b.t - a.t);
            return;
        }
        a = b;
        s.value = a.v;
    }
}
