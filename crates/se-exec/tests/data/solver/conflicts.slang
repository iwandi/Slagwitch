// Solver test jobs (spec 03 §4.1).
import fabric;
import schema;

// write-write on Velocity.linear without an order -> ambiguity
[Job("wa")] [Phase("simulate")]
void wa([Field("Velocity.linear")] inout float3 v) { v *= 0.5; }
[Job("wb")] [Phase("simulate")]
void wb([Field("Velocity.linear")] inout float3 v) { v += 1.0; }

// two readers of the same field: no conflict
[Job("ra")] [Phase("simulate")]
void ra([Field("Transform.pos")] float3 p, [Field("Age.ticks")] out uint t) { t = uint(p.x); }
[Job("rb")] [Phase("late")]
void rb([Field("Transform.pos")] float3 p) { }

// different fields of one component: conflict only with write_granularity Component
[Job("fa")] [Phase("late")]
void fa([Field("Health.hp")] inout float hp) { hp -= 1.0; }
[Job("fb")] [Phase("late")]
void fb([Field("Health.max")] inout float mx) { mx += 1.0; }

// [After] cycle
[Job("c1")] [Phase("cyc")] [After("c2")]
void c1([Field("Transform.rot")] inout float4 r) { }
[Job("c2")] [Phase("cyc")] [After("c1")]
void c2([Field("Transform.rot")] inout float4 r) { }
