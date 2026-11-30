// The gameplay module's library (spec 10, spec 14 §5), part of every job's `schema` module when
// the project uses the gameplay module.

// Player.source (se_game::input)
public static const uint SOURCE_NONE = 0u;
public static const uint SOURCE_LOCAL = 1u;
public static const uint SOURCE_AI = 2u;
public static const uint SOURCE_REMOTE = 3u;
// Player.device: the keyboard and mouse, gamepad k (DEVICE_PAD0 + k), every device (one player)
public static const uint DEVICE_KBM = 0u;
public static const uint DEVICE_PAD0 = 1u;
public static const uint DEVICE_ALL = 255u;

// The values of a tuning group, a row of a tuning table (asset blob 0 of the group's type).
public T tuning<T : IComponent>(Asset<T> a) { return a.get(0u, 0u); }
public T row<T : IComponent>(Asset<T> a, uint k) { return a.get(0u, k); }

// The player table (spec 14 §6): slot k's handle.
public uint64_t slot_handle(PlayerSlots t, uint k)
{
    switch (k)
    {
    case 0u: return t.p0;
    case 1u: return t.p1;
    case 2u: return t.p2;
    case 3u: return t.p3;
    case 4u: return t.p4;
    case 5u: return t.p5;
    case 6u: return t.p6;
    case 7u: return t.p7;
    default: return INSTANCE_NULL;
    }
}

public void slot_set(inout PlayerSlots t, uint k, uint64_t h)
{
    switch (k)
    {
    case 0u: t.p0 = h; break;
    case 1u: t.p1 = h; break;
    case 2u: t.p2 = h; break;
    case 3u: t.p3 = h; break;
    case 4u: t.p4 = h; break;
    case 5u: t.p5 = h; break;
    case 6u: t.p6 = h; break;
    case 7u: t.p7 = h; break;
    default: break;
    }
}

// `Players<C>` (§7.2): component C of each joined player, by slot. The table is the gameplay
// module's PlayerSlots singleton; a slot counts while its player is alive.
public struct Players<C : IComponent>
{
    Lookup<C> l;
    Lookup<PlayerSlots> s;
    uint64_t table;
    public __init(Lookup<C> lookup, Lookup<PlayerSlots> slots, StructuredBuffer<uint> t) { l = lookup; s = slots; table = fab_global<PlayerSlots>(t); }
    public uint64_t handle(uint k)
    {
        PlayerSlots t;
        if (k >= 8u || !s.get(table, t) || ((t.mask >> k) & 1u) == 0u)
            return INSTANCE_NULL;
        return slot_handle(t, k);
    }
    public bool get(uint k, out C v) { return l.get(handle(k), v); }
    public bool has(uint k) { C v; return get(k, v); }
    public uint count()
    {
        uint n = 0u;
        for (uint k = 0u; k < 8u; ++k)
            n += has(k) ? 1u : 0u;
        return n;
    }
    // the i-th occupied slot (8: none)
    public uint slot(uint i)
    {
        for (uint k = 0u; k < 8u; ++k)
        {
            if (!has(k))
                continue;
            if (i == 0u)
                return k;
            i -= 1u;
        }
        return 8u;
    }
};

// `Teams<C>` (§7.2): component C of each team singleton, by team index (the gameplay module's
// TeamSlots, written once at install).
public struct Teams<C : IComponent>
{
    Lookup<C> l;
    TeamSlots t;
    public __init(Lookup<C> lookup, Lookup<TeamSlots> slots, StructuredBuffer<uint> table)
    {
        l = lookup;
        if (!slots.get(fab_global<TeamSlots>(table), t))
            t.n = 0u;
    }
    public uint count() { return t.n; }
    public uint64_t handle(uint k)
    {
        if (k >= t.n)
            return INSTANCE_NULL;
        switch (k)
        {
        case 0u: return t.t0;
        case 1u: return t.t1;
        case 2u: return t.t2;
        case 3u: return t.t3;
        case 4u: return t.t4;
        case 5u: return t.t5;
        case 6u: return t.t6;
        default: return t.t7;
        }
    }
    public bool get(uint k, out C v) { return l.get(handle(k), v); }
};

// The pawns of the player slots (§7.2).
public struct Pawns
{
    Players<Player> p;
    public __init(Lookup<Player> lookup, Lookup<PlayerSlots> slots, StructuredBuffer<uint> t) { p = Players<Player>(lookup, slots, t); }
    public uint count() { return p.count(); }
    public uint64_t handle(uint k)
    {
        Player v;
        return p.get(k, v) ? v.pawn : INSTANCE_NULL;
    }
};

// Possess (§7.1): the player controls the pawn (relation "pawn").
public void possess(WorldCommands w, uint64_t player, uint64_t pawn) { w.attach(pawn, player, REL_pawn); }
