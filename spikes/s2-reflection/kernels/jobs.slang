// Spike S2: user job kernels. Generic over the access strategy A.
import fabric;
import schema;

// Field-level form: each column is its own parameter, named by [Field].
[Job("integrate")]
[Phase("simulate")]
[With("Alive")]
[Without("Frozen")]
[After("drag")]
[BatchBytes(32768)]
[shader("compute")]
[numthreads(64, 1, 1)]
void integrate<A : IAccess>(uint3 tid : SV_DispatchThreadID,
                            uniform Batch<A> batch,
                            [Field("Velocity.linear")] uniform In<float3, A>    vel,
                            [Field("Transform.pos")]   uniform InOut<float3, A> pos,
                            uniform Frame frame)
{
    uint i = tid.x;
    if (!batch.active(i))
        return;
    pos[i] = pos[i] + vel[i] * frame.dt;
}

// Component-level form: generated view structs bundle the component's columns.
[Job("drag")]
[Phase("simulate")]
[With("Alive")]
[shader("compute")]
[numthreads(64, 1, 1)]
void drag<A : IAccess>(uint3 tid : SV_DispatchThreadID,
                       uniform Batch<A> batch,
                       uniform Velocity_InOut<A> vel,
                       uniform Health_In<A> health,
                       uniform float k)
{
    uint i = tid.x;
    if (!batch.active(i))
        return;
    // wounded units are slowed more
    float w = 1.0 - k * (1.0 - health.hp[i] / health.max[i]);
    vel.linear[i] = vel.linear[i] * w;
}
