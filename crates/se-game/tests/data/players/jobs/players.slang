// G6: the AI source presses buttons like a device would; the echo job reads PlayerInput.
import fabric;
import schema;

[Job("ai_pilot")]
[Phase("input")]
void ai_pilot([Field("Player.source")] uint source, [Field("PlayerInput.move")] inout float2 move, [Field("PlayerInput.fire")] inout uint fire)
{
    if (source != SOURCE_AI)
        return;
    move = float2(0.0, -1.0);
    fire = INPUT_HELD;
}

[Job("echo")]
[Phase("think")]
void echo([Field("Player.source")] uint source, [Field("PlayerInput.move")] float2 move, [Field("PlayerInput.fire")] uint fire,
          [Field("Echo.move")] out float2 e, [Field("Echo.presses")] inout uint presses, [Field("Echo.source")] out uint s)
{
    e = move;
    s = source;
    if ((fire & INPUT_PRESSED) != 0u)
        presses += 1u;
}
