// Kernel test (spec 15 §2): uniforms, inputs, outputs that grow in chunks, scratch, error codes,
// starting over and resuming when the magazine runs out.
import fabric;
import schema;
import kernel;

struct Params
{
    uint n;
    float scale;
};

[Kernel("squares")]
uint squares(Params p, In<float> xs, Out<float> ys, Out<Item> items, Scratch<uint> tmp)
{
    // working memory: three words per element, or call again
    if (!tmp.resize(p.n * 3u))
        return 0u;
    for (uint i = 0u; i < p.n; ++i)
        tmp[3u * i + 2u] = i * i;
    for (uint i = 0u; i < p.n; ++i)
    {
        ys.push(xs[i % max(xs.count(), 1u)] * p.scale + float(tmp[3u * i + 2u]));
        Item it;
        it.a = i;
        it.h = uint64_t(i) << 40;
        it.p = float3(float(i), 0.0, 1.0);
        items.push(it);
    }
    return p.n == 13u ? 7u : 0u;
}

[Kernel("count_up")]
void count_up(uint n, Out<uint> v)
{
    for (uint i = 0u; i < n; ++i)
        v.push(n - i);
}

// A large output without State: starts over with a larger magazine when it runs out.
[Kernel("fill")]
void fill(uint n, Out<uint> v)
{
    for (uint i = 0u; i < n; ++i)
        v.push(i * 3u);
}

struct FillState
{
    uint i;
    uint runs;
};

// The same, resumable: saves where it is when a push finds no chunk and continues on the next call.
[Kernel("fill_resume")]
uint fill_resume(uint n, Out<uint> v, Out<uint> entries, State<FillState> st)
{
    FillState s = st.get();
    s.runs += 1u;
    entries.push(s.i);
    for (; s.i < n; ++s.i)
    {
        if (v.push(s.i * 3u) == 0xFFFFFFFFu)
        {
            st.set(s);
            return KERNEL_MORE;
        }
    }
    st.set(s);
    return 0u;
}

// Random access across chunks: element i of a permutation gets i, then every element is read back.
[Kernel("scatter")]
uint scatter(uint n, Out<uint> v, Out<Item> items)
{
    if (!v.resize(n) || !items.resize(n))
        return 0u;
    for (uint k = 0u; k < n; ++k)
    {
        uint i = (k * 7919u) % n;
        v[i] = i;
        Item it;
        it.a = i;
        it.h = (uint64_t(i) << 32) | 0x5555u;
        it.p = float3(float(i), -1.0, 2.0);
        items[i] = it;
    }
    for (uint i = 0u; i < n; ++i)
        if (v[i] != i || items[i].a != i || items[i].h != ((uint64_t(i) << 32) | 0x5555u))
            return 9u;
    return 0u;
}

// Flat arrays: random access at base + i * stride. Without State: a refused resize starts over.
[Kernel("flat_scatter")]
uint flat_scatter(uint n, Flat<uint> v, Flat<Item> items)
{
    // ask for everything before giving up, so one restart makes room for all of it
    bool room = v.resize(n);
    room = items.resize(n) && room;
    if (!room)
        return 0u;
    for (uint k = 0u; k < n; ++k)
    {
        uint i = (k * 7919u) % n;
        v[i] = i * 5u;
        Item it;
        it.a = i;
        it.h = (uint64_t(i) << 32) | 0x7777u;
        it.p = float3(float(i), 3.0, -2.0);
        items[i] = it;
    }
    for (uint i = 0u; i < n; ++i)
        if (v[i] != i * 5u || items[i].h != ((uint64_t(i) << 32) | 0x7777u))
            return 9u;
    return 0u;
}

// A resumable kernel pushing into a flat array: refused pushes return KERNEL_MORE; the host gives
// the array a larger run (keeping its contents) and the kernel continues.
[Kernel("flat_resume")]
uint flat_resume(uint n, Flat<uint> v, State<FillState> st)
{
    FillState s = st.get();
    s.runs += 1u;
    for (; s.i < n; ++s.i)
    {
        if (v.push(s.i ^ 0xABCDu) == 0xFFFFFFFFu)
        {
            st.set(s);
            return KERNEL_MORE;
        }
    }
    st.set(s);
    return 0u;
}
