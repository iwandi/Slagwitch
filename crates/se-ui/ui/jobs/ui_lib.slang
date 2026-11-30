// The UI module's text library (spec 11 §6.4, spec 14 §5), part of every job's `schema` module
// when the project uses the UI module: build a `UiString`, compare it with what a `UiText` shows,
// write it with records only when it differs.
public struct UiString
{
    public uint4 c[4];
    public uint len;
};

public UiString ui_string()
{
    UiString s;
    s.c[0] = uint4(0u);
    s.c[1] = uint4(0u);
    s.c[2] = uint4(0u);
    s.c[3] = uint4(0u);
    s.len = 0u;
    return s;
}

// Appends a Latin-1 character (up to 64).
public void ui_push(inout UiString s, uint ch)
{
    if (s.len >= 64u)
        return;
    uint i = s.len;
    s.c[i >> 4][(i >> 2) & 3u] |= (ch & 0xFFu) << ((i & 3u) * 8u);
    s.len = i + 1u;
}

// Appends `n` characters packed like UiText (static strings).
public void ui_push_words(inout UiString s, uint4 w0, uint4 w1, uint4 w2, uint4 w3, uint n)
{
    uint4 w[4] = { w0, w1, w2, w3 };
    for (uint i = 0u; i < n; ++i)
        ui_push(s, (w[i >> 4][(i >> 2) & 3u] >> ((i & 3u) * 8u)) & 0xFFu);
}

// Appends `v` in decimal, at least `digits` digits (zero padded).
public void ui_push_uint(inout UiString s, uint v, uint digits = 1u)
{
    uint d[10];
    uint n = 0u;
    do
    {
        d[n] = v % 10u;
        v /= 10u;
        n += 1u;
    } while (v != 0u && n < 10u);
    for (uint k = n; k < min(digits, 10u); ++k)
        ui_push(s, 48u);
    for (uint k = n; k > 0u; --k)
        ui_push(s, 48u + d[k - 1u]);
}

// Appends `v` with thousands separators.
public void ui_push_grouped(inout UiString s, uint v, uint sep = 44u)
{
    uint d[10];
    uint n = 0u;
    do
    {
        d[n] = v % 10u;
        v /= 10u;
        n += 1u;
    } while (v != 0u && n < 10u);
    for (uint k = n; k > 0u; --k)
    {
        ui_push(s, 48u + d[k - 1u]);
        if (k > 1u && (k - 1u) % 3u == 0u)
            ui_push(s, sep);
    }
}

public bool ui_same(UiText t, UiString s)
{
    return t.len == s.len && all(t.c0 == s.c[0]) && all(t.c1 == s.c[1]) && all(t.c2 == s.c[2]) && all(t.c3 == s.c[3]);
}

// Writes `s` into the UiText of `h` at the sync point (5 records).
public void ui_set_text(WorldCommands world, uint64_t h, UiString s)
{
    world.set(h, FIELD_UiText_len, s.len);
    world.set(h, FIELD_UiText_c0, s.c[0]);
    world.set(h, FIELD_UiText_c1, s.c[1]);
    world.set(h, FIELD_UiText_c2, s.c[2]);
    world.set(h, FIELD_UiText_c3, s.c[3]);
}

// Writes `s` if `t` (the current text of `h`) shows something else; true if it wrote.
public bool ui_update_text(WorldCommands world, uint64_t h, UiText t, UiString s)
{
    if (ui_same(t, s))
        return false;
    ui_set_text(world, h, s);
    return true;
}

// Appends `v` with `decimals` digits after the point (rounded; negative values get a minus).
public void ui_push_fixed(inout UiString s, float v, uint decimals = 2u)
{
    if (v < 0.0)
    {
        ui_push(s, 45u);
        v = -v;
    }
    uint scale = 1u;
    for (uint k = 0u; k < min(decimals, 6u); ++k)
        scale *= 10u;
    uint n = uint(v * float(scale) + 0.5);
    ui_push_uint(s, n / scale);
    if (decimals > 0u)
    {
        ui_push(s, 46u);
        ui_push_uint(s, n % scale, min(decimals, 6u));
    }
}
