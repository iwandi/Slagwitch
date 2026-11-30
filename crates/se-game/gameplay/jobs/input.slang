// Devices become players and PlayerInput (spec 10 §3, spec 14 §6): the gameplay module's input
// jobs, built when the project has input actions (input/*.ron). The app writes InputDevices; the
// binding table and the rules are asset blobs se-game compiles from the input config.
//   players  player_slots (join-in, leave, AI fill, attract mode), input_map (bindings ->
//            PlayerInput of local players; AI players are driven by the game's own jobs)
import fabric;
import schema;

bool key_down(InputDevices d, uint vk) { return ((d.keys[(vk >> 5) & 7u] >> (vk & 31u)) & 1u) != 0u; }
bool key_pressed(InputDevices d, uint vk) { return key_down(d, vk) && ((d.keys_prev[(vk >> 5) & 7u] >> (vk & 31u)) & 1u) == 0u; }
bool pad_on(InputDevices d, uint k) { return ((d.connected >> k) & 1u) != 0u; }
bool pad_pressed(InputDevices d, uint k, uint bits) { return (d.buttons[k] & bits) != 0u && (d.buttons_prev[k] & bits) == 0u; }

// ---- slots -------------------------------------------------------------------------------------
uint64_t join_slot(WorldCommands world, uint slot, uint source, uint device)
{
    uint64_t p = spawn_player(world);
    world.set(p, FIELD_Player_slot, slot);
    world.set(p, FIELD_Player_source, source);
    world.set(p, FIELD_Player_device, device);
    return p;
}

// Local multiplayer (`players.max` > 1): Enter or Start / A joins (into an AI slot first), Backspace,
// Back or a disconnect leaves; the AI keeps `ai_min` players while fewer humans play. One player:
// every device drives slot 0, the AI takes over after `attract_after` idle frames.
[Job("player_slots")]
[Phase("players")]
[With("SlotPolicy")]
[After("player_table")]
void player_slots([Field("SlotPolicy.idle")] inout uint idle, Global<PlayerSlots> table, Lookup<Player> players, Global<InputDevices> devices,
                  Asset<InputRules> rules_a, [Spawns(8, 3)] WorldCommands world)
{
    InputRules r = rules_a.get(0u, 0u);
    if (r.max == 0u)
        return; // no `players` in the input config: the host joins players
    InputDevices d = devices.value();
    PlayerSlots t = table.value();
    uint64_t h[8];
    uint src[8];
    uint dev[8];
    for (uint s = 0u; s < 8u; ++s)
    {
        h[s] = INSTANCE_NULL;
        src[s] = SOURCE_NONE;
        dev[s] = 0u;
        Player p;
        uint64_t x = slot_handle(t, s);
        if (((t.mask >> s) & 1u) != 0u && players.get(x, p))
        {
            h[s] = x;
            src[s] = p.source;
            dev[s] = p.device;
        }
    }
    bool active = d.kbm_active != 0u;
    for (uint k = 0u; k < 4u; ++k)
    {
        if (!pad_on(d, k))
            continue;
        float4 m = abs(float4(d.left_x[k], d.left_y[k], d.right_x[k], d.right_y[k]));
        active = active || d.buttons[k] != 0u || any(m > 0.3) || d.lt[k] > 0.3 || d.rt[k] > 0.3;
    }
    if (r.max <= 1u)
    {
        idle = active ? 0u : min(idle + 1u, 0xFFFFFFF0u);
        bool ai = r.ai_min > 0u && r.attract_after > 0u && idle >= r.attract_after;
        uint want = ai ? SOURCE_AI : SOURCE_LOCAL;
        if (h[0] == INSTANCE_NULL)
            join_slot(world, 0u, want, DEVICE_ALL);
        else if (src[0] != want || dev[0] != DEVICE_ALL)
        {
            world.set(h[0], FIELD_Player_source, want);
            world.set(h[0], FIELD_Player_device, DEVICE_ALL);
        }
        return;
    }
    uint max = min(r.max, min(PLAYER_MAX, 8u));
    // leaving
    for (uint s = 0u; s < max; ++s)
    {
        if (src[s] != SOURCE_LOCAL)
            continue;
        bool leave = dev[s] == DEVICE_KBM ? key_pressed(d, r.leave_key)
                                          : dev[s] >= 1u && dev[s] <= 4u && (pad_pressed(d, dev[s] - 1u, r.leave_pad) || !pad_on(d, dev[s] - 1u));
        if (leave)
        {
            world.despawn(h[s]);
            h[s] = INSTANCE_NULL;
            src[s] = SOURCE_NONE;
        }
    }
    // joining: the keyboard, then the pads; an AI slot is taken over first (its player stays)
    for (uint j = 0u; j < 5u; ++j)
    {
        uint device = j == 0u ? DEVICE_KBM : j;
        bool wants = j == 0u ? key_pressed(d, r.join_key) : pad_on(d, j - 1u) && pad_pressed(d, j - 1u, r.join_pad);
        if (!wants)
            continue;
        bool assigned = false;
        for (uint s = 0u; s < max; ++s)
            assigned = assigned || (src[s] == SOURCE_LOCAL && dev[s] == device);
        if (assigned)
            continue;
        uint free = 8u;
        for (uint s = 0u; s < max && free == 8u; ++s)
            if (src[s] == SOURCE_AI)
                free = s;
        for (uint s = 0u; s < max && free == 8u; ++s)
            if (h[s] == INSTANCE_NULL && src[s] == SOURCE_NONE)
                free = s;
        if (free == 8u)
            continue;
        if (src[free] == SOURCE_AI)
        {
            world.set(h[free], FIELD_Player_source, SOURCE_LOCAL);
            world.set(h[free], FIELD_Player_device, device);
        }
        else
            join_slot(world, free, SOURCE_LOCAL, device);
        src[free] = SOURCE_LOCAL;
        dev[free] = device;
    }
    // AI fill: keep ai_min players while fewer humans play
    uint humans = 0u;
    uint ais = 0u;
    for (uint s = 0u; s < max; ++s)
    {
        humans += src[s] == SOURCE_LOCAL ? 1u : 0u;
        ais += src[s] == SOURCE_AI ? 1u : 0u;
    }
    uint want = min(r.ai_min > humans ? r.ai_min - humans : 0u, max);
    for (uint s = max; s > 0u && ais > want; --s)
    {
        if (src[s - 1u] == SOURCE_AI)
        {
            world.despawn(h[s - 1u]);
            src[s - 1u] = SOURCE_NONE;
            ais -= 1u;
        }
    }
    for (uint s = 0u; s < max && ais < want; ++s)
    {
        if (h[s] == INSTANCE_NULL && src[s] == SOURCE_NONE)
        {
            join_slot(world, s, SOURCE_AI, DEVICE_ALL);
            src[s] = SOURCE_AI;
            ais += 1u;
        }
    }
}

// ---- action mapping ----------------------------------------------------------------------------
// A binding's raw value: (pressed-ness in [0, 1], axis). Keyboard and mouse bindings read nothing
// for a pad device and the reverse; `pads` is the bit set of the device's pads.
float3 binding_read(InputBinding b, InputDevices d, bool kbm, uint pads, bool anchored, float2 anchor)
{
    uint4 c = b.code;
    if (b.kind == 1u)
    {
        float v = kbm && key_down(d, c.x) ? 1.0 : 0.0;
        return float3(v, v, 0.0);
    }
    if (b.kind == 2u)
    {
        float v = (kbm && key_down(d, c.y) ? 1.0 : 0.0) - (kbm && key_down(d, c.x) ? 1.0 : 0.0);
        return float3(abs(v), v, 0.0);
    }
    if (b.kind == 3u)
    {
        float k[4];
        for (uint i = 0u; i < 4u; ++i)
            k[i] = kbm && key_down(d, c[i]) ? 1.0 : 0.0;
        float2 v = float2(k[3] - k[2], k[0] - k[1]);
        float l = length(v);
        if (l > 1.0)
            v /= l;
        return float3(min(l, 1.0), v);
    }
    if (b.kind == 4u)
    {
        float v = kbm && ((d.mouse >> c.x) & 1u) != 0u ? 1.0 : 0.0;
        return float3(v, v, 0.0);
    }
    if (b.kind == 5u)
        return kbm ? float3(1.0, d.cursor) : float3(0.0);
    if (b.kind == 6u)
    {
        if (!kbm || !anchored)
            return float3(0.0);
        float2 v = d.cursor - anchor;
        float l = length(v);
        return l > 1e-4 ? float3(1.0, v / l) : float3(0.0);
    }
    float3 best = float3(0.0);
    for (uint k = 0u; k < 4u; ++k)
    {
        if (((pads >> k) & 1u) == 0u || !pad_on(d, k))
            continue;
        float3 v = float3(0.0);
        if (b.kind == 7u)
        {
            float2 s = c.x == 1u ? float2(d.right_x[k], d.right_y[k]) : float2(d.left_x[k], d.left_y[k]);
            float l = length(s);
            if (l > b.param && l > 0.0)
            {
                // radial deadzone, rescaled so the edge of the dead zone reads 0
                float m = min((l - b.param) / (1.0 - b.param), 1.0);
                v = float3(m, s / l * m);
            }
        }
        else if (b.kind == 8u)
        {
            float t = c.x == 1u ? d.rt[k] : d.lt[k];
            float x = t > b.param ? t : 0.0;
            v = float3(x, x, 0.0);
        }
        else if (b.kind == 9u)
        {
            float x = (d.buttons[k] & c.x) != 0u ? 1.0 : 0.0;
            v = float3(x, x, 0.0);
        }
        if (v.x > best.x)
            best = v;
    }
    return best;
}

// The local player's actions from its device and scheme (the strongest binding wins); buttons get
// held, pressed and released bits. `CursorFrom` aims from the pawn's screen position.
[Job("input_map")]
[Phase("players")]
[With("PlayerInput")]
[After("player_slots")]
void input_map([Field("Player.source")] uint source, [Field("Player.device")] uint device, [Field("Player.pawn")] uint64_t pawn,
               [Component("PlayerInput")] inout PlayerInput pi, Global<InputDevices> devices, Global<Viewport> view, Lookup<Transform> xf,
               Asset<InputBinding> binds, Asset<InputRules> rules_a, Frame frame)
{
    if (source != SOURCE_LOCAL)
        return;
    InputRules r = rules_a.get(0u, 0u);
    InputDevices d = devices.value();
    bool kbm = device == DEVICE_KBM || device == DEVICE_ALL;
    uint pads = device == DEVICE_ALL ? 15u : (device >= 1u && device <= 4u ? 1u << (device - 1u) : 0u);
    bool anchored = false;
    float2 anchor = float2(0.0);
    Transform t;
    if (xf.get(pawn, t))
    {
        Viewport v = view.value();
        float4 p = float4(t.pos, 1.0);
        float4 clip = float4(dot(v.vp0, p), dot(v.vp1, p), dot(v.vp2, p), dot(v.vp3, p));
        anchored = clip.w > 1e-6;
        anchor = anchored ? clip.xy / clip.w : anchor;
    }
    float m[INPUT_ACTIONS];
    float2 ax[INPUT_ACTIONS];
    for (uint a = 0u; a < INPUT_ACTIONS; ++a)
    {
        m[a] = 0.0;
        ax[a] = float2(0.0);
    }
    for (uint k = 0u; k < r.bindings; ++k)
    {
        InputBinding b = binds.get(0u, k);
        bool scheme = (b.scheme == r.kbm_scheme && kbm) || (b.scheme == r.pad_scheme && pads != 0u);
        if (!scheme || b.action >= INPUT_ACTIONS)
            continue;
        float3 v = binding_read(b, d, kbm, pads, anchored, anchor);
        if (v.x > m[b.action])
        {
            m[b.action] = v.x;
            ax[b.action] = v.yz;
        }
    }
    uint held = pi.held;
    for (uint a = 0u; a < INPUT_ACTIONS; ++a)
    {
        uint bits = 0u;
        if (input_kind(a) == 0u)
        {
            bool now = m[a] >= 0.5;
            bool was = ((held >> a) & 1u) != 0u;
            bits = (now ? 1u : 0u) | (now && !was ? 2u : 0u) | (!now && was ? 4u : 0u);
            held = now ? held | (1u << a) : held & ~(1u << a);
        }
        input_write(pi, a, bits, ax[a]);
    }
    pi.held = held;
    pi.frame = frame.index;
}
