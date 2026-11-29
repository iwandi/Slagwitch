// Spike S2: stand-in for the GENERATED `schema.slang` / `views.slang` modules.
// In the engine this file is emitted by se-schema from config (spec 02 §3).
module schema;
import fabric;

public struct Frame { public float dt; public uint frame_index; };

// Component-level view: one struct per component bundling all field columns.
// Name convention <Component>_<Access> lets the glue map it back to the schema.
public struct Velocity_InOut<A : IAccess>
{
    public InOut<float3, A> linear;
};

public struct Health_In<A : IAccess>
{
    public In<float, A> hp;
    public In<float, A> max;
};
