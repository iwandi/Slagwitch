// Slang-Eng engine module (spec 02 §3): job attributes and engine-provided uniform types.
// User job modules `import fabric;` and `import schema;` (generated from config).
module fabric;

// ---- on the job function ------------------------------------------------------------------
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

// Detector filter (M4d): the job visits only id pages where one of the listed columns
// ("Component.field", or "Component" for all its fields) was written since the job last ran,
// or whose instances gained the component. Page granularity: the job's own logic decides.
[__AttributeUsage(_AttributeTargets.Function)]
public struct ChangedAttribute { string paths; };       // comma-separated

// Constraint jobs (spec 08 §4.2): the listed InstanceRef fields ("Component.field") name the
// instances the job writes through RWLookup<C>. The glue graph-colors the job's instances so
// that no two of one color share such a target, and runs the job once per color.
[__AttributeUsage(_AttributeTargets.Function)]
public struct ColoredAttribute { string fields; };      // comma-separated

// ---- on parameters --------------------------------------------------------------------------
// One field column "Component.field". Direction is the access: in = R, inout = RW, out = W.
[__AttributeUsage(_AttributeTargets.Param)]
public struct FieldAttribute { string path; };

// Span<T> / RWSpan<T> parameter over field "Component.field": the elements of the slot's
// instance (LinearN: `repeat` elements, `count()` of them in use; LF1/Lookup1: one) (M4e).
[__AttributeUsage(_AttributeTargets.Param)]
public struct SpanAttribute { string path; };

// Whole component as its generated struct (schema.slang); fields bind "Component.<field>".
[__AttributeUsage(_AttributeTargets.Param)]
public struct ComponentAttribute { string name; };

// On an CommandBuffer<E> parameter: commands one slot may record per run (default 1). Sizes the batch's
// record segment; commands beyond it are counted as overflow and dropped.
[__AttributeUsage(_AttributeTargets.Param)]
public struct PerSlotAttribute { int count; };

// WorldCommands: payload words per record (default: the largest component of the schema), so
// a job adding small components does not reserve room for the largest one.
[__AttributeUsage(_AttributeTargets.Param)]
public struct RecordWordsAttribute { int words; };

// uint64_t parameter receiving the slot's own handle (generation << 32 | id).
[__AttributeUsage(_AttributeTargets.Param)]
public struct HandleAttribute {};

// uint parameter receiving the slot's instance id.
[__AttributeUsage(_AttributeTargets.Param)]
public struct InstanceIdAttribute {};

// [Spawns(n, overrides)] on WorldCommands (spec 10 §5.1): up to n spawns per slot, each with up to
// `overrides` field sets (default 4).
[__AttributeUsage(_AttributeTargets.Param)]
public struct SpawnsAttribute { int count; int overrides; };

// [Parent("C.ref")] Parent<P> / [Children("P.list")] Children<C> (spec 10 §8.3): the InstanceRef
// field or list the glue resolves.
[__AttributeUsage(_AttributeTargets.Param)]
public struct ParentAttribute { string path; };

[__AttributeUsage(_AttributeTargets.Param)]
public struct ChildrenAttribute { string path; };

// ---- engine uniforms -------------------------------------------------------------------------
// Clocks (spec 09 §3): built-in ids; projects add more (the runtime names them).
public static const uint MAX_CLOCKS = 16u;
public static const uint CLOCK_REAL = 0u;   // the host's time step
public static const uint CLOCK_GAME = 1u;   // under real: pauses and scales gameplay
public static const uint CLOCK_WORLD = 2u;  // under game: physics, world animation (bullet time)
public static const uint CLOCK_UI = 3u;     // under real: runs while the game is paused

// [GpuJob("name")] on a job function (spec 12 §3): the job runs on the GPU, one thread per
// instance id; the renderer dispatches it every frame after the mirror sync.
[__AttributeUsage(_AttributeTargets.Function)]
public struct GpuJobAttribute { string name; };

// The engine uniform of GPU jobs (spec 12 §3): screen size in pixels, time, time step, frame,
// and the frame's view-projection rows (reverse-Z, Vulkan clip space with y down).
public struct GpuView
{
    public float2 screen;
    public float time;
    public float dt;
    public uint frame;
    public uint pad0;
    public uint pad1;
    public uint pad2;
    public float4 vp[4];
};

public GpuView gpu_view(StructuredBuffer<uint> w, uint at)
{
    GpuView v;
    v.screen = float2(asfloat(w[at]), asfloat(w[at + 1u]));
    v.time = asfloat(w[at + 2u]);
    v.dt = asfloat(w[at + 3u]);
    v.frame = w[at + 4u];
    v.pad0 = 0u;
    v.pad1 = 0u;
    v.pad2 = 0u;
    for (uint r = 0u; r < 4u; ++r)
        v.vp[r] = float4(asfloat(w[at + 8u + 4u * r]), asfloat(w[at + 9u + 4u * r]), asfloat(w[at + 10u + 4u * r]), asfloat(w[at + 11u + 4u * r]));
    return v;
}

// Per-frame data every job may take as a uniform parameter.
public struct Frame
{
    public float dt;     // time step of the phase's clock
    public uint index;
    // iteration of a repeated phase (0 otherwise) and its iteration count (1 otherwise):
    // a substep's time step is dt / steps (spec 08 §4.1)
    public uint step;
    public uint steps;
    public uint clock;   // the phase's clock and its time
    public float time;
    public float clock_dt[16];   // every clock: instances on their own clock read theirs
    public float clock_time[16];

    public float dt_of(uint c) { return clock_dt[min(c, MAX_CLOCKS - 1u)]; }
    public float time_of(uint c) { return clock_time[min(c, MAX_CLOCKS - 1u)]; }
};

// ---- random access (spec 02 §5) --------------------------------------------------------------
// Handles (`InstanceRef` fields, uint64_t) are `generation << 32 | id`. INSTANCE_NULL never
// names an instance; it is the default of every InstanceRef field.
public static const uint64_t INSTANCE_NULL = 0xFFFFFFFFFFFFFFFFull;

public uint instance_id(uint64_t h) { return uint(h); }
public uint instance_generation(uint64_t h) { return uint(h >> 32); }

// The arena is bound read-only as 32-bit words. Block b starts at word b << shift; its 64-byte
// header holds inst_start (word 6), count (word 8) and aux[0..4] (word 12: presence bitmap of
// LF1 blocks / key column of Lookup1 blocks, byte offset). Column descriptor k is at byte
// 64 + 16k, its column offset in the second word.
public uint fab_column(StructuredBuffer<uint> w, uint bw, uint field) { return w[bw + 16u + 4u * field + 1u]; }

// Little-endian scalar loads at byte `b` of the block starting at word `bw`.
uint fab_word(StructuredBuffer<uint> w, uint bw, uint b) { return w[bw + (b >> 2)]; }
public uint fab_ld_u32(StructuredBuffer<uint> w, uint bw, uint b) { return fab_word(w, bw, b); }
public int fab_ld_i32(StructuredBuffer<uint> w, uint bw, uint b) { return asint(fab_word(w, bw, b)); }
public float fab_ld_f32(StructuredBuffer<uint> w, uint bw, uint b) { return asfloat(fab_word(w, bw, b)); }
public uint8_t fab_ld_u8(StructuredBuffer<uint> w, uint bw, uint b) { return uint8_t((fab_word(w, bw, b) >> ((b & 3u) * 8u)) & 0xFFu); }
public int8_t fab_ld_i8(StructuredBuffer<uint> w, uint bw, uint b) { return int8_t(fab_ld_u8(w, bw, b)); }
public uint16_t fab_ld_u16(StructuredBuffer<uint> w, uint bw, uint b) { return uint16_t((fab_word(w, bw, b) >> ((b & 2u) * 8u)) & 0xFFFFu); }
public int16_t fab_ld_i16(StructuredBuffer<uint> w, uint bw, uint b) { return int16_t(fab_ld_u16(w, bw, b)); }
public half fab_ld_f16(StructuredBuffer<uint> w, uint bw, uint b) { return half(f16tof32(uint(fab_ld_u16(w, bw, b)))); }
public uint64_t fab_ld_u64(StructuredBuffer<uint> w, uint bw, uint b) { return (uint64_t(fab_word(w, bw, b + 4u)) << 32) | uint64_t(fab_word(w, bw, b)); }
public int64_t fab_ld_i64(StructuredBuffer<uint> w, uint bw, uint b) { return int64_t(fab_ld_u64(w, bw, b)); }
public double fab_ld_f64(StructuredBuffer<uint> w, uint bw, uint b) { return asdouble(fab_word(w, bw, b), fab_word(w, bw, b + 4u)); }

// Implemented by every generated component struct (schema.slang): reads slot `slot` of the
// data block starting at word `bw`.
public interface IComponent
{
    static This load(StructuredBuffer<uint> w, uint bw, uint slot);
    static This zero();
    // component id in the schema, and the C-layout size of the struct in 32-bit words
    static uint id();
    static uint words();
    // writes the struct in C layout to words [at, at + words()) (WorldCommands payloads)
    static void store(RWStructuredBuffer<uint> w, uint at, This v);
    // writes slot `slot` of the data block starting at word `bw`, column by column (RWLookup)
    static void store_slot(RWStructuredBuffer<uint> w, uint bw, uint slot, This v);
    // reads the struct in C layout at byte `b` of the block starting at word `bw` (asset blobs)
    static This load_c(StructuredBuffer<uint> w, uint bw, uint b);
    // the C-layout size in bytes (asset element stride)
    static uint stride();
}

// Column offset (bytes) of field `field` in the block starting at word `bw`, through a
// writable view of the arena.
public uint fab_column_rw(RWStructuredBuffer<uint> w, uint bw, uint field) { return w[bw + 16u + 4u * field + 1u]; }

// Resolved reference (spec 08 §4.3): (block start word, slot, structural epoch). `x` is
// FAB_NO_REF for an unresolved handle. Valid until the next structural change.
public static const uint FAB_NO_REF = 0xFFFFFFFFu;

// Little-endian scalar stores at byte `b` of the record starting at word `at`. Sub-word stores
// merge into the word (one batch owns its segment, so this needs no atomics).
void fab_st_word(RWStructuredBuffer<uint> w, uint at, uint b, uint x, uint bits)
{
    uint i = at + (b >> 2);
    if (bits == 32u)
    {
        w[i] = x;
        return;
    }
    uint sh = (b & 3u) * 8u;
    uint m = ((1u << bits) - 1u) << sh;
    w[i] = (w[i] & ~m) | ((x << sh) & m);
}
public void fab_st_u32(RWStructuredBuffer<uint> w, uint at, uint b, uint x) { fab_st_word(w, at, b, x, 32u); }
public void fab_st_i32(RWStructuredBuffer<uint> w, uint at, uint b, int x) { fab_st_word(w, at, b, asuint(x), 32u); }
public void fab_st_f32(RWStructuredBuffer<uint> w, uint at, uint b, float x) { fab_st_word(w, at, b, asuint(x), 32u); }
public void fab_st_u8(RWStructuredBuffer<uint> w, uint at, uint b, uint8_t x) { fab_st_word(w, at, b, uint(x), 8u); }
public void fab_st_i8(RWStructuredBuffer<uint> w, uint at, uint b, int8_t x) { fab_st_word(w, at, b, uint(int(x)) & 0xFFu, 8u); }
public void fab_st_u16(RWStructuredBuffer<uint> w, uint at, uint b, uint16_t x) { fab_st_word(w, at, b, uint(x), 16u); }
public void fab_st_i16(RWStructuredBuffer<uint> w, uint at, uint b, int16_t x) { fab_st_word(w, at, b, uint(int(x)) & 0xFFFFu, 16u); }
public void fab_st_f16(RWStructuredBuffer<uint> w, uint at, uint b, half x) { fab_st_word(w, at, b, f32tof16(float(x)), 16u); }
public void fab_st_u64(RWStructuredBuffer<uint> w, uint at, uint b, uint64_t x)
{
    fab_st_word(w, at, b, uint(x), 32u);
    fab_st_word(w, at, b + 4u, uint(x >> 32), 32u);
}
public void fab_st_i64(RWStructuredBuffer<uint> w, uint at, uint b, int64_t x) { fab_st_u64(w, at, b, uint64_t(x)); }
public void fab_st_f64(RWStructuredBuffer<uint> w, uint at, uint b, double x)
{
    uint lo, hi;
    asuint(x, lo, hi);
    fab_st_word(w, at, b, lo, 32u);
    fab_st_word(w, at, b + 4u, hi, 32u);
}

// Page-table walk (spec 01 §6.2): L1 block -> L2 block -> u64 page entry
// { block: u32, tag: u8 (1 = LINEAR, 2 = LOOKUP), page_in_block: u16 }.
public bool fab_page(StructuredBuffer<uint> w, uint shift, uint l1, uint id, out uint blk, out uint tag)
{
    blk = 0u;
    tag = 0u;
    if (l1 == 0u)
        return false;
    uint page = id >> 8;
    uint l2 = w[(l1 << shift) + 16u + (page >> 12)];
    if (l2 == 0u)
        return false;
    uint e = (l2 << shift) + 16u + (page & 0xFFFu) * 2u;
    blk = w[e];
    tag = w[e + 1u] & 0xFFu;
    return tag != 0u;
}

// Block start word and slot of instance `id` in the stream with L1 block `l1`, if the instance
// has the component (no generation check: `id` comes from iterating ids, not from a handle).
// Used by Lookup<C> and by GPU passes that walk the fabric mirror by id (spec 07 §4.1).
public bool fab_locate(StructuredBuffer<uint> w, uint shift, uint l1, uint id, out uint bw, out uint slot)
{
    bw = 0u;
    slot = 0u;
    uint blk, tag;
    if (!fab_page(w, shift, l1, id, blk, tag))
        return false;
    bw = blk << shift;
    if (tag == 1u)
    {
        slot = id - w[bw + 6u];
        uint bits = w[bw + (w[bw + 12u] >> 2) + (slot >> 5)];
        return ((bits >> (slot & 31u)) & 1u) != 0u;
    }
    // Lookup1: lower bound over the sorted key column
    uint keys = bw + (w[bw + 12u] >> 2);
    uint lo = 0u;
    uint hi = w[bw + 8u];
    while (lo < hi)
    {
        uint mid = (lo + hi) >> 1;
        if (w[keys + mid] < id)
            lo = mid + 1u;
        else
            hi = mid;
    }
    slot = lo;
    return lo < w[bw + 8u] && w[keys + lo] == id;
}

// Handle of instance `id` from the core generation stream (INSTANCE_NULL if unmapped).
public uint64_t fab_handle(StructuredBuffer<uint> w, uint shift, uint gen_l1, uint id)
{
    uint blk, tag;
    if (!fab_page(w, shift, gen_l1, id, blk, tag))
        return INSTANCE_NULL;
    uint gw = blk << shift;
    uint gen = w[gw + (fab_column(w, gw, 0u) >> 2) + (id - w[gw + 6u])];
    return (uint64_t(gen) << 32) | uint64_t(id);
}

// Read-only random access to component C of any instance, by handle (spec 02 §5). The glue
// binds it; jobs only call has/get. Stale, null and foreign handles give false, never a fault.
// C must not be written by the job itself or by any job that may run at the same time
// (checked at build and solve time).
public struct Lookup<C : IComponent>
{
    StructuredBuffer<uint> w;
    uint shift;
    uint gen_l1;
    uint epoch;
    uint l1;

    public __init(StructuredBuffer<uint> words, uint block_shift, uint generation_l1, uint struct_epoch, uint stream_l1)
    {
        w = words;
        shift = block_shift;
        gen_l1 = generation_l1;
        epoch = struct_epoch;
        l1 = stream_l1;
    }

    // Handle of instance `id` (e.g. a Region neighbor), INSTANCE_NULL if it is not alive.
    public uint64_t handle_of(uint id) { return fab_handle(w, shift, gen_l1, id); }

    // Resolves a handle once (spec 08 §4.3): (block word, slot, epoch), or x = FAB_NO_REF if
    // the handle is stale or its instance lacks C.
    public uint3 resolve(uint64_t h)
    {
        uint bw, slot;
        if (!locate(h, bw, slot))
            return uint3(FAB_NO_REF, 0u, 0u);
        return uint3(bw, slot, epoch);
    }

    // Reads C through a resolved reference; false (and `v` zero) if it is unresolved or from an
    // earlier structural epoch.
    public bool get_at(uint3 r, out C v)
    {
        if (r.x == FAB_NO_REF || r.z != epoch)
        {
            v = C.zero();
            return false;
        }
        v = C.load(w, r.x, r.y);
        return true;
    }

    // Block start word and slot of the handle's instance in C, if it is alive and has C.
    bool locate(uint64_t h, out uint bw, out uint slot)
    {
        bw = 0u;
        slot = 0u;
        uint id = instance_id(h);
        uint blk, tag;
        // generation check against the core stream (LF1, field 0)
        if (!fab_page(w, shift, gen_l1, id, blk, tag))
            return false;
        uint gw = blk << shift;
        uint gen = w[gw + (fab_column(w, gw, 0u) >> 2) + (id - w[gw + 6u])];
        if (gen != instance_generation(h))
            return false;
        return fab_locate(w, shift, l1, id, bw, slot);
    }

    // True if the handle names a live instance that has C.
    public bool has(uint64_t h)
    {
        uint bw, slot;
        return locate(h, bw, slot);
    }

    // Reads C of the handle's instance; false (and `v` undefined) if it is stale or lacks C.
    public bool get(uint64_t h, out C v)
    {
        uint bw, slot;
        if (!locate(h, bw, slot))
        {
            v = C.zero();
            return false;
        }
        v = C.load(w, bw, slot);
        return true;
    }
};

// Read/write access to component C of other instances, by handle (spec 08 §4.2). Only in
// [Colored] jobs: the glue runs the job once per graph color, so within one dispatch no two
// slots reach the same instance through the colored fields. C has only 32/64-bit fields, so
// stores of different slots never share a word. Writes are visible to later colors and levels.
public struct RWLookup<C : IComponent>
{
    StructuredBuffer<uint> w;
    RWStructuredBuffer<uint> rw;
    uint shift;
    uint gen_l1;
    uint epoch;
    uint l1;

    public __init(StructuredBuffer<uint> words, RWStructuredBuffer<uint> rwords, uint block_shift, uint generation_l1, uint struct_epoch, uint stream_l1)
    {
        w = words;
        rw = rwords;
        shift = block_shift;
        gen_l1 = generation_l1;
        epoch = struct_epoch;
        l1 = stream_l1;
    }

    bool locate(uint64_t h, out uint bw, out uint slot)
    {
        bw = 0u;
        slot = 0u;
        uint id = instance_id(h);
        uint blk, tag;
        if (!fab_page(w, shift, gen_l1, id, blk, tag))
            return false;
        uint gw = blk << shift;
        uint gen = w[gw + (fab_column(w, gw, 0u) >> 2) + (id - w[gw + 6u])];
        if (gen != instance_generation(h))
            return false;
        return fab_locate(w, shift, l1, id, bw, slot);
    }

    // Handle of instance `id` (e.g. a Region neighbor), INSTANCE_NULL if it is not alive.
    public uint64_t handle_of(uint id) { return fab_handle(w, shift, gen_l1, id); }

    public bool has(uint64_t h)
    {
        uint bw, slot;
        return locate(h, bw, slot);
    }

    public bool get(uint64_t h, out C v)
    {
        uint bw, slot;
        if (!locate(h, bw, slot))
        {
            v = C.zero();
            return false;
        }
        v = C.load(w, bw, slot);
        return true;
    }

    // Writes C of the handle's instance; false if it is stale or lacks C.
    public bool set(uint64_t h, C v)
    {
        uint bw, slot;
        if (!locate(h, bw, slot))
            return false;
        C.store_slot(rw, bw, slot, v);
        return true;
    }

    public uint3 resolve(uint64_t h)
    {
        uint bw, slot;
        if (!locate(h, bw, slot))
            return uint3(FAB_NO_REF, 0u, 0u);
        return uint3(bw, slot, epoch);
    }

    public bool get_at(uint3 r, out C v)
    {
        if (r.x == FAB_NO_REF || r.z != epoch)
        {
            v = C.zero();
            return false;
        }
        v = C.load(w, r.x, r.y);
        return true;
    }

    public bool set_at(uint3 r, C v)
    {
        if (r.x == FAB_NO_REF || r.z != epoch)
            return false;
        C.store_slot(rw, r.x, r.y, v);
        return true;
    }
};

// ---- commands (spec 02 §6.2, M4c) ----------------------------------------------------------------
// CommandBuffer<E>: appends commands of type E (schema `commands`) to this batch's own record segment. One
// batch runs on one thread, so there are no atomics. The glue links the segments in
// (job, batch, record) order at the phase's sync point.
public struct CommandBuffer<E>
{
    RWStructuredBuffer<E> buf;
    RWStructuredBuffer<uint> n; // n[0]: commands recorded by this batch (may exceed cap)
    uint cap;

    public __init(RWStructuredBuffer<E> segment, RWStructuredBuffer<uint> counter, uint capacity)
    {
        buf = segment;
        n = counter;
        cap = capacity;
    }

    public void record(E e)
    {
        uint i = n[0];
        if (i < cap)
            buf[i] = e;
        n[0] = i + 1u;
    }
};

// Commands<E>: the commands of a keyed type E whose key names this slot's instance, in recording
// order. A job with a Commands<E> parameter runs only over instances that received at least one command.
public struct Commands<E>
{
    StructuredBuffer<E> ev;
    uint first;
    uint n;

    public __init(StructuredBuffer<E> commands, uint start, uint count)
    {
        ev = commands;
        first = start;
        n = count;
    }

    public uint count() { return n; }
    public E get(uint k) { return ev[first + k]; }
};

// ---- structural commands from jobs (spec 02 §6.3, M4d) -----------------------------------------
// WorldCommands: records structural changes into this batch's own segment; the glue applies
// them at the phase's sync point (despawns, removals, additions; stale handles are dropped).
// Record: [op | payload_words << 8, component, handle lo, handle hi, payload...].
public static const uint WCMD_DESPAWN = 1u;
public static const uint WCMD_REMOVE = 2u;
public static const uint WCMD_ADD = 3u;
public static const uint WCMD_PUSH = 4u;
public static const uint WCMD_CLEAR = 5u;
public static const uint WCMD_REMOVE_AT = 6u;
public static const uint WCMD_SPAWN = 7u;
public static const uint WCMD_CLOCK_SCALE = 8u;
public static const uint WCMD_CLOCK_PAUSE = 9u;
public static const uint WCMD_SPAWN_TEMPLATE = 10u;
public static const uint WCMD_SET = 11u;
public static const uint WCMD_ATTACH = 12u;
public static const uint WCMD_DETACH = 13u;
// id of provisional handles returned by WorldCommands.spawn (in the never-used last id page)
public static const uint FAB_PROVISIONAL_ID = 0xFFFFFFFEu;

public struct WorldCommands
{
    RWStructuredBuffer<uint> w;
    RWStructuredBuffer<uint> n; // n[0]: words used, n[1]: records dropped (segment full)
    uint cap;                   // words

    public __init(RWStructuredBuffer<uint> segment, RWStructuredBuffer<uint> counter, uint capacity)
    {
        w = segment;
        n = counter;
        cap = capacity;
    }

    bool begin(uint op, uint comp, uint64_t h, uint payload, out uint at)
    {
        at = n[0];
        if (at + 4u + payload > cap)
        {
            n[1] = n[1] + 1u;
            return false;
        }
        w[at] = op | (payload << 8);
        w[at + 1u] = comp;
        w[at + 2u] = uint(h);
        w[at + 3u] = uint(h >> 32);
        n[0] = at + 4u + payload;
        return true;
    }

    // Despawns the instance (no-op if the handle is stale by the sync point).
    public void despawn(uint64_t h)
    {
        uint at;
        begin(WCMD_DESPAWN, 0u, h, 0u, at);
    }
    // Removes optional component `comp` (a COMP_* constant from schema.slang).
    public void remove(uint64_t h, uint comp)
    {
        uint at;
        begin(WCMD_REMOVE, comp, h, 0u, at);
    }
    // Adds optional component `comp` with its schema defaults.
    public void add(uint64_t h, uint comp)
    {
        uint at;
        begin(WCMD_ADD, comp, h, 0u, at);
    }
    // LookupN lists (M4f), applied after component additions in record order:
    // appends `v` to the list of component C.
    public void push_value<C : IComponent>(uint64_t h, C v)
    {
        uint at;
        if (begin(WCMD_PUSH, C.id(), h, C.words(), at))
            C.store(w, at + 4u, v);
    }
    // appends an element with the schema defaults
    public void push(uint64_t h, uint comp)
    {
        uint at;
        begin(WCMD_PUSH, comp, h, 0u, at);
    }
    // removes element k (later elements move down; record removals from the back)
    public void remove_at(uint64_t h, uint comp, uint k)
    {
        uint at;
        if (begin(WCMD_REMOVE_AT, comp, h, 1u, at))
            w[at + 4u] = k;
    }
    public void clear(uint64_t h, uint comp)
    {
        uint at;
        begin(WCMD_CLEAR, comp, h, 0u, at);
    }
    // Adds component C (if absent) and sets its value.
    public void add_value<C : IComponent>(uint64_t h, C v)
    {
        uint at;
        if (begin(WCMD_ADD, C.id(), h, C.words(), at))
            C.store(w, at + 4u, v);
    }
    // Clocks (spec 09 §3, TQ1): sets the time scale of clock `clock` (a CLOCK_* constant or a
    // project clock id) against its parent, from the next frame on; game code triggers bullet time
    // with it. Requests apply in record order (the last one wins); the real clock, unknown clocks
    // and negative or non-finite scales are ignored.
    public void set_clock_scale(uint clock, float scale)
    {
        uint at;
        if (begin(WCMD_CLOCK_SCALE, clock, INSTANCE_NULL, 1u, at))
            w[at + 4u] = asuint(scale);
    }
    // Pauses or resumes clock `clock` (and the clocks under it) from the next frame on.
    public void pause_clock(uint clock, bool paused)
    {
        uint at;
        if (begin(WCMD_CLOCK_PAUSE, clock, INSTANCE_NULL, 1u, at))
            w[at + 4u] = paused ? 1u : 0u;
    }
    // Spawns an instance of `pattern` (a PATTERN_* constant from schema.slang) with schema
    // defaults at the sync point (P1, spec 08 §4.5). Returns a provisional handle that later
    // records of this slot may name (add_value, push_value, ...); it is resolved at the sync
    // point. Do not store it in component values. INSTANCE_NULL if the segment is full.
    public uint64_t spawn(uint pattern)
    {
        uint at;
        if (!begin(WCMD_SPAWN, pattern, INSTANCE_NULL, 0u, at))
            return INSTANCE_NULL;
        return (uint64_t(at) << 32) | uint64_t(FAB_PROVISIONAL_ID);
    }
    // Spawns an instance from template `t` (a TEMPLATE_* constant, spec 10 §5.1): one record; the
    // template's pattern, values and pool apply at the sync point. Provisional handle as `spawn`.
    public uint64_t spawn_template(uint t)
    {
        uint at;
        if (!begin(WCMD_SPAWN_TEMPLATE, t, INSTANCE_NULL, 0u, at))
            return INSTANCE_NULL;
        return (uint64_t(at) << 32) | uint64_t(FAB_PROVISIONAL_ID);
    }
    // Sets one field (a FIELD_<C>_<f> constant) at the sync point, after spawns and additions:
    // spawn overrides, or a write into another instance that needs no ordering.
    public void set(uint64_t h, uint field, float v) { uint at; if (begin(WCMD_SET, field, h, 1u, at)) w[at + 4u] = asuint(v); }
    public void set(uint64_t h, uint field, float2 v) { uint at; if (begin(WCMD_SET, field, h, 2u, at)) { w[at + 4u] = asuint(v.x); w[at + 5u] = asuint(v.y); } }
    public void set(uint64_t h, uint field, float3 v)
    {
        uint at;
        if (begin(WCMD_SET, field, h, 3u, at)) { w[at + 4u] = asuint(v.x); w[at + 5u] = asuint(v.y); w[at + 6u] = asuint(v.z); }
    }
    public void set(uint64_t h, uint field, float4 v)
    {
        uint at;
        if (begin(WCMD_SET, field, h, 4u, at)) { w[at + 4u] = asuint(v.x); w[at + 5u] = asuint(v.y); w[at + 6u] = asuint(v.z); w[at + 7u] = asuint(v.w); }
    }
    public void set(uint64_t h, uint field, uint v) { uint at; if (begin(WCMD_SET, field, h, 1u, at)) w[at + 4u] = v; }
    public void set(uint64_t h, uint field, int v) { uint at; if (begin(WCMD_SET, field, h, 1u, at)) w[at + 4u] = asuint(v); }
    public void set(uint64_t h, uint field, uint64_t v) { uint at; if (begin(WCMD_SET, field, h, 2u, at)) { w[at + 4u] = uint(v); w[at + 5u] = uint(v >> 32); } }
    public void set(uint64_t h, uint field, uint2 v) { uint at; if (begin(WCMD_SET, field, h, 2u, at)) { w[at + 4u] = v.x; w[at + 5u] = v.y; } }
    public void set(uint64_t h, uint field, uint4 v)
    {
        uint at;
        if (begin(WCMD_SET, field, h, 4u, at)) { w[at + 4u] = v.x; w[at + 5u] = v.y; w[at + 6u] = v.z; w[at + 7u] = v.w; }
    }
    // Relations (spec 10 §8.2): attaches `child` to `parent` under relation `rel` (a REL_*
    // constant), leaving its previous parent; both sides change together at the sync point.
    public void attach(uint64_t child, uint64_t parent, uint rel)
    {
        uint at;
        if (begin(WCMD_ATTACH, rel, child, 2u, at)) { w[at + 4u] = uint(parent); w[at + 5u] = uint(parent >> 32); }
    }
    public void detach(uint64_t child, uint rel) { uint at; begin(WCMD_DETACH, rel, child, 0u, at); }
};

// ---- gameplay (spec 10) --------------------------------------------------------------------------
// PlayerInput buttons (§3.3): bit 0 held, bit 1 pressed this frame, bit 2 released this frame.
public static const uint INPUT_HELD = 1u;
public static const uint INPUT_PRESSED = 2u;
public static const uint INPUT_RELEASED = 4u;

// A scope's handle table (§7.2), written by the host: the global (h[0]), the teams, or the
// player slots (`mask`: occupied slots).
public struct ScopeTable
{
    public uint64_t h[8];
    public uint n;
    public uint mask;
};

// `Global<C>`: component C of the global singleton.
public struct Global<C : IComponent>
{
    Lookup<C> l;
    uint64_t h;
    public __init(Lookup<C> lookup, ScopeTable t) { l = lookup; h = t.h[0]; }
    public uint64_t handle() { return h; }
    public bool get(out C v) { return l.get(h, v); }
    public C value() { C v; l.get(h, v); return v; }
};

// `Teams<C>`: component C of each team singleton, by team index.
public struct Teams<C : IComponent>
{
    Lookup<C> l;
    ScopeTable t;
    public __init(Lookup<C> lookup, ScopeTable table) { l = lookup; t = table; }
    public uint count() { return t.n; }
    public uint64_t handle(uint k) { return k < t.n ? t.h[k] : INSTANCE_NULL; }
    public bool get(uint k, out C v) { return l.get(handle(k), v); }
};

// `Players<C>`: component C of each joined player, by slot.
public struct Players<C : IComponent>
{
    Lookup<C> l;
    ScopeTable t;
    public __init(Lookup<C> lookup, ScopeTable table) { l = lookup; t = table; }
    public uint count() { return countbits(t.mask); }
    // the i-th occupied slot
    public uint slot(uint i)
    {
        uint m = t.mask;
        for (uint k = 0u; k < i; ++k)
            m &= m - 1u;
        return m == 0u ? 8u : firstbitlow(m);
    }
    public bool has(uint s) { return s < 8u && ((t.mask >> s) & 1u) != 0u; }
    public uint64_t handle(uint s) { return has(s) ? t.h[s] : INSTANCE_NULL; }
    public bool get(uint s, out C v) { return l.get(handle(s), v); }
};

// `[Parent("Child.ref")] Parent<C>`: component C of the instance the slot's InstanceRef field
// names (relation child -> parent, §8.3), resolved by the glue.
public struct Parent<C : IComponent>
{
    Lookup<C> l;
    uint64_t h;
    public __init(Lookup<C> lookup, uint64_t parent) { l = lookup; h = parent; }
    public uint64_t handle() { return h; }
    public bool has() { return l.has(h); }
    public bool get(out C v) { return l.get(h, v); }
};

// `[Children("Parent.list")] Children<C>`: component C of each instance in the slot's
// InstanceRef list (relation parent -> children, §8.3). `RWChildren<C>` also writes them: a 1:n
// relation gives every child one parent, so parents never share a child and need no coloring.
public struct Children<C : IComponent>
{
    Span<uint64_t> list;
    Lookup<C> l;
    public __init(Span<uint64_t> s, Lookup<C> lookup) { list = s; l = lookup; }
    public uint count() { return list.count(); }
    public uint64_t handle(uint k) { return list.get(k); }
    public bool get(uint k, out C v) { return l.get(list.get(k), v); }
};

public struct RWChildren<C : IComponent>
{
    Span<uint64_t> list;
    RWLookup<C> l;
    public __init(Span<uint64_t> s, RWLookup<C> lookup) { list = s; l = lookup; }
    public uint count() { return list.count(); }
    public uint64_t handle(uint k) { return list.get(k); }
    public bool get(uint k, out C v) { return l.get(list.get(k), v); }
    public bool set(uint k, C v) { return l.set(list.get(k), v); }
};

// ---- per-instance arrays (spec 02 §1.1, M4e) ----------------------------------------------------
// Span<T>: read-only view of one field's elements for this slot's instance (LinearN: the
// repeat; LookupN: the list, M4f). Indices past the
// capacity are clamped (reads) or ignored (writes), never out of the instance.
public struct Span<T>
{
    StructuredBuffer<T> b;
    uint base;
    uint n;
    uint cap;

    public __init(StructuredBuffer<T> column, uint first, uint count, uint capacity)
    {
        b = column;
        base = capacity == 0u ? 0u : first; // an empty list may start at the pool's end
        n = min(count, capacity);
        cap = capacity;
    }

    // elements in use (the `used` count of a counted LinearN, else the capacity)
    public uint count() { return n; }
    // elements per instance (LinearN `repeat`)
    public uint capacity() { return cap; }
    public T get(uint k) { return b[base + (cap == 0u ? 0u : min(k, cap - 1u))]; }
};

// RWSpan<T>: read-write view; the job owns its slot's elements.
public struct RWSpan<T>
{
    RWStructuredBuffer<T> b;
    uint base;
    uint n;
    uint cap;

    public __init(RWStructuredBuffer<T> column, uint first, uint count, uint capacity)
    {
        b = column;
        base = capacity == 0u ? 0u : first; // an empty list may start at the pool's end
        n = min(count, capacity);
        cap = capacity;
    }

    public uint count() { return n; }
    public uint capacity() { return cap; }
    public T get(uint k) { return b[base + (cap == 0u ? 0u : min(k, cap - 1u))]; }
    public void set(uint k, T v)
    {
        if (k < cap)
            b[base + k] = v;
    }
};

// ---- spatial domains (spec 01 §5.5, 02 §5, M6a) ----------------------------------------------------
// Domain indexes are cell-sorted snapshots built by the glue at the start of every phase that
// queries them: `cells` (index lo, index hi, first entry, entries) sorted by row-major cell index
// (x fastest), a dense prefix table for small grids, then per
// entry the instance id and the snapshotted key and group fields. Generated `Region_<domain>`
// structs (schema.slang) read them; neighbors are as of the last sync point.
// Cell coordinate of `v` on an axis: floor((v - lo) * inv), clamped to [0, cells).
public uint fab_cell_coord(float v, float lo, float inv, uint cells)
{
    float t = floor((v - lo) * inv);
    if (t < 0.0)
        return 0u;
    if (t >= float(cells))
        return cells - 1u;
    return uint(t);
}

// First cell table position whose index is >= `key` (binary search; `n` if none).
public uint fab_cell_lower_bound(StructuredBuffer<uint4> cells, uint n, uint64_t key)
{
    uint lo = 0u;
    uint hi = n;
    while (lo < hi)
    {
        uint mid = (lo + hi) >> 1;
        uint4 c = cells[mid];
        if (((uint64_t(c.y) << 32) | uint64_t(c.x)) < key)
            lo = mid + 1u;
        else
            hi = mid;
    }
    return lo;
}

// ---- asset blobs (spec 09 §4.4, A0) ---------------------------------------------------------------
// Asset<T>: read-only blobs of an asset type T (schema `assets`), stored in the fabric (index
// block per type, blobs in slabs or blocks of their own) and read through the arena words, on the
// CPU and from the GPU mirror alike. Addressed by id (dense per type, in upload order). Reads never
// leave the store: an unknown id has no elements and reads zero, element indices are clamped.
// Index block: header word 8 = blob count; entries at word 16 + 4 id = (block, byte offset,
// elements, flags).
public struct Asset<T : IComponent>
{
    StructuredBuffer<uint> w;
    uint shift;
    uint ix; // first word of the index block, 0: no blobs yet

    public __init(StructuredBuffer<uint> words, uint block_shift, uint index_block)
    {
        w = words;
        shift = block_shift;
        ix = index_block << block_shift;
    }

    // number of blobs of this type
    public uint assets() { return ix == 0u ? 0u : w[ix + 8u]; }
    public bool has(uint id) { return id < assets(); }
    // elements of blob `id` (0 if it does not exist)
    public uint count(uint id) { return id < assets() ? w[ix + 16u + 4u * id + 2u] : 0u; }
    // element k of blob `id`, clamped to its last element (zero for an empty or unknown blob)
    public T get(uint id, uint k)
    {
        uint n = count(id);
        if (n == 0u)
            return T.zero();
        uint e = ix + 16u + 4u * id;
        return T.load_c(w, w[e] << shift, w[e + 1u] + min(k, n - 1u) * T.stride());
    }
};

// ---- animation (spec 09 §4, A1) ----------------------------------------------------------------
// Contributions<E>: the contributions to one instance's animated value that its resolver
// combines: the routed commands of the track path (sorted by record order), or the single
// sample of the instance's animator. Resolvers are ordinary jobs taking this parameter; the glue
// runs each one for both paths (spec 09 §4.2).
public struct Contributions<E : IComponent>
{
    StructuredBuffer<E> ev;
    uint first;
    uint n;
    E own;
    uint single;

    public __init(StructuredBuffer<E> commands, uint start, uint count)
    {
        ev = commands;
        first = start;
        n = count;
        own = E.zero();
        single = 0u;
    }
    public __init(E one)
    {
        first = 0u;
        n = 1u;
        own = one;
        single = 1u;
    }

    public uint count() { return n; }
    public E get(uint k) { return single != 0u ? own : ev[first + k]; }
};

// Wrap modes of animators and tracks (`wrap` field) and contribution modes (`mode` field).
public static const uint ANIM_LOOP = 0u;
public static const uint ANIM_CLAMP = 1u;
public static const uint ANIM_PINGPONG = 2u;
public static const uint ANIM_BLEND = 0u;    // weighted blend over the layers below
public static const uint ANIM_ADD = 1u;      // added (rotations: applied) after the layer's blend
public static const uint ANIM_NONE = 0xFFFFFFFFu; // no clip (an animator's `next` when not crossfading)

// An animator's or track's `time` is its position on the clip's timeline: [0, len] (clamp),
// [0, len) (loop) or [0, 2 len) (ping-pong, the second half played backwards).
public float fab_anim_period(float len, uint wrap) { return wrap == ANIM_PINGPONG ? 2.0 * len : len; }

// Position after moving by `d` (local time scaled by speed) from `p`.
public float fab_anim_advance(float p, float d, float len, uint wrap)
{
    if (len <= 0.0)
        return 0.0;
    float q = p + d;
    if (wrap == ANIM_CLAMP)
        return clamp(q, 0.0, len);
    float per = fab_anim_period(len, wrap);
    q = q - floor(q / per) * per;
    return q >= per || q < 0.0 ? 0.0 : q;
}

// Clip time at position `p`.
public float fab_anim_local(float p, float len, uint wrap) { return wrap == ANIM_PINGPONG && p > len ? 2.0 * len - p : p; }

// True if moving from position `p0` by `d` (|d| below one period) crosses the key at clip time
// `kt`: forward (p0, p0 + d], backward [p0 + d, p0); ping-pong crosses inner keys twice per period.
public bool fab_anim_crossed(float p0, float d, float kt, float len, uint wrap)
{
    if (d == 0.0 || len <= 0.0)
        return false;
    if (wrap == ANIM_CLAMP)
    {
        float p1 = clamp(p0 + d, 0.0, len);
        return d > 0.0 ? (kt > p0 && kt <= p1) : (kt < p0 && kt >= p1);
    }
    float per = fab_anim_period(len, wrap);
    float p1 = p0 + d;
    for (uint m = 0u; m < 2u; ++m)
    {
        if (m == 1u && (wrap != ANIM_PINGPONG || kt >= len || kt <= 0.0))
            break; // the turning points are crossed once
        float k = m == 0u ? kt : 2.0 * len - kt;
        for (int s = -1; s <= 1; ++s)
        {
            float x = k + float(s) * per;
            if (d > 0.0 ? (x > p0 && x <= p1) : (x < p0 && x >= p1))
                return true;
        }
    }
    return false;
}

// Quaternions (x, y, z, w).
public float4 fab_quat_mul(float4 a, float4 b)
{
    return float4(a.w * b.x + b.w * a.x + a.y * b.z - a.z * b.y,
                  a.w * b.y + b.w * a.y + a.z * b.x - a.x * b.z,
                  a.w * b.z + b.w * a.z + a.x * b.y - a.y * b.x,
                  a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z);
}

// Shortest-arc spherical interpolation (normalized lerp when the keys are nearly equal).
public float4 fab_quat_slerp(float4 a, float4 b, float s)
{
    float c = dot(a, b);
    if (c < 0.0)
    {
        b = -b;
        c = -c;
    }
    if (c > 0.9995)
        return normalize(a + (b - a) * s);
    float th = acos(c);
    float sn = sin(th);
    return (a * sin((1.0 - s) * th) + b * sin(s * th)) / sn;
}
