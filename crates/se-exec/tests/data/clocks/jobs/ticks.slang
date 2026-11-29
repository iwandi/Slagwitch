// Spec 09 §3 test: phases see their clock's time step; instances read their own clock.
import fabric;
import schema;

[Job("gameplay")]
[Phase("gameplay")]
void gameplay([Component("Ticks")] inout Ticks t, Frame frame)
{
    t.gameplay += frame.dt;
    t.local += frame.dt_of(t.clock); // an actor on its own clock
}

[Job("world")]
[Phase("world")]
void world([Field("Ticks.world")] inout float w, [Field("Ticks.world_runs")] inout uint runs, Frame frame)
{
    w += frame.dt;
    runs += 1u;
}

[Job("ui")]
[Phase("ui")]
void ui([Field("Ticks.ui")] inout float u, [Field("Ticks.ui_saw_world")] out float seen, Frame frame)
{
    u += frame.dt;
    seen = frame.clock_dt[CLOCK_WORLD];
}
