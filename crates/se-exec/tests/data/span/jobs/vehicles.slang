// M4e: per-instance arrays. The same job runs over 4-, 6- and 1-element wheel spans.
import fabric;
import schema;

[Job("spin")]
[Phase("simulate")]
void spin([Span("Wheels.angle")] RWSpan<float> angle, [Span("Wheels.speed")] Span<float> speed, Frame frame)
{
    for (uint k = 0; k < angle.count(); ++k)
        angle.set(k, angle.get(k) + speed.get(k) * frame.dt);
}

[Job("drive")]
[Phase("simulate")]
void drive([Field("Transform.pos")] inout float3 pos, [Span("Wheels.speed")] Span<float> speed, Frame frame)
{
    float s = 0.0;
    for (uint k = 0; k < speed.count(); ++k)
        s += speed.get(k);
    pos.x += s / float(speed.count()) * frame.dt;
}

// counted span: only the used elements
[Job("weigh")]
[Phase("late")]
void weigh([Field("Mass.kg")] inout float kg, [Span("Inventory.qty")] Span<uint16_t> qty, [Span("Inventory.item")] RWSpan<uint> item)
{
    float total = 1.0;
    for (uint k = 0; k < qty.count(); ++k)
    {
        total += float(qty.get(k)) * 0.5;
        item.set(k, item.get(k) + 1u);
    }
    kg = total;
}
