// The camera orbits the scene slowly (the render module's camera singleton).
import fabric;
import schema;

[Job("orbit")]
[Phase("camera")]
[With("Camera")]
void orbit([Field("Camera.eye")] out float3 eye, [Field("Camera.target")] out float3 target, Frame frame)
{
    float a = frame.time_of(0u) * 0.1; // real time
    eye = float3(cos(a) * 34.0, 16.0, sin(a) * 34.0);
    target = float3(0.0, 4.0, 0.0);
}
