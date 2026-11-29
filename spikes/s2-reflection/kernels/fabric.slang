// Spike S2: stand-in for the engine's handwritten `fabric.slang` module.
// Job attributes, access strategies (Direct / Masked / Indexed) and column views.
module fabric;

// ---------------------------------------------------------------------------
// Job attributes — read by the glue through reflection (spec 02 §7, D4)
// ---------------------------------------------------------------------------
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

// Field binding for a single-column view parameter: "Component.field"
[__AttributeUsage(_AttributeTargets.Param)]
public struct FieldAttribute { string path; };

// ---------------------------------------------------------------------------
// Access strategies (spec 02 §4.2)
// ---------------------------------------------------------------------------
public interface IAccess
{
    associatedtype Col;   // extra per-column binding (e.g. gather index)
    associatedtype Seg;   // extra per-segment binding (e.g. presence mask)
    static bool active(Seg s, uint i);
    static uint slot(Col c, uint i);
}

public struct MaskData  { public StructuredBuffer<uint> bits; };  // 1 bit per slot
public struct IndexData { public StructuredBuffer<uint> idx;  };  // slot index per batch item
public struct NoData    { public uint _unused; };                 // placeholder, see README

public struct Direct : IAccess
{
    public typealias Col = NoData;
    public typealias Seg = NoData;
    public static bool active(Seg s, uint i) { return true; }
    public static uint slot(Col c, uint i) { return i; }
};

public struct Masked : IAccess
{
    public typealias Col = NoData;
    public typealias Seg = MaskData;
    public static bool active(Seg s, uint i) { return ((s.bits[i >> 5] >> (i & 31)) & 1) != 0; }
    public static uint slot(Col c, uint i) { return i; }
};

public struct Indexed : IAccess
{
    public typealias Col = IndexData;
    public typealias Seg = NoData;
    public static bool active(Seg s, uint i) { return true; }
    public static uint slot(Col c, uint i) { return c.idx[i]; }
};

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------
public struct Batch<A : IAccess>
{
    public uint count;      // items in this batch
    public uint id_start;   // first instance id (Direct/Masked)
    public A.Seg seg;
    public bool active(uint i) { return i < count && A.active(seg, i); }
};

public struct In<T, A : IAccess>
{
    public StructuredBuffer<T> data;
    public A.Col map;
    public __subscript(uint i) -> T { get { return data[A.slot(map, i)]; } }
};

public struct InOut<T, A : IAccess>
{
    public RWStructuredBuffer<T> data;
    public A.Col map;
    public __subscript(uint i) -> T
    {
        get { return data[A.slot(map, i)]; }
        [nonmutating] set { data[A.slot(map, i)] = newValue; }
    }
};
