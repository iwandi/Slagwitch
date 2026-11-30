// Geometry Wars demo on the gameplay foundations (spec 10). Ships read their player's
// PlayerInput (devices or the autopilot: the same jobs); every value comes from tuning; waves,
// lives and score live in the global, team and player singletons; bullets, sparks and shock waves
// are pooled.
//   input    spawn_ships (a ship per player, possessed), autopilot (AI players press buttons)
//   think    ship_control, enemy_steer (nearest pawn), director (waves, restarts)
//   move     integrate, ship_move, enemy_spin
//   collide  bullet_step (swept hits for the bullet's owner), ship_hit (death: life lost, bomb)
//   resolve  enemy_die (score for the shooter), team_lives
//   fx       player_score, particle_step, grid_step
//   fx (GPU) shock_ring: shock waves as procedural rings (spec 12)
//   hud      attach_bars, bar_fill, bar_text (health bars over enemies, world-anchored UI);
//            track_score (best, the game-over banner), hud_text, hud_show (spec 11: the HUD's texts
//            and visibility, written through records only when they change); camera_follow
//   ui       the UI module's ui_layout
//   lifetime the gameplay module's lifetime_tick; player_reset, team_reset
import fabric;
import schema;

// Body.kind
static const uint KIND_SHIP = 0u;
static const uint KIND_BULLET = 1u;
static const uint KIND_ENEMY = 2u;
static const uint KIND_SHOCK = 3u;
// grid points feel pushers within this radius (the largest shock radius)
static const float PUSH_RANGE = 8.0;

// ---- helpers -----------------------------------------------------------------------------------
float hash(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return float(x & 0xFFFFFFu) / 16777216.0;
}

float3 flat(float3 v) { return float3(v.x, 0.0, v.z); }

float3 dir_or(float3 v, float3 fallback)
{
    float l = length(v);
    return l > 1e-4 ? v / l : fallback;
}

float4 yaw(float a) { return float4(0.0, sin(a * 0.5), 0.0, cos(a * 0.5)); }

// meshes point along +Z: the rotation about Y that points +Z along d
float4 facing(float3 d) { return yaw(atan2(d.x, d.z)); }

// screen-space input (x right, y up) to the arena plane (x right, z toward the camera)
float3 world_dir(float2 v) { return float3(v.x, 0.0, -v.y); }

bool alive_pawn(Lookup<Transform> xf, uint64_t h, out float3 pos)
{
    Transform t;
    pos = float3(0.0);
    if (!xf.get(h, t) || t.scale.x <= 0.0)
        return false;
    pos = t.pos;
    return true;
}

// n sparks flying out of pos: 6 records each (spawn_template + 5 sets)
void sparks(WorldCommands world, float3 pos, float4 color, uint n, float speed, float life, uint seed)
{
    for (uint i = 0u; i < n; ++i)
    {
        uint s = seed * 977u + i * 131u;
        float a = 6.2831853 * (float(i) + hash(s)) / float(n);
        float l = life * (0.6 + 0.4 * hash(s + 2u));
        uint64_t h = world.spawn_template(TEMPLATE_spark);
        world.set(h, FIELD_Transform_pos, pos);
        world.set(h, FIELD_Velocity_linear, float3(sin(a), 0.0, cos(a)) * speed * (0.35 + 0.65 * hash(s + 1u)));
        world.set(h, FIELD_Lifetime_t, l);
        world.set(h, FIELD_Fade_max, l);
        world.set(h, FIELD_Fade_color, color);
    }
}

// ---- input -------------------------------------------------------------------------------------
// Every player without a living ship gets one (spec 10 §7.1: spawn, then possess).
[Job("spawn_ships")]
[Phase("input")]
[With("Player")]
void spawn_ships([Field("Player.pawn")] uint64_t pawn, [Handle] uint64_t me, Lookup<Transform> xf, [Spawns(1, 1)] WorldCommands world)
{
    if (xf.has(pawn))
        return;
    uint64_t ship = world.spawn_template(TEMPLATE_ship);
    possess(world, me, ship);
}

// The autopilot (spec 10 §3.1): AI players press buttons like a device would. Flee enemies by
// inverse-square gap, keep off the walls, roam a slow figure eight, aim at the nearest enemy.
[Job("autopilot")]
[Phase("input")]
[With("Player")]
void autopilot([Field("Player.source")] uint source, [Field("Player.pawn")] uint64_t pawn, [Field("PlayerInput.move")] inout float2 move,
               [Field("PlayerInput.aim")] inout float2 aim, [Field("PlayerInput.fire")] inout uint fire, Lookup<Transform> xf, Region_arena near,
               Asset<Tuning_ai> ai_t, Asset<Tuning_arena> arena_t, Frame frame)
{
    float3 pos;
    if (source != 2u || !alive_pawn(xf, pawn, pos))
        return;
    Tuning_ai ai = tuning(ai_t);
    float2 half = tuning(arena_t).half;
    float3 flee = float3(0.0);
    float3 target = float3(0.0);
    float best = 1e9;
    bool found = false;
    Query_arena q = near.sphere(pos, 48.0);
    uint k;
    while (q.next(k))
    {
        if (near.Body_kind(k) != KIND_ENEMY)
            continue;
        float3 p = near.Transform_pos(k);
        float3 d = flat(pos - p);
        float dist = max(length(d), 1e-3);
        float gap = max(dist - near.Body_radius(k) - 0.6, 0.05);
        if (gap < ai.flee_range)
            flee += d / dist / (gap * gap);
        if (dist < best)
        {
            best = dist;
            target = p;
            found = true;
        }
    }
    float t = frame.time;
    float3 walls = float3(1.0 / pow(max(half.x + pos.x, 0.5), 2.0) - 1.0 / pow(max(half.x - pos.x, 0.5), 2.0), 0.0,
                          1.0 / pow(max(half.y + pos.z, 0.5), 2.0) - 1.0 / pow(max(half.y - pos.z, 0.5), 2.0));
    float3 roam = flat(float3(sin(t * 0.37) * half.x * 0.55, 0.0, sin(t * 0.61) * half.y * 0.5) - pos) * ai.roam;
    float3 want = flee * ai.flee + walls * ai.walls + roam;
    if (length(want) > 1.0)
        want = normalize(want);
    move = float2(want.x, -want.z);
    float3 seek = found ? dir_or(flat(target - pos), float3(0.0, 0.0, 1.0)) : float3(sin(t * 1.3), 0.0, cos(t * 1.3));
    aim = float2(seek.x, -seek.z);
    fire = INPUT_HELD;
}

// ---- think -------------------------------------------------------------------------------------
// Ships fly by their player's input (Parent<PlayerInput> through Controlled.player). A ship whose
// player left despawns.
[Job("ship_control")]
[Phase("think")]
[With("Ship")]
void ship_control([Parent("Controlled.player")] Parent<PlayerInput> input, [Field("Transform.pos")] float3 pos,
                  [Field("Velocity.linear")] inout float3 vel, [Field("Ship.aim")] inout float3 aim, [Field("Ship.cooldown")] inout float cooldown,
                  [Field("Ship.dead")] inout float dead, [Handle] uint64_t me, Asset<Tuning_ship> ship_t, [Spawns(3, 4)] WorldCommands world, Frame frame)
{
    PlayerInput in_;
    if (!input.get(in_))
    {
        world.despawn(me);
        return;
    }
    float dt = frame.dt;
    Tuning_ship ship = tuning(ship_t);
    if (dead > 0.0)
    {
        dead = max(dead - dt, 0.0);
        vel = float3(0.0);
        return;
    }
    float3 want = world_dir(in_.move);
    if (length(want) > 1.0)
        want = normalize(want);
    vel += (want * ship.speed - vel) * min(1.0, ship.accel * dt);
    float3 a = world_dir(in_.aim);
    if (length(a) > 0.1)
        aim = normalize(a);
    cooldown -= dt;
    if ((in_.fire & INPUT_HELD) == 0u || cooldown > 0.0)
        return;
    cooldown = ship.fire_interval;
    float3 side = float3(-aim.z, 0.0, aim.x);
    for (int s = -1; s <= 1; ++s)
    {
        float3 d = normalize(aim + side * (ship.spread * float(s)));
        uint64_t b = world.spawn_template(TEMPLATE_bullet);
        world.set(b, FIELD_Transform_pos, pos + d * 0.9);
        world.set(b, FIELD_Transform_rot, facing(d));
        world.set(b, FIELD_Velocity_linear, d * ship.bullet_speed + vel * 0.3);
        world.set(b, FIELD_Owner_player, input.handle());
    }
}

// Seekers home in on the nearest living pawn, wanderers drift, dodgers sidestep bullets, darts fly
// straight. The bomb: after a life is lost every enemy hits itself (no score).
[Job("enemy_steer")]
[Phase("think")]
[With("Enemy")]
[After("ship_control")]
void enemy_steer([Field("Transform.pos")] float3 pos, [Field("Velocity.linear")] inout float3 vel, [Field("Enemy.kind")] uint kind,
                 [Field("Enemy.speed")] float speed, [Field("Enemy.phase")] inout float phase, [InstanceId] uint id, [Handle] uint64_t me,
                 Region_arena near, Pawns pawns, Lookup<Transform> xf, Teams<TeamState> teams, Asset<Tuning_enemy> enemies,
                 CommandBuffer<Hit> hits, Frame frame)
{
    TeamState team;
    if (teams.get(0u, team) && team.last_death + 1u == frame.index)
    {
        Hit h;
        h.target = me;
        h.by = INSTANCE_NULL;
        hits.record(h);
        return;
    }
    float dt = frame.dt;
    phase += dt;
    float3 home = float3(0.0);
    float best = 1e9;
    for (uint s = 0u; s < 4u; ++s)
    {
        float3 p;
        if (alive_pawn(xf, pawns.handle(s), p) && length(flat(p - pos)) < best)
        {
            best = length(flat(p - pos));
            home = dir_or(flat(p - pos), float3(0.0, 0.0, 1.0));
        }
    }
    float3 sep = float3(0.0);
    float3 dodge = float3(0.0);
    Query_arena q = near.sphere(pos, 5.0);
    uint k;
    while (q.next(k))
    {
        if (near.id(k) == id)
            continue;
        uint other = near.Body_kind(k);
        float3 d = flat(pos - near.Transform_pos(k));
        float dist = max(length(d), 1e-3);
        if (other == KIND_ENEMY && dist < 1.6)
            sep += d / dist * (1.6 - dist);
        else if (other == KIND_BULLET && kind == TUNING_enemy_dodger)
            dodge += d / dist * (5.0 - dist);
    }
    float3 want;
    if (kind == TUNING_enemy_seeker)
        want = home * speed;
    else if (kind == TUNING_enemy_wanderer)
    {
        float a = phase * 0.8 + float(id % 97u);
        want = (float3(sin(a), 0.0, cos(a * 1.3)) * 0.85 + home * 0.3) * speed;
    }
    else if (kind == TUNING_enemy_dodger)
        want = (home + dodge * 0.8) * speed;
    else
        want = dir_or(vel, home) * speed;
    vel += (want + sep * 6.0 - vel) * min(1.0, row(enemies, kind).agility * dt);
}

// Waves (spec 10 §4): the rate climbs with game time, dodgers and darts join later, a swarm comes
// at intervals; groups spawn in one corner zone, never on top of a pawn. Restarts the game when the
// team has no lives left.
[Job("director")]
[Phase("think")]
[With("GameState")]
void director([Field("GameState.time")] inout float time, [Field("GameState.acc")] inout float acc, [Field("GameState.seq")] inout uint seq,
              [Field("GameState.restart")] inout uint restart, Pawns pawns, Lookup<Transform> xf, Teams<TeamState> teams,
              Asset<Tuning_waves> waves_t, Asset<Tuning_enemy> enemies, Asset<Tuning_arena> arena_t, [Spawns(16, 3)] WorldCommands world, Frame frame)
{
    Tuning_waves w = tuning(waves_t);
    float2 half = tuning(arena_t).half;
    TeamState team;
    restart = 0u;
    if (teams.get(0u, team) && team.lives == 0u)
    {
        restart = 1u;
        time = 0.0;
        acc = 0.0;
        return;
    }
    float3 targets[4];
    uint alive = 0u;
    for (uint s = 0u; s < 4u; ++s)
    {
        float3 p;
        if (alive_pawn(xf, pawns.handle(s), p))
            targets[alive++] = p;
    }
    if (alive == 0u)
    {
        acc = 0.0;
        return;
    }
    time += frame.dt;
    bool swarm = time > w.swarm_after && fmod(time, w.swarm_every) < w.swarm_len;
    float rate = swarm ? w.swarm_rate : min(w.rate_start + time * w.rate_growth, w.rate_max);
    float haste = 1.0 + min(time / w.haste_time, w.haste_max);
    // weights by row (dart, dodger, seeker, wanderer: the rows in name order)
    float4 mix = float4(time > w.darts_after ? 0.6 : 0.0, time > w.dodgers_after ? 0.7 : 0.0, 1.0, 0.8);
    float total = mix.x + mix.y + mix.z + mix.w;
    acc += rate * frame.dt;
    uint n = min(uint(acc), 16u);
    acc -= float(n);
    uint zone = uint(hash(seq * 7u + 3u) * 4.0) & 3u;
    for (uint i = 0u; i < n; ++i)
    {
        seq += 1u;
        uint s = seq * 2654435761u;
        float pick = hash(s) * total;
        uint kind = pick < mix.x ? TUNING_enemy_dart : (pick < mix.x + mix.y ? TUNING_enemy_dodger : (pick < mix.x + mix.y + mix.z ? TUNING_enemy_seeker : TUNING_enemy_wanderer));
        float cx = (zone & 1u) != 0u ? 1.0 : -1.0;
        float cz = (zone & 2u) != 0u ? 1.0 : -1.0;
        float3 p = float3(cx * (half.x - 3.0 - 6.0 * hash(s + 1u)), 0.0, cz * (half.y - 2.5 - 5.0 * hash(s + 2u)));
        for (uint t = 0u; t < alive; ++t)
        {
            if (length(flat(p - targets[t])) < 14.0)
                p = float3(-p.x, 0.0, -p.z);
        }
        uint tpl = kind == TUNING_enemy_dart ? TEMPLATE_dart : (kind == TUNING_enemy_dodger ? TEMPLATE_dodger : (kind == TUNING_enemy_seeker ? TEMPLATE_seeker : TEMPLATE_wanderer));
        float speed = row(enemies, kind).speed * haste;
        uint64_t h = world.spawn_template(tpl);
        world.set(h, FIELD_Transform_pos, p);
        world.set(h, FIELD_Enemy_speed, speed);
        world.set(h, FIELD_Enemy_phase, hash(s + 4u) * 10.0);
        if (kind == TUNING_enemy_dart)
        {
            float a = hash(s + 3u) * 6.2831853;
            world.set(h, FIELD_Velocity_linear, float3(sin(a), 0.0, cos(a)) * speed);
        }
    }
}

// ---- move --------------------------------------------------------------------------------------
[Job("integrate")]
[Phase("move")]
void integrate([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] inout float3 vel, Asset<Tuning_arena> arena_t, Frame frame)
{
    float2 half = tuning(arena_t).half;
    pos += vel * frame.dt;
    if (abs(pos.x) > half.x)
    {
        pos.x = clamp(pos.x, -half.x, half.x);
        vel.x = -vel.x;
    }
    if (abs(pos.z) > half.y)
    {
        pos.z = clamp(pos.z, -half.y, half.y);
        vel.z = -vel.z;
    }
}

// Ships face their velocity; a dead ship is hidden (scale 0) and comes back in the middle.
[Job("ship_move")]
[Phase("move")]
[With("Ship")]
[After("integrate")]
void ship_move([Field("Transform.pos")] inout float3 pos, [Field("Transform.rot")] inout float4 rot, [Field("Transform.scale")] inout float3 scale,
               [Field("Velocity.linear")] float3 vel, [Field("Ship.dead")] float dead)
{
    if (dead > 0.0)
    {
        scale = float3(0.0);
        return;
    }
    if (scale.x <= 0.0)
    {
        pos = float3(0.0);
        scale = float3(1.0);
    }
    if (length(vel) > 0.5)
        rot = facing(vel);
}

[Job("enemy_spin")]
[Phase("move")]
[With("Enemy")]
[After("ship_move")]
void enemy_spin([Field("Transform.rot")] out float4 rot, [Field("Velocity.linear")] float3 vel, [Field("Enemy.kind")] uint kind, [Field("Enemy.phase")] float phase)
{
    if (kind == TUNING_enemy_seeker)
        rot = yaw(phase * 1.5);
    else if (kind == TUNING_enemy_wanderer)
        rot = yaw(phase * 6.0);
    else if (kind == TUNING_enemy_dodger)
        rot = yaw(phase * 3.0);
    else
        rot = facing(dir_or(vel, float3(0.0, 0.0, 1.0)));
}

// ---- collide -----------------------------------------------------------------------------------
// Swept against this frame's path; the Hit carries the bullet's owner for the score.
[Job("bullet_step")]
[Phase("collide")]
[With("Owner")]
void bullet_step([Field("Transform.pos")] float3 pos, [Field("Velocity.linear")] float3 vel, [Field("Owner.player")] uint64_t owner,
                 [Handle] uint64_t me, Region_arena near, Lookup<Body> bodies, CommandBuffer<Hit> hits, Asset<Tuning_arena> arena_t,
                 [Spawns(6, 5)] WorldCommands world, Frame frame)
{
    float2 half = tuning(arena_t).half;
    if (abs(pos.x) >= half.x - 0.01 || abs(pos.z) >= half.y - 0.01)
    {
        world.despawn(me);
        sparks(world, pos, float4(1.0, 0.9, 0.4, 1.0), 5u, 10.0, 0.35, instance_id(me) + frame.index * 7u);
        return;
    }
    float3 a = pos - vel * frame.dt;
    float3 ab = flat(pos - a);
    float len2 = max(dot(ab, ab), 1e-6);
    Query_arena q = near.sphere(pos, 2.5);
    uint k;
    while (q.next(k))
    {
        if (near.Body_kind(k) != KIND_ENEMY)
            continue;
        float3 c = flat(near.Transform_pos(k) - a);
        float u = saturate(dot(c, ab) / len2);
        if (length(c - ab * u) < near.Body_radius(k) + 0.25)
        {
            Hit h;
            h.target = bodies.handle_of(near.id(k));
            h.by = owner;
            hits.record(h);
            world.despawn(me);
            return;
        }
    }
}

// A ship touching an enemy explodes: the team loses a life, the player's multiplier resets.
[Job("ship_hit")]
[Phase("collide")]
[With("Ship")]
void ship_hit([Field("Transform.pos")] float3 pos, [Field("Transform.scale")] float3 scale, [Field("Ship.dead")] inout float dead,
              [Field("Controlled.player")] uint64_t player, Region_arena near, Teams<TeamState> teams, Asset<Tuning_ship> ship_t, Asset<Tuning_fx> fx_t,
              CommandBuffer<LoseLife> lives, CommandBuffer<AddScore> score, [Spawns(72, 5)] WorldCommands world, Frame frame)
{
    if (dead > 0.0 || scale.x <= 0.0 || tuning(ship_t).invulnerable != 0)
        return;
    Query_arena q = near.sphere(pos, 3.0);
    uint k;
    while (q.next(k))
    {
        if (near.Body_kind(k) != KIND_ENEMY || length(flat(near.Transform_pos(k) - pos)) >= near.Body_radius(k) + 0.55)
            continue;
        Tuning_fx fx = tuning(fx_t);
        dead = tuning(ship_t).respawn;
        LoseLife l;
        l.team = teams.handle(0u);
        lives.record(l);
        AddScore a;
        a.player = player;
        a.points = 0u;
        a.died = 1u;
        score.record(a);
        sparks(world, pos, float4(1.0, 1.0, 1.0, 1.0), 40u, fx.spark_speed * 1.9, fx.spark_life * 1.8, frame.index);
        sparks(world, pos, float4(1.0, 0.85, 0.3, 1.0), 30u, fx.spark_speed * 1.1, fx.spark_life * 1.3, frame.index + 7u);
        uint64_t s = world.spawn_template(TEMPLATE_shock);
        world.set(s, FIELD_Transform_pos, pos);
        world.set(s, FIELD_Body_radius, PUSH_RANGE);
        world.set(s, FIELD_Body_power, fx.death_shock_power);
        return;
    }
}

// ---- resolve -----------------------------------------------------------------------------------
[Job("enemy_die")]
[Phase("resolve")]
[With("Enemy")]
void enemy_die([Field("Transform.pos")] float3 pos, [Field("Renderable.color")] float4 color, [Field("Enemy.kind")] uint kind, [Handle] uint64_t me,
               [Field("Health.hp")] inout uint hp, Commands<Hit> hits, Asset<Tuning_enemy> enemies, Asset<Tuning_fx> fx_t,
               CommandBuffer<AddScore> score, [Spawns(22, 5)] WorldCommands world, Frame frame)
{
    if (hits.count() == 0u)
        return;
    Tuning_fx fx = tuning(fx_t);
    // a hit per bullet; the bomb (no shooter) kills
    uint dmg = hits.count();
    for (uint k = 0u; k < hits.count(); ++k)
    {
        if (hits.get(k).by == INSTANCE_NULL)
            dmg = hp;
    }
    hp -= min(dmg, hp);
    if (hp > 0u)
    {
        sparks(world, pos, color, 4u, fx.spark_speed * 0.6, fx.spark_life * 0.5, instance_id(me) * 17u + frame.index);
        return;
    }
    world.despawn(me);
    sparks(world, pos, color, 20u, fx.spark_speed, fx.spark_life, instance_id(me) * 31u + frame.index);
    uint64_t s = world.spawn_template(TEMPLATE_shock);
    world.set(s, FIELD_Transform_pos, pos);
    // the first hit's shooter scores (the bomb's hits carry no player)
    uint64_t by = hits.get(0u).by;
    if (by != INSTANCE_NULL)
    {
        AddScore a;
        a.player = by;
        a.points = row(enemies, kind).points;
        a.died = 0u;
        score.record(a);
    }
}

[Job("team_lives")]
[Phase("resolve")]
[With("TeamState")]
void team_lives([Field("TeamState.lives")] inout uint lives, [Field("TeamState.last_death")] inout uint last, Commands<LoseLife> q, Frame frame)
{
    for (uint k = 0u; k < q.count() && lives > 0u; ++k)
        lives -= 1u;
    last = frame.index;
}

// ---- fx ----------------------------------------------------------------------------------------
// Points times the multiplier; the multiplier grows by one per 25 kills (at most 10) and resets
// when the player's ship dies.
[Job("player_score")]
[Phase("fx")]
[With("PlayerState")]
void player_score([Field("PlayerState.score")] inout uint score, [Field("PlayerState.kills")] inout uint kills, [Field("PlayerState.mult")] inout uint mult,
                  Commands<AddScore> q)
{
    for (uint k = 0u; k < q.count(); ++k)
    {
        AddScore a = q.get(k);
        if (a.died != 0u)
        {
            kills = 0u;
            mult = 1u;
            continue;
        }
        score += a.points * mult;
        kills += 1u;
        mult = min(1u + kills / 25u, 10u);
    }
}

// Sparks stretch along their velocity, slow down, shrink and darken over their Lifetime.
[Job("particle_step")]
[Phase("fx")]
[With("Fade")]
void particle_step([Field("Velocity.linear")] inout float3 vel, [Field("Lifetime.t")] float t, [Field("Fade.max")] float tmax, [Field("Fade.color")] float4 base,
                   [Field("Transform.rot")] out float4 rot, [Field("Transform.scale")] out float3 scale, [Field("Renderable.color")] out float4 color, Frame frame)
{
    vel *= exp(-2.2 * frame.dt);
    float k = saturate(t / max(tmax, 1e-3));
    float speed = length(vel);
    rot = facing(speed > 1e-3 ? vel : float3(0.0, 0.0, 1.0));
    scale = float3(0.13, 0.13, 0.15 + speed * 0.05) * (0.4 + 0.6 * k);
    color = float4(base.xyz * (0.25 + 0.75 * k), 1.0);
}

// Shock waves as rings generated on the GPU (spec 12 §4): a torus around the wave's center grows
// to its radius and thins out over its 0.25 s; spent (pooled) waves draw nothing.
[GpuJob("shock_ring")]
[Phase("fx")]
void shock_ring([Field("Body.radius")] float radius, [Field("Lifetime.t")] float t, [Component("Procedural")] out Procedural ring)
{
    float p = saturate(1.0 - t / 0.25);
    ring.shape = t > 0.0 ? 2u : 255u; // torus, or nothing
    ring.segments = 48u;
    ring.params = float4(max(radius * p, 0.05), 0.2 * (1.0 - p) + 0.03, 0.0, 0.0);
}

// A sheet of springs: bullets, ships and shock waves push the points away and down.
[Job("grid_step")]
[Phase("fx")]
[With("GridPoint")]
[After("particle_step")]
void grid_step([Field("Transform.pos")] inout float3 pos, [Field("GridPoint.rest")] float3 rest, [Field("GridPoint.vel")] inout float3 v,
               [Field("Renderable.color")] out float4 color, Region_arena near, Asset<Tuning_fx> fx_t, Frame frame)
{
    Tuning_fx fx = tuning(fx_t);
    float dt = frame.dt;
    float3 f = (rest - pos) * fx.grid_k - v * fx.grid_damp;
    Query_arena q = near.sphere(float3(pos.x, 0.0, pos.z), PUSH_RANGE);
    uint k;
    while (q.next(k))
    {
        uint kind = near.Body_kind(k);
        if (kind == KIND_ENEMY)
            continue;
        float r = kind == KIND_SHOCK ? near.Body_radius(k) : 2.5;
        float3 d = flat(pos - near.Transform_pos(k));
        float dist = length(d);
        if (dist >= r || dist < 1e-3)
            continue;
        float push = near.Body_power(k) * (1.0 - dist / r);
        f += d / dist * push;
        f.y -= push * 0.3;
    }
    v += f * dt;
    pos += v * dt;
    float3 off = pos - rest;
    float disp = length(off);
    if (disp > 3.0)
    {
        pos = rest + off / disp * 3.0;
        disp = 3.0;
    }
    color = lerp(float4(0.12, 0.16, 0.55, 1.0), float4(0.45, 0.85, 1.0, 1.0), saturate(disp * 0.6));
}

// ---- health bars (world-anchored UI, spec 11 §6, spec 12 §5) ------------------------------------
// An enemy without a bar gets one: a frame anchored to it (relation "bar": the bar goes with the
// enemy), a fill and the numbers inside (relation "ui_children"); none with tuning hud.bars 0.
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

// The fill's width and color follow the enemy's hit points (records only when they change).
[Job("bar_fill")]
[Phase("hud")]
[With("UiStyle")]
void bar_fill([Field("BarOf.enemy")] uint64_t enemy, [Field("UiRect.offset_max")] float2 omax, [Field("UiStyle.color")] float4 col,
              [Handle] uint64_t me, Lookup<Health> health, [PerSlot(2)] WorldCommands world)
{
    Health h;
    if (!health.get(enemy, h))
        return;
    float f = float(h.hp) / float(max(h.max, 1u));
    float2 want = float2(1.0 + 54.0 * f, -1.0);
    if (any(want != omax))
        world.set(me, FIELD_UiRect_offset_max, want);
    float4 c = lerp(float4(1.0, 0.25, 0.2, 0.9), float4(0.3, 1.0, 0.4, 0.9), f);
    if (any(c != col))
        world.set(me, FIELD_UiStyle_color, c);
}

// "hp/max" over the bar (records only when it changes).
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
    ui_push(s, 47u); // /
    ui_push_uint(s, h.max);
    ui_update_text(world, me, text, s);
}

// ---- hud (spec 11 §6.4) -------------------------------------------------------------------------
// Hud.kind: what a widget of ui/hud.ron shows
static const uint HUD_PANEL = 0u;
static const uint HUD_NAME = 1u;
static const uint HUD_SCORE = 2u;
static const uint HUD_MULT = 3u;
static const uint HUD_LIFE = 4u;
static const uint HUD_BEST = 5u;
static const uint HUD_BANNER = 6u;
static const uint HUD_FINAL = 7u;
static const uint HUD_JOIN = 8u;
static const uint HUD_PERF = 9u;
// life icons in the HUD
static const uint HUD_LIVES = 5u;

// The best total score and the game-over banner (before player_reset clears the scores).
[Job("track_score")]
[Phase("hud")]
[With("GameState")]
void track_score([Field("GameState.best")] inout uint best, [Field("GameState.last_total")] inout uint last_total, [Field("GameState.banner")] inout float banner,
                 [Field("GameState.restart")] uint restart, Players<PlayerState> players, Asset<Tuning_hud> hud_t, Frame frame)
{
    uint total = 0u;
    for (uint s = 0u; s < 4u; ++s)
    {
        PlayerState p;
        if (players.get(s, p))
            total += p.score;
    }
    best = max(best, total);
    if (restart != 0u)
    {
        last_total = total;
        banner = tuning(hud_t).banner;
    }
    else
        banner = max(banner - frame.dt, 0.0);
}

// The HUD's texts: player names, scores and multipliers, the best and the last game's score,
// the engine's numbers (live enemies and sparks, ms per step, GPU ms, frames per second).
[Job("hud_text")]
[Phase("hud")]
[With("UiText")]
[After("track_score")]
void hud_text([Field("Hud.kind")] uint kind, [Field("Hud.slot")] uint slot, [Component("UiText")] UiText text, [Handle] uint64_t me,
              Players<PlayerState> states, Players<Player> players, Global<GameState> game, Global<EngineStats> engine,
              [PerSlot(5)] WorldCommands world)
{
    UiString s = ui_string();
    PlayerState ps;
    Player pl;
    GameState g = game.value();
    if (kind == HUD_NAME)
    {
        if (players.get(slot, pl) && pl.source == SOURCE_AI)
            ui_push_text(s, TEXT_ai);
        else
        {
            ui_push(s, 80u); // P
            ui_push_uint(s, slot + 1u);
        }
    }
    else if (kind == HUD_SCORE)
        ui_push_grouped(s, states.get(slot, ps) ? ps.score : 0u);
    else if (kind == HUD_MULT)
    {
        ui_push(s, 120u); // x
        ui_push_uint(s, states.get(slot, ps) ? ps.mult : 1u);
    }
    else if (kind == HUD_BEST)
    {
        ui_push_text(s, TEXT_best);
        ui_push_grouped(s, g.best);
    }
    else if (kind == HUD_FINAL)
    {
        ui_push_text(s, TEXT_score);
        ui_push_grouped(s, g.last_total);
    }
    else if (kind == HUD_PERF)
    {
        EngineStats e = engine.value();
        ui_push_uint(s, stats_live(e, PATTERN_enemy));
        ui_push_text(s, TEXT_enemies);
        ui_push_uint(s, stats_live(e, PATTERN_spark));
        ui_push_text(s, TEXT_sparks);
        ui_push_fixed(s, e.sim_ms, 2u);
        ui_push_text(s, TEXT_gpu);
        ui_push_fixed(s, e.gpu_ms, 2u);
        ui_push_text(s, TEXT_fps_sep);
        ui_push_fixed(s, e.fps, 0u);
        ui_push_text(s, TEXT_fps);
    }
    else
        return; // static text
    ui_update_text(world, me, text, s);
}

// What the HUD shows: panels of the players in the game, the team's lives, the game-over banner
// (fading), the join prompt (pulsing) while a slot is free or played by the AI.
[Job("hud_show")]
[Phase("hud")]
[With("Hud")]
[After("track_score")]
void hud_show([Field("Hud.kind")] uint kind, [Field("Hud.slot")] uint slot, [Field("UiNode.visible")] uint visible, [Field("UiNode.alpha")] float alpha,
              [Handle] uint64_t me, Players<Player> players, Teams<TeamState> teams, Global<GameState> game, Asset<Tuning_hud> hud_t, Frame frame,
              [PerSlot(2)] WorldCommands world)
{
    uint v = visible;
    float a = alpha;
    GameState g = game.value();
    Tuning_hud hud = tuning(hud_t);
    if (kind == HUD_PANEL)
        v = players.has(slot) ? 1u : 0u;
    else if (kind == HUD_LIFE)
    {
        TeamState t;
        uint lives = teams.get(0u, t) ? min(t.lives, HUD_LIVES) : 0u;
        v = slot + lives >= HUD_LIVES ? 1u : 0u;
    }
    else if (kind == HUD_BANNER)
    {
        v = g.banner > 0.0 ? 1u : 0u;
        a = saturate(min(g.banner * 3.0, (hud.banner - g.banner) * 4.0));
    }
    else if (kind == HUD_JOIN)
    {
        uint humans = 0u;
        for (uint s = 0u; s < 4u; ++s)
        {
            Player p;
            if (players.get(s, p) && p.source == SOURCE_LOCAL)
                humans += 1u;
        }
        v = humans < 4u ? 1u : 0u;
        a = 0.6 + 0.4 * sin(frame.time * hud.pulse * 3.14159265);
    }
    else
        return;
    if (v != visible)
        world.set(me, FIELD_UiNode_visible, v);
    if (a != alpha)
        world.set(me, FIELD_UiNode_alpha, a);
}

// ---- camera ------------------------------------------------------------------------------------
// The camera (the render module's singleton) looks down at a tilt and drifts after the ships.
[Job("camera_follow")]
[Phase("hud")]
[With("Camera")]
void camera_follow([Field("Camera.eye")] out float3 eye, [Field("Camera.target")] inout float3 target, Pawns pawns, Lookup<Transform> xf,
                   Frame frame)
{
    float2 focus = frame.index == 0u ? float2(0.0) : float2(target.x, target.z - 1.0);
    float2 c = float2(0.0);
    uint n = 0u;
    for (uint s = 0u; s < 4u; ++s)
    {
        Transform t;
        if (xf.get(pawns.handle(s), t))
        {
            c += t.pos.xz;
            n += 1u;
        }
    }
    if (n > 0u)
        focus += (c / float(n) * 0.25 - focus) * 0.05;
    eye = float3(focus.x, 40.0, focus.y + 13.0);
    target = float3(focus.x, 0.0, focus.y + 1.0);
}

// ---- lifetime: restarts (the director sets GameState.restart when the team has no lives) -------
[Job("player_reset")]
[Phase("lifetime")]
[With("PlayerState")]
void player_reset([Field("PlayerState.score")] inout uint score, [Field("PlayerState.kills")] inout uint kills, [Field("PlayerState.mult")] inout uint mult,
                  Global<GameState> game)
{
    if (game.value().restart == 0u)
        return;
    score = 0u;
    kills = 0u;
    mult = 1u;
}

[Job("team_reset")]
[Phase("lifetime")]
[With("TeamState")]
void team_reset([Field("TeamState.lives")] inout uint lives, Global<GameState> game, Asset<Tuning_waves> waves_t)
{
    if (game.value().restart != 0u)
        lives = tuning(waves_t).lives;
}
