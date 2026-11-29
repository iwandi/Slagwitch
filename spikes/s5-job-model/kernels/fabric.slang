// Spike S5: stand-in for the engine's `fabric.slang`: job attributes only.
// User jobs no longer see view types, buffers or access strategies; codegen owns those.
module fabric;

// ---- on the job function ----------------------------------------------------
[__AttributeUsage(_AttributeTargets.Function)]
public struct JobAttribute { string name; };

[__AttributeUsage(_AttributeTargets.Function)]
public struct PhaseAttribute { string name; };

[__AttributeUsage(_AttributeTargets.Function)]
public struct WithAttribute { string components; };      // comma-separated

[__AttributeUsage(_AttributeTargets.Function)]
public struct WithoutAttribute { string components; };

[__AttributeUsage(_AttributeTargets.Function)]
public struct AfterAttribute { string jobs; };

[__AttributeUsage(_AttributeTargets.Function)]
public struct BatchBytesAttribute { int bytes; };

// ---- on parameters ------------------------------------------------------------
// One field column: "Component.field". Direction gives access: in = R, inout = RW, out = W.
[__AttributeUsage(_AttributeTargets.Param)]
public struct FieldAttribute { string path; };

// Whole component as a struct value; every struct field maps to "Component.field".
[__AttributeUsage(_AttributeTargets.Param)]
public struct ComponentAttribute { string name; };

// uint parameter receiving the slot's instance id.
[__AttributeUsage(_AttributeTargets.Param)]
public struct InstanceIdAttribute {};
