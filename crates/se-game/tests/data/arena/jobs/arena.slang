// se-game integration jobs (spec 10 G1-G5).
import fabric;
import schema;

// ---- think -------------------------------------------------------------------------------------
// tuning (G1): a shared value and a table row; the global singleton's wave (G3)
[Job("drift")]
[Phase("think")]
void drift([Field("Velocity.linear")] out float3 vel, [Field("Kind.row")] uint kind, [Field("Wave.seen")] out uint seen,
           Asset<Tuning_unit> unit, Asset<Tuning_kinds> kinds, Global<GameState> game)
{
    vel = float3(tuning(unit).drift, 0.0, row(kinds, kind).speed);
    seen = game.value().wave;
}

// one pooled spark per unit and frame while `emit` is set (G2 templates, G5 pools)
[Job("emit")]
[Phase("think")]
[With("Health")]
void emit([Field("Transform.pos")] float3 pos, [Spawns(1, 1)] WorldCommands world, uint emit)
{
    if (emit == 0u)
        return;
    uint64_t s = world.spawn_template(TEMPLATE_spark);
    world.set(s, FIELD_Transform_pos, pos);
}

// every unit scores for the player in slot 0, through a keyed command to the singleton (G3)
[Job("score")]
[Phase("think")]
void score([Field("Kind.row")] uint kind, Players<PlayerState> players, Asset<Tuning_kinds> kinds, CommandBuffer<AddScore> out_)
{
    if (!players.has(0u))
        return;
    AddScore a;
    a.player = players.handle(0u);
    a.points = row(kinds, kind).points;
    out_.record(a);
}

// two items per unit on frame 1, attached to it (G4)
[Job("loot")]
[Phase("think")]
[With("Health")]
void loot([Handle] uint64_t me, [Spawns(2, 1)] WorldCommands world, Frame frame)
{
    if (frame.index != 1u)
        return;
    for (uint k = 0u; k < 2u; ++k)
    {
        uint64_t it = world.spawn_template(TEMPLATE_item);
        world.attach(it, me, REL_inventory);
    }
}

// items read their owner through the relation (G4: Parent<C>)
[Job("item_owner")]
[Phase("think")]
void item_owner([Parent("Item.owner")] Parent<Health> owner, [Field("Item.owner_hp")] out float hp)
{
    Health h;
    hp = owner.get(h) ? h.hp : -1.0;
}

// ---- move --------------------------------------------------------------------------------------
[Job("move")]
[Phase("move")]
void move([Field("Transform.pos")] inout float3 pos, [Field("Velocity.linear")] float3 vel, Frame frame)
{
    pos += vel * frame.dt;
}

// owners double their items' values on frame 3 (G4: RWChildren<C>, no coloring)
[Job("double_items")]
[Phase("move")]
void double_items([Children("Inventory.items")] RWChildren<Item> items, Frame frame)
{
    if (frame.index != 3u)
        return;
    for (uint k = 0u; k < items.count(); ++k)
    {
        Item it;
        if (items.get(k, it))
        {
            it.value *= 2.0;
            items.set(k, it);
        }
    }
}

// units count the active sparks around them (G5: inactive pool members are not in the index)
[Job("sense")]
[Phase("move")]
[After("move")]
[With("Health")]
void sense([Field("Transform.pos")] float3 pos, [Field("Near.sparks")] out uint n, Region_field field)
{
    n = 0u;
    Query_field q = field.sphere(pos, 1.0);
    uint k;
    while (q.next(k))
        n += 1u;
}

// ---- resolve -----------------------------------------------------------------------------------
[Job("tally")]
[Phase("resolve")]
[With("PlayerState")]
void tally([Field("PlayerState.score")] inout uint score, Commands<AddScore> q)
{
    for (uint k = 0u; k < q.count(); ++k)
        score += q.get(k).points;
}

[Job("advance")]
[Phase("resolve")]
[With("GameState")]
void advance([Field("GameState.wave")] inout uint wave)
{
    wave += 1u;
}

[Job("count_loot")]
[Phase("resolve")]
void count_loot([Children("Inventory.items")] Children<Item> items, [Field("Loot.sum")] out float sum, [Field("Loot.count")] out uint count)
{
    sum = 0.0;
    count = items.count();
    for (uint k = 0u; k < items.count(); ++k)
    {
        Item it;
        if (items.get(k, it))
            sum += it.value;
    }
}
