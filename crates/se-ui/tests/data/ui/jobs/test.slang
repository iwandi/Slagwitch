// UI test jobs: a counter that advances every `every` frames, shown as "SCORE <value>" through
// records only when it changed.
import fabric;
import schema;

[Job("count_up")]
[Phase("game")]
void count_up([Field("Counter.value")] inout uint value, [Field("Counter.frame")] inout uint frame, [Field("Counter.every")] uint every,
           [Component("UiText")] UiText text, [Handle] uint64_t me, [PerSlot(5)] WorldCommands world)
{
    frame += 1u;
    if (frame % every == 0u)
        value += 1u;
    UiString s = ui_string();
    ui_push_text(s, TEXT_score);
    ui_push_uint(s, value);
    ui_update_text(world, me, text, s);
}
