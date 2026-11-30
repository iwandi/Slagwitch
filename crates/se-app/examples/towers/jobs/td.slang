// Tower defense stress test (spec 13 §5). Every enemy plans its own path (the nav module); these
// jobs spawn the waves, move enemies from their desired velocity, push them apart (frozen ones
// weigh so much they block), keep them out of walls, let towers shoot and freeze, and count.
//   spawn    director (waves up to the agent cap)
//   move     enemy_move (velocity, freezing, crowd weight)
//   collide  enemy_push (mass-weighted overlap removal, walls)
//   towers   tower_fire (gun: damage; freeze: the nearest unfrozen enemy)
//   resolve  enemy_hit (hits, deaths), enemy_status (plans counted, the exit)
//   hud      tally, plan_rate, attach_bars, bar_fill, bar_text, hud_text, camera_fix
import fabric;
import schema;

static const uint HUD_WAVE = 0u;
static const uint HUD_ALIVE = 1u;
static const uint HUD_KILLS = 2u;
static const uint HUD_LEAKS = 3u;
static const uint HUD_PERF = 4u;

float hash(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return float(x & 0xFFFFFFu) / 16777216.0;
}

// ---- spawn -------------------------------------------------------------------------------------
// Waves: the spawn rate climbs per wave; enemies come out at random spawns, up to max_agents.
[Job("director")]
[Phase("spawn")]
[With("GameState")]
void director([Field("GameState.wave")] inout uint wave, [Field("GameState.time")] inout float time, [Field("GameState.acc")] inout float acc,
              [Field("GameState.seq")] inout uint seq, [Field("GameState.spawned")] inout uint spawned, [Field("GameState.kills")] uint kills,
              [Field("GameState.leaks")] uint leaks, Asset<Tuning_level> level_t, Asset<Tuning_waves> waves_t, [Spawns(32, 8)] WorldCommands world,
              Frame frame)
{
    Tuning_level lv = tuning(level_t);
    Tuning_waves w = tuning(waves_t);
    time += frame.dt;
    if (time > w.length)
    {
        time = 0.0;
        wave += 1u;
    }
    acc += min(w.rate + w.rate_growth * float(wave - 1u), w.rate_max) * frame.dt;
    uint alive = spawned - kills - leaks;
    uint n = min(uint(acc), 32u);
    acc -= float(n);
    float3 spawns[4] = { lv.spawn0, lv.spawn1, lv.spawn2, lv.spawn3 };
    for (uint i = 0u; i < n && alive < uint(lv.max_agents); ++i)
    {
        seq += 1u;
        uint s = seq * 2654435761u;
        float pick = hash(s);
        uint tpl = pick < 0.2 ? TEMPLATE_brute : (pick < 0.6 ? TEMPLATE_runner : TEMPLATE_swarm);
        float3 p = spawns[uint(hash(s + 1u) * float(lv.spawns)) % max(uint(lv.spawns), 1u)];
        p += float3(hash(s + 2u) - 0.5, 0.0, (hash(s + 3u) - 0.5) * 2.0);
        uint64_t h = world.spawn_template(tpl);
        world.set(h, FIELD_Transform_pos, p);
        world.set(h, FIELD_NavAgent_last, p);
        world.set(h, FIELD_NavAgent_goal, lv.exit + float3(0.0, 0.0, (hash(s + 4u) - 0.5) * 3.0));
        world.set(h, FIELD_NavAgent_mesh, uint(lv.mesh));
        world.set(h, FIELD_NavAgent_interval, lv.interval);
        world.set(h, FIELD_NavAgent_replan, 0.0);
        spawned += 1u;
        alive += 1u;
    }
}

// ---- move --------------------------------------------------------------------------------------
// Toward the desired velocity; frozen enemies stand still, weigh a lot (they block and load
// their polygon) and look icy; the nav module sees speed 0 (no stuck replans while frozen).
[Job("enemy_move")]
[Phase("move")]
[With("Enemy")]
void enemy_move([Field("Transform.pos")] inout float3 pos, [Field("Transform.rot")] out float4 rot, [Field("Velocity.v")] inout float3 vel,
                [Field("NavAgent.desired")] float3 desired, [Field("NavAgent.speed")] out float nav_speed, [Field("NavAgent.weight")] out float weight,
                [Field("Enemy.speed")] float speed, [Field("Enemy.color")] float4 base, [Field("Enemy.frozen")] inout float frozen,
                [Field("Body.mass")] out float mass, [Field("Renderable.color")] out float4 color, Frame frame)
{
    bool ice = frozen > 0.0;
    frozen = max(frozen - frame.dt, 0.0);
    vel = ice ? float3(0.0) : lerp(vel, desired, 1.0 - exp(-8.0 * frame.dt));
    pos += vel * frame.dt;
    pos.y = 0.3;
    float s = length(vel.xz);
    if (s > 0.05)
    {
        float a = atan2(vel.x, vel.z);
        rot = float4(0.0, sin(a * 0.5), 0.0, cos(a * 0.5));
    }
    else
        rot = float4(0.0, 0.0, 0.0, 1.0);
    nav_speed = ice ? 0.0 : speed;
    weight = ice ? 8.0 : 1.0;
    mass = ice ? 1000.0 : 1.0;
    color = ice ? float4(0.6, 0.9, 1.0, 1.0) : base;
}

// ---- collide -----------------------------------------------------------------------------------
bool blocked(NavMesh m, Asset<NavCell> cells, int x, int r)
{
    if (x < 0 || r < 0 || x >= int(m.w) || r >= int(m.h))
        return true;
    return cells.get(m.cells, uint(r) * m.w + uint(x)).poly == 0xFFFFFFFFu;
}

// Out of the neighbors' overlap, by mass (a frozen neighbor does not give way), then out of the
// walls (the blocked cells around).
[Job("enemy_push")]
[Phase("collide")]
[With("Enemy")]
void enemy_push([Field("Transform.pos")] inout float3 pos, [Field("Body.radius")] float radius, [Field("Body.mass")] float mass, [InstanceId] uint id,
                Region_field near, Asset<NavMesh> meshes, Asset<NavCell> cells, Asset<Tuning_level> level_t)
{
    float3 push = float3(0.0);
    Query_field q = near.sphere(pos, radius + 0.6);
    uint k;
    uint seen = 0u;
    while (q.next(k) && seen < 24u)
    {
        if (near.id(k) == id)
            continue;
        seen += 1u;
        float3 d = pos - near.Transform_pos(k);
        d.y = 0.0;
        float r = radius + near.Body_radius(k);
        float l = length(d);
        if (l >= r)
            continue;
        float3 n = l > 1e-4 ? d / l : float3(hash(id) - 0.5, 0.0, hash(id + 7u) - 0.5);
        float m2 = near.Body_mass(k);
        push += n * (r - l) * (m2 / (mass + m2));
    }
    pos += push * 0.8;
    // walls
    NavMesh m = meshes.get(uint(tuning(level_t).mesh), 0u);
    int cx = int(floor((pos.x - m.origin.x) / m.cell)), cr = int(floor((pos.z - m.origin.y) / m.cell));
    for (int dr = -1; dr <= 1; ++dr)
    {
        for (int dx = -1; dx <= 1; ++dx)
        {
            if (!blocked(m, cells, cx + dx, cr + dr))
                continue;
            float2 lo = m.origin + float2(float(cx + dx), float(cr + dr)) * m.cell;
            float2 c = clamp(pos.xz, lo, lo + m.cell);
            float2 d = pos.xz - c;
            float l = length(d);
            if (l < radius)
            {
                float2 n = l > 1e-4 ? d / l : normalize(pos.xz - (lo + 0.5 * m.cell) + 1e-3);
                pos.xz = c + n * radius;
            }
        }
    }
}

// ---- towers ------------------------------------------------------------------------------------
// Guns shoot the nearest enemy, freeze towers freeze the nearest unfrozen one.
[Job("tower_fire")]
[Phase("towers")]
[With("Tower")]
void tower_fire([Field("Transform.pos")] float3 pos, [Field("Tower.kind")] uint kind, [Field("Tower.cooldown")] inout float cooldown,
                [Field("Tower.glow")] inout float glow, [Field("Renderable.color")] out float4 color, Region_field near, Lookup<Body> bodies,
                Lookup<Enemy> enemies, Asset<Tuning_tower> towers, [PerSlot(1)] CommandBuffer<Hit> hits, Frame frame)
{
    Tuning_tower t = row(towers, kind);
    cooldown -= frame.dt;
    glow = max(glow - frame.dt * 4.0, 0.0);
    color = float4(t.color.rgb * (1.0 + 1.5 * glow), 1.0);
    if (cooldown > 0.0)
        return;
    Query_field q = near.sphere(pos, t.range);
    uint k;
    float best = 1e30;
    uint64_t target = INSTANCE_NULL;
    while (q.next(k))
    {
        uint64_t h = bodies.handle_of(near.id(k));
        if (t.freeze > 0.0)
        {
            Enemy e;
            if (enemies.get(h, e) && e.frozen > 0.0)
                continue;
        }
        float3 d = near.Transform_pos(k) - pos;
        float d2 = dot(d.xz, d.xz);
        if (d2 < best)
        {
            best = d2;
            target = h;
        }
    }
    if (target == INSTANCE_NULL)
        return;
    Hit hit;
    hit.target = target;
    hit.damage = uint(t.damage);
    hit.freeze = t.freeze;
    hits.record(hit);
    cooldown = 1.0 / t.rate;
    glow = 1.0;
}

// ---- resolve -----------------------------------------------------------------------------------
// Hits (only enemies that received some): damage and freezing; the dead are counted and go.
[Job("enemy_hit")]
[Phase("resolve")]
[With("Enemy")]
void enemy_hit([Field("Health.hp")] inout uint hp, [Field("Enemy.frozen")] inout float frozen, [Handle] uint64_t me, Commands<Hit> hits,
               Global<GameState> game, [PerSlot(1)] CommandBuffer<Tally> tally, [PerSlot(1)] WorldCommands world)
{
    uint dmg = 0u;
    for (uint k = 0u; k < hits.count(); ++k)
    {
        Hit h = hits.get(k);
        dmg += h.damage;
        frozen = max(frozen, h.freeze);
    }
    if (dmg == 0u || hp == 0u)
        return;
    hp -= min(dmg, hp);
    if (hp > 0u)
        return;
    Tally t;
    t.game = game.handle();
    t.kills = 1u;
    t.leaks = 0u;
    t.plans = 0u;
    tally.record(t);
    world.despawn(me);
}

// Every enemy: the plans it made since the last count; arrival at the exit is a leak.
[Job("enemy_status")]
[Phase("resolve")]
[With("Enemy")]
void enemy_status([Field("Enemy.plans_seen")] inout uint seen, [Field("NavAgent.plans")] uint plans, [Field("NavAgent.status")] uint status,
                  [Handle] uint64_t me, Global<GameState> game, [PerSlot(1)] CommandBuffer<Tally> tally, [PerSlot(1)] WorldCommands world)
{
    bool leaked = status == 2u;
    if (!leaked && plans == seen)
        return;
    Tally t;
    t.game = game.handle();
    t.kills = 0u;
    t.leaks = leaked ? 1u : 0u;
    t.plans = plans - seen;
    tally.record(t);
    seen = plans;
    if (leaked)
        world.despawn(me);
}

[Job("tally")]
[Phase("hud")]
[With("GameState")]
void tally([Field("GameState.kills")] inout uint kills, [Field("GameState.leaks")] inout uint leaks, [Field("GameState.plans")] inout uint plans,
           Commands<Tally> q)
{
    for (uint k = 0u; k < q.count(); ++k)
    {
        Tally t = q.get(k);
        kills += t.kills;
        leaks += t.leaks;
        plans += t.plans;
    }
}

// Plans per second, over the last second.
[Job("plan_rate")]
[Phase("hud")]
[With("GameState")]
[After("tally")]
void plan_rate([Field("GameState.plans")] uint plans, [Field("GameState.plans_last")] inout uint last, [Field("GameState.rate_t")] inout float t,
               [Field("GameState.plan_rate")] inout float rate, Frame frame)
{
    t += frame.dt;
    if (t < 1.0)
        return;
    rate = float(plans - last) / t;
    last = plans;
    t = 0.0;
}

// ---- hud ---------------------------------------------------------------------------------------
[Job("attach_bars")]
[Phase("hud")]
[With("Enemy")]
void attach_bars([Field("Health.bar")] uint64_t bar, [Handle] uint64_t me, Asset<Tuning_hud> hud_t, [Spawns(3, 3)] WorldCommands world)
{
    if (bar != INSTANCE_NULL || tuning(hud_t).bars == 0u)
        return;
    uint64_t root = world.spawn_template(TEMPLATE_hp_bar);
    uint64_t fill = world.spawn_template(TEMPLATE_hp_fill);
    uint64_t text = world.spawn_template(TEMPLATE_hp_text);
    world.attach(root, me, REL_bar);
    world.set(fill, FIELD_BarOf_enemy, me);
    world.set(text, FIELD_BarOf_enemy, me);
    world.set(text, FIELD_UiText_font, FONT_hud);
    world.attach(fill, root, REL_ui_children);
    world.attach(text, root, REL_ui_children);
}

[Job("bar_fill")]
[Phase("hud")]
[With("UiStyle")]
void bar_fill([Field("BarOf.enemy")] uint64_t enemy, [Field("UiRect.offset_max")] float2 omax, [Field("UiStyle.color")] float4 col,
              [Handle] uint64_t me, Lookup<Health> health, Lookup<Enemy> enemies, [PerSlot(2)] WorldCommands world)
{
    Health h;
    if (!health.get(enemy, h))
        return;
    float f = float(h.hp) / float(max(h.max, 1u));
    float2 want = float2(1.0 + 38.0 * f, -1.0);
    if (any(want != omax))
        world.set(me, FIELD_UiRect_offset_max, want);
    Enemy e;
    bool ice = enemies.get(enemy, e) && e.frozen > 0.0;
    float4 c = ice ? float4(0.55, 0.85, 1.0, 0.95) : lerp(float4(1.0, 0.25, 0.2, 0.9), float4(0.3, 1.0, 0.4, 0.9), f);
    if (any(c != col))
        world.set(me, FIELD_UiStyle_color, c);
}

[Job("bar_text")]
[Phase("hud")]
[With("BarOf")]
void bar_text([Field("BarOf.enemy")] uint64_t enemy, [Component("UiText")] UiText text, [Handle] uint64_t me, Lookup<Health> health,
              [PerSlot(5)] WorldCommands world)
{
    Health h;
    if (!health.get(enemy, h))
        return;
    UiString s = ui_string();
    ui_push_uint(s, h.hp);
    ui_push(s, 47u);
    ui_push_uint(s, h.max);
    ui_update_text(world, me, text, s);
}

[Job("hud_text")]
[Phase("hud")]
[With("Hud")]
[After("plan_rate")]
void hud_text([Field("Hud.kind")] uint kind, [Component("UiText")] UiText text, [Handle] uint64_t me, Global<GameState> game,
              Global<EngineStats> engine, [PerSlot(5)] WorldCommands world)
{
    GameState g = game.value();
    UiString s = ui_string();
    if (kind == HUD_WAVE)
    {
        ui_push_text(s, TEXT_wave);
        ui_push_uint(s, g.wave);
    }
    else if (kind == HUD_ALIVE)
    {
        ui_push_text(s, TEXT_alive);
        ui_push_grouped(s, g.spawned - g.kills - g.leaks);
    }
    else if (kind == HUD_KILLS)
    {
        ui_push_text(s, TEXT_kills);
        ui_push_grouped(s, g.kills);
    }
    else if (kind == HUD_PERF)
    {
        // agents, plans per second, ms per step of planning, pushing and the whole simulation
        EngineStats e = engine.value();
        ui_push_uint(s, g.spawned - g.kills - g.leaks);
        ui_push_text(s, TEXT_agents);
        ui_push_fixed(s, g.plan_rate, 0u);
        ui_push_text(s, TEXT_plans);
        ui_push_fixed(s, stats_phase_ms(e, PHASE_nav_plan), 2u);
        ui_push_text(s, TEXT_push);
        ui_push_fixed(s, stats_phase_ms(e, PHASE_collide), 2u);
        ui_push_text(s, TEXT_sim);
        ui_push_fixed(s, e.sim_ms, 2u);
        ui_push_text(s, TEXT_ms);
    }
    else
    {
        ui_push_text(s, TEXT_leaks);
        ui_push_grouped(s, g.leaks);
    }
    ui_update_text(world, me, text, s);
}

// ---- camera ------------------------------------------------------------------------------------
// A fixed view over the whole map (the render module's camera singleton).
[Job("camera_fix")]
[Phase("hud")]
[With("Camera")]
void camera_fix([Field("Camera.eye")] out float3 eye, [Field("Camera.target")] out float3 target)
{
    eye = float3(0.0, 64.0, 30.0);
    target = float3(0.0, 0.0, 2.0);
}
