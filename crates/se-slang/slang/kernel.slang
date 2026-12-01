// Slang-Eng kernels (spec 15 §2): whole-dataset algorithms run once per call, at load time or on
// request at run time (navmesh builds, hulls, mesh generation, meshlets, atlas packing).
//
//   [Kernel("nav_build")]
//   uint nav_build(NavGrid g, In<uint> cost, Out<NavPoly> polys, Scratch<uint> open)
//
// In<T>      read-only input array
// Out<T>     output array that grows: the kernel records how many elements it needs; writes
//            beyond the capacity are dropped, reads beyond it clamped. When any output was short,
//            the host grows it and calls the kernel again, so kernels are written to be rerunnable
//            (return early when `resize` / `reserve` fail; no state across calls).
// Scratch<T> an Out<T> whose contents the caller ignores (working memory)
// anything else: a uniform (in only)
// Return void, or uint: 0 = done, anything else is the kernel's error code.
module kernel;

[__AttributeUsage(_AttributeTargets.Function)]
public struct KernelAttribute { string name; };

public struct In<T>
{
    StructuredBuffer<T> b;
    uint n;

    public __init(StructuredBuffer<T> buf, uint count)
    {
        b = buf;
        n = count;
    }

    public uint count() { return n; }
    // element i, clamped to the last one (an empty input reads one zeroed element)
    public T get(uint i) { return b[min(i, n == 0u ? 0u : n - 1u)]; }
    public __subscript(uint i)->T
    {
        get { return get(i); }
    }
};

public struct Out<T>
{
    RWStructuredBuffer<T> b;
    RWStructuredBuffer<uint> st; // [0] length, [1] the largest reserve
    uint cap;                    // elements of b (at least 1)

    public __init(RWStructuredBuffer<T> buf, RWStructuredBuffer<uint> state, uint capacity)
    {
        b = buf;
        st = state;
        cap = capacity;
    }

    public uint count() { return st[0]; }
    public uint capacity() { return cap; }
    // whether every element recorded so far fits
    public bool ok() { return max(st[0], st[1]) <= cap; }
    // asks for room for n elements without changing the length; false: not yet (call again)
    public bool reserve(uint n)
    {
        if (n > st[1])
            st[1] = n;
        return n <= cap;
    }
    // sets the length (new elements are not cleared); false: not yet room
    public bool resize(uint n)
    {
        st[0] = n;
        return reserve(n);
    }
    public void clear() { st[0] = 0u; }
    // appends v; its index (also counted when it did not fit)
    public uint push(T v)
    {
        uint i = st[0];
        st[0] = i + 1u;
        if (i < cap)
            b[i] = v;
        return i;
    }
    // removes and returns the last element (length must be > 0)
    public T pop()
    {
        uint i = st[0] - 1u;
        st[0] = i;
        return get(i);
    }
    public T get(uint i) { return b[min(i, cap - 1u)]; }
    public void set(uint i, T v)
    {
        if (i < cap)
            b[i] = v;
    }
    public __subscript(uint i)->T
    {
        get { return get(i); }
        [nonmutating] set { set(i, newValue); }
    }
};

public typealias Scratch<T> = Out<T>;
