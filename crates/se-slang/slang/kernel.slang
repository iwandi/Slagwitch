// Slang-Eng kernels (spec 15 §2): whole-dataset algorithms run once per call, at load time or on
// request at run time (navmesh builds, hulls, mesh generation, meshlets, atlas packing).
//
//   [Kernel("nav_build")]
//   uint nav_build(NavGrid g, In<uint> cost, Out<NavPoly> polys, Scratch<uint> open)
//
// In<T>      read-only input array (contiguous, from the host)
// Out<T>     output array in chunks: 64 KiB blocks of the kernel memory, linked through a chunk
//            table. It grows by taking chunks from the call's magazine; data never moves.
// Scratch<T> an Out<T> whose contents the caller ignores (working memory)
// Flat<T>    a contiguous array for random access: one block of the kernel memory bound as a
//            typed buffer (`b[i]`, one bounds check, like a Vec). Growing past its capacity is
//            refused and recorded; between runs the host gives it a larger block (copying what it
//            holds). Ask for every size before giving up, so one restart makes room for all.
// State<S>   the kernel's resume state (zeroed on a fresh call, kept while it returns KERNEL_MORE)
// anything else: a uniform (in only)
//
// When the magazine runs out, the operation that needed a chunk fails without writing and the
// request is recorded. A resumable kernel (one with a State<S>) saves where it is and returns
// KERNEL_MORE: the host refills the magazine and calls it again, and it continues. A kernel
// without State is called again from the start with a larger magazine (its arrays emptied, their
// chunks kept). Return void, or uint: 0 = done, KERNEL_MORE, anything else is an error code.
module kernel;

[__AttributeUsage(_AttributeTargets.Function)]
public struct KernelAttribute { string name; };

// "Refill the magazine and call me again" (resumable kernels).
public static const uint KERNEL_MORE = 0xFFFFFFFFu;
// Chunk size: 64 KiB; a chunk reference is its address >> 16.
public static const uint KERNEL_CHUNK_SHIFT = 16u;
// Words before an array's chunk table: [0] length, [1] chunks, [2] table capacity, [3] the most
// chunks a refused request asked for.
static const uint KERNEL_HDR = 4u;
// Magazine words before the chunk references: [0] chunks left, [1] requests refused (empty),
// [2] chunk-table overflows.
static const uint KERNEL_MAG = 4u;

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
    RWByteAddressBuffer mem;
    RWStructuredBuffer<uint> mag;
    RWStructuredBuffer<uint> h;
    uint shift;  // log2 of elements per chunk
    uint stride; // bytes per element (C layout)

    public __init(RWByteAddressBuffer memory, RWStructuredBuffer<uint> magazine, RWStructuredBuffer<uint> header, uint chunk_shift, uint elem_bytes)
    {
        mem = memory;
        mag = magazine;
        h = header;
        shift = chunk_shift;
        stride = elem_bytes;
    }

    // Takes chunks from the magazine until the table holds `chunks`; false (nothing changed
    // after the chunks it got) when the magazine is empty or the table is full.
    bool grow(uint chunks)
    {
        uint have = h[1];
        while (have < chunks)
        {
            if (have >= h[2])
            {
                mag[2] = mag[2] + 1u;
                return false;
            }
            uint left = mag[0];
            if (left == 0u)
            {
                mag[1] = 1u;
                h[3] = max(h[3], chunks);
                return false;
            }
            mag[0] = left - 1u;
            h[KERNEL_HDR + have] = mag[KERNEL_MAG + left - 1u];
            have += 1u;
            h[1] = have;
        }
        return true;
    }

    // byte address of element i (its chunk must exist)
    uint at(uint i) { return (h[KERNEL_HDR + (i >> shift)] << KERNEL_CHUNK_SHIFT) + (i & ((1u << shift) - 1u)) * stride; }

    public uint count() { return h[0]; }
    // elements the chunks taken so far hold
    public uint capacity() { return h[1] << shift; }
    // whether no chunk request of this call was refused (any array)
    public bool ok() { return mag[1] == 0u && mag[2] == 0u; }
    // room for n elements without changing the length; false: not now (the magazine is empty)
    public bool reserve(uint n) { return n == 0u || grow(((n - 1u) >> shift) + 1u); }
    // sets the length (new elements are not cleared); false: not now, the length is unchanged
    public bool resize(uint n)
    {
        if (!reserve(n))
            return false;
        h[0] = n;
        return true;
    }
    // empties the array; its chunks stay
    public void clear() { h[0] = 0u; }
    // appends v; its index, or 0xFFFFFFFF when there was no room (nothing written)
    public uint push(T v)
    {
        uint i = h[0];
        if ((i >> shift) >= h[1] && !grow((i >> shift) + 1u))
            return 0xFFFFFFFFu;
        mem.Store<T>(at(i), v);
        h[0] = i + 1u;
        return i;
    }
    // removes and returns the last element (length must be > 0)
    public T pop()
    {
        uint i = h[0] - 1u;
        h[0] = i;
        return get(i);
    }
    // element i; outside the chunks: whatever the kernel memory's first bytes hold
    public T get(uint i) { return mem.Load<T>((i >> shift) < h[1] ? at(i) : 0u); }
    // writes element i; ignored outside the chunks
    public void set(uint i, T v)
    {
        if ((i >> shift) < h[1])
            mem.Store<T>(at(i), v);
    }
    public __subscript(uint i)->T
    {
        get { return get(i); }
        [nonmutating] set { set(i, newValue); }
    }

    // A view of the array as it is now, for hot loops: what it needs of the header copied into
    // the view, so stores into the kernel memory do not make element access reload the header.
    // Valid while the array takes no chunks.
    public View<T> view()
    {
        View<T> v;
        v.mem = mem;
        v.h = h;
        v.shift = shift;
        v.stride = stride;
        uint chunks = h[1];
        v.limit = chunks << shift;
        v.base = chunks > 0u ? h[KERNEL_HDR] : 0u;
        // flat: one chunk, or consecutive chunks whose slots pack without gaps
        v.flat = chunks <= 1u || (stride << shift) == (1u << KERNEL_CHUNK_SHIFT) ? 1u : 0u;
        for (uint c = 1u; c < chunks && v.flat != 0u; ++c)
            if (h[KERNEL_HDR + c] != v.base + c)
                v.flat = 0u;
        v.base = v.base << KERNEL_CHUNK_SHIFT;
        return v;
    }

    // A writer appending at the end: its place in the current chunk kept in registers, the
    // header written when it moves to the next chunk and by `done`. Block-wise appends; while it
    // writes, `count()` of the array is stale (the writer's `count()` is not).
    public Writer<T> writer()
    {
        Writer<T> w;
        w.o = this;
        w.i = h[0];
        w.addr = 0u;
        w.left = 0u;
        return w;
    }

    // ends a writer's appends (sets the length)
    void set_count(uint n) { h[0] = n; }

    // ---- block-wise access: element [i, i + n) of chunk c are contiguous at `chunk_address(c)`
    public uint chunk_count() { return h[1]; }
    public uint chunk_elements() { return 1u << shift; }
    public uint chunk_address(uint c) { return h[KERNEL_HDR + c] << KERNEL_CHUNK_SHIFT; }
    public T load(uint address) { return mem.Load<T>(address); }
    public void store(uint address, T v) { mem.Store<T>(address, v); }
};

public typealias Scratch<T> = Out<T>;

public struct Flat<T>
{
    RWStructuredBuffer<T> b;    // the run, as a typed buffer (the host binds it to the run's address)
    RWStructuredBuffer<uint> mag;
    RWStructuredBuffer<uint> h; // [0] length, [2] pushes refused, [3] the most elements asked for
    uint cap;                   // elements the run holds (fixed for this run of the kernel)

    public __init(RWStructuredBuffer<T> run, RWStructuredBuffer<uint> magazine, RWStructuredBuffer<uint> header, uint capacity)
    {
        b = run;
        mag = magazine;
        h = header;
        cap = capacity;
    }

    public uint count() { return h[0]; }
    public uint capacity() { return cap; }
    // whether no request of this call was refused (any array)
    public bool ok() { return mag[1] == 0u && mag[2] == 0u; }
    // room for n elements; false: not in this run (recorded: the host makes room for the next)
    public bool reserve(uint n)
    {
        if (n <= cap)
            return true;
        mag[1] = 1u;
        h[3] = max(h[3], n);
        return false;
    }
    // sets the length (new elements are not cleared); false: not now, the length is unchanged
    public bool resize(uint n)
    {
        if (!reserve(n))
            return false;
        h[0] = n;
        return true;
    }
    public void clear() { h[0] = 0u; }
    // appends v; its index, or 0xFFFFFFFF when there was no room (nothing written; the refused
    // pushes are counted, so the host makes room for all of them)
    public uint push(T v)
    {
        uint i = h[0];
        if (i >= cap)
        {
            h[2] = h[2] + 1u;
            reserve(i + h[2]);
            return 0xFFFFFFFFu;
        }
        b[i] = v;
        h[0] = i + 1u;
        return i;
    }
    // removes and returns the last element (length must be > 0)
    public T pop()
    {
        uint i = h[0] - 1u;
        h[0] = i;
        return get(i);
    }
    // removes element i, moving the later ones down (order kept, like Vec::remove): one check,
    // then a plain move loop
    public void remove(uint i)
    {
        uint n = h[0];
        if (i >= n || n > cap)
            return;
        for (uint j = i; j + 1u < n; ++j)
            b[j] = b[j + 1u];
        h[0] = n - 1u;
    }
    // element i (bounded by the capacity; outside it: element 0, or zero without a run)
    public T get(uint i) { return b[i < cap ? i : 0u]; }
    // writes element i; ignored outside the capacity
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

// Out<T>.view(): random access without header reads. When the array is flat in the kernel memory
// (one chunk, or consecutive chunks of elements whose size divides 64 KiB, so the chunks' slots
// pack without gaps: an array that took its chunks in one step, `resize` / `reserve` before
// filling), element i is at `base + i * stride`, like a bounds-checked array. Otherwise the chunk
// table. No arrays inside, so a view stays in registers.
public struct View<T>
{
    RWByteAddressBuffer mem;
    RWStructuredBuffer<uint> h;
    uint base;   // the first chunk's address
    uint limit;  // elements the chunks hold
    uint flat;   // 1: element i at base + i * stride
    uint shift;
    uint stride;

    uint at(uint i)
    {
        if (flat != 0u)
            return base + i * stride;
        return (h[KERNEL_HDR + (i >> shift)] << KERNEL_CHUNK_SHIFT) + (i & ((1u << shift) - 1u)) * stride;
    }
    // element i; outside the chunks: whatever the kernel memory's first bytes hold
    public T get(uint i) { return mem.Load<T>(i < limit ? at(i) : 0u); }
    // writes element i; ignored outside the chunks
    public void set(uint i, T v)
    {
        if (i < limit)
            mem.Store<T>(at(i), v);
    }
    public __subscript(uint i)->T
    {
        get { return get(i); }
        [nonmutating] set { set(i, newValue); }
    }
};

// Out<T>.writer(): appends in blocks.
public struct Writer<T>
{
    Out<T> o;
    uint i;    // the next element
    uint addr; // its address
    uint left; // elements left in its chunk (0: none taken yet)

    public uint count() { return i; }
    // appends v; false: no room (the magazine is empty; nothing written)
    [mutating] public bool push(T v)
    {
        if (left == 0u)
        {
            o.set_count(i);
            if (!o.reserve(i + 1u))
                return false;
            uint mask = (1u << o.shift) - 1u;
            addr = o.at(i);
            left = mask + 1u - (i & mask);
        }
        o.mem.Store<T>(addr, v);
        addr += o.stride;
        i += 1u;
        left -= 1u;
        return true;
    }
    // room for n more appends; false: not now
    [mutating] public bool reserve(uint n)
    {
        o.set_count(i);
        return o.reserve(i + n);
    }
    // the array's length becomes the writer's
    public void done() { o.set_count(i); }
};

// A resumable kernel's state: zeroed on a fresh call, kept across KERNEL_MORE.
public struct State<S>
{
    RWStructuredBuffer<S> b;

    public __init(RWStructuredBuffer<S> buf) { b = buf; }
    public S get() { return b[0]; }
    public void set(S s) { b[0] = s; }
};
