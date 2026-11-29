// Alone: Contributions of a type that is no channel's, an asset parameter of a component, and an
// asset type bound as a column.
import fabric;
import schema;

[Job("not_a_channel")]
[Phase("resolve")]
void not_a_channel([Field("Door.knocks")] inout uint knocks, Contributions<AnimEvent> c)
{
    knocks += c.count();
}

[Job("not_an_asset")]
[Phase("react")]
void not_an_asset([Field("Door.open")] inout float open, Asset<Door> doors)
{
    open = float(doors.count(0u));
}

[Job("asset_column")]
[Phase("react")]
void asset_column([Field("Curve.v")] inout float v)
{
    v += 1.0;
}
