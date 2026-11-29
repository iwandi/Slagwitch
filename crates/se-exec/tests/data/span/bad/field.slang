import fabric;
import schema;

// Rejected: Wheels is LinearN in some patterns, so a single-value [Field] cannot bind it.
[Job("tilt")]
[Phase("simulate")]
void tilt([Field("Wheels.angle")] inout float angle)
{
    angle += 1.0;
}
