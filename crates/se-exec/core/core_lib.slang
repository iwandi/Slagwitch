// The core module's library (spec 14 §5), part of every job's `schema` module.

// Live instances of pattern `p` (`PATTERN_<name>`) at the last statistics update; 0 past 64.
public uint stats_live(EngineStats e, uint p)
{
    uint k = p & 15u;
    switch (p >> 4)
    {
    case 0u: return e.live0[k];
    case 1u: return e.live1[k];
    case 2u: return e.live2[k];
    case 3u: return e.live3[k];
    default: return 0u;
    }
}

// Milliseconds per step of pipeline phase `p` (`PHASE_<name>`) at the last statistics update; 0
// past 16.
public float stats_phase_ms(EngineStats e, uint p)
{
    return p < 16u ? e.phase_ms[p >> 2][p & 3u] : 0.0;
}

// Clock control (spec 09 §3, spec 14 P1): read the engine's ClockControl, change it, commit it with
// records; the runtime applies it from the next frame on (the real clock and unknown clocks are
// ignored there).
//   ClockControl c = clocks.value();
//   clock_set_scale(c, CLOCK_WORLD, 0.25);
//   clock_commit(world, clocks.handle(), c);
public float4 clock_group(ClockControl c, uint g)
{
    switch (g)
    {
    case 0u: return c.scale0;
    case 1u: return c.scale1;
    case 2u: return c.scale2;
    default: return c.scale3;
    }
}

public void clock_set_scale(inout ClockControl c, uint clock, float scale)
{
    if (clock >= 16u || !(scale >= 0.0) || isinf(scale))
        return;
    float4 g = clock_group(c, clock >> 2);
    g[clock & 3u] = scale;
    switch (clock >> 2)
    {
    case 0u: c.scale0 = g; break;
    case 1u: c.scale1 = g; break;
    case 2u: c.scale2 = g; break;
    default: c.scale3 = g; break;
    }
}

public void clock_pause(inout ClockControl c, uint clock, bool paused)
{
    if (clock < 16u)
        c.paused = paused ? c.paused | (1u << clock) : c.paused & ~(1u << clock);
}

// Five field records (WorldCommands needs [PerSlot(5)] or more for one commit per slot).
public void clock_commit(WorldCommands w, uint64_t engine, ClockControl c)
{
    w.set(engine, FIELD_ClockControl_scale0, c.scale0);
    w.set(engine, FIELD_ClockControl_scale1, c.scale1);
    w.set(engine, FIELD_ClockControl_scale2, c.scale2);
    w.set(engine, FIELD_ClockControl_scale3, c.scale3);
    w.set(engine, FIELD_ClockControl_paused, c.paused);
}
