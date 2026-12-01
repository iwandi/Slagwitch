// Kernel test (spec 15 §2): uniforms, inputs, outputs that grow, scratch, error codes.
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
