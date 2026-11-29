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

// TQ1: a job sets clocks (bullet time, pause) for the next frame; requests for the real clock or an
// unknown clock are ignored
[Job("director")]
[Phase("ui")]
void director([Component("Director")] inout Director d, [PerSlot(4)] [RecordWords(1)] WorldCommands world)
{
    if (d.armed == 0u)
        return;
    d.armed = 0u;
    world.set_clock_scale(CLOCK_WORLD, d.scale);
    world.pause_clock(CLOCK_GAME, d.pause_game != 0u);
    world.set_clock_scale(CLOCK_REAL, 2.0);
    world.set_clock_scale(15u, 1.0);
}
