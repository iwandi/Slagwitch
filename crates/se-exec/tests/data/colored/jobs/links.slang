// P0 (spec 08 §4): position-based distance links between masses, solved Gauss-Seidel style
// per graph color. `a` goes through the handle, `b` through the reference resolved in prep.
import fabric;
import schema;

[Job("prep")]
[Phase("prep")]
void prep([Field("Link.b")] uint64_t b, [Field("Link.rb")] out uint3 rb, Lookup<Mass> m)
{
    rb = m.resolve(b);
}

[Job("relax")]
[Phase("solve")]
[Colored("Link.a,Link.b")]
void relax([Field("Link.a")] uint64_t a, [Field("Link.rb")] uint3 rb, [Field("Link.rest")] float rest,
           [Field("Link.hits")] inout uint hits, RWLookup<Mass> m)
{
    Mass ma, mb;
    if (!m.get(a, ma) || !m.get_at(rb, mb))
        return;
    float s = ma.w + mb.w;
    if (s <= 0.0)
        return;
    float d = mb.x - ma.x - rest;
    ma.x += d * ma.w / s;
    mb.x -= d * mb.w / s;
    m.set(a, ma);
    m.set_at(rb, mb);
    hits += 1u;
}

[Job("clock")]
[Phase("solve")]
void clock([Field("Clock.sum")] inout uint sum, [Field("Clock.steps")] out uint steps, Frame frame)
{
    sum += frame.step + 1u;
    steps = frame.steps;
}
