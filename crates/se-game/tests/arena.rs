//! Spec 10 G1-G5 on one project (`tests/data/arena`): tuning, templates and startup, scopes,
//! relations, pooled reuse.
mod common;
use common::{active, arena, ids_of, out_dir, set_emit, setup};
use se_fabric::Handle;
use se_schema::gameplay::Value;

type F3 = [f32; 3];

fn read<T: Copy>(rt: &se_exec::runtime::Runtime, id: u32, path: &str) -> T {
    let f = rt.fabric();
    f.read(id, f.field(path).unwrap()).unwrap()
}

// ---- G1: tuning ---------------------------------------------------------------------------------
#[test]
fn g1_tuning_changes_live_instances_without_rebuilding_jobs() {
    let (mut rt, mut game) = setup("g1", &arena(), 4);
    rt.run_frame(0.01).unwrap();
    let units = ids_of(rt.fabric(), "unit");
    assert_eq!(units.len(), 100);
    for &u in &units {
        assert_eq!(read::<F3>(&rt, u, "Velocity.linear"), [2.5, 0.0, 4.0], "group value and table row");
    }
    assert_eq!(game.tuning("unit.drift"), Some(Value::Float(2.5)));

    // host override: the blob is rewritten, the jobs keep running unchanged
    game.set_tuning(&mut rt, "unit.drift", Value::Float(5.0)).unwrap();
    game.set_tuning(&mut rt, "kinds.fast.speed", Value::Float(7.0)).unwrap();
    rt.run_frame(0.01).unwrap();
    for &u in &units {
        assert_eq!(read::<F3>(&rt, u, "Velocity.linear"), [5.0, 0.0, 7.0]);
    }
    // templates copy tuning values: a new unit gets the new speed
    let ids = game.spawn(&mut rt, "fast_unit", 1, |_, _| {}).unwrap();
    assert_eq!(read::<f32>(&rt, ids[0], "Speed.v"), 7.0);

    // editing the file while running
    let dir = out_dir("g1_files");
    std::fs::create_dir_all(dir.join("tuning")).unwrap();
    let text = std::fs::read_to_string(arena().join("tuning/arena.ron")).unwrap().replace("\"drift\": 2.5", "\"drift\": 9.0");
    std::fs::write(dir.join("tuning/arena.ron"), text).unwrap();
    let changed = game.reload_tuning(&mut rt, &dir).unwrap();
    assert_eq!(changed, ["kinds", "unit"], "the file's values replace both overrides");
    rt.run_frame(0.01).unwrap();
    assert_eq!(read::<F3>(&rt, units[0], "Velocity.linear"), [9.0, 0.0, 4.0]);
    // a type change is refused
    std::fs::write(dir.join("tuning/arena.ron"), "Tuning({ \"unit\": (values: { \"drift\": (1.0, 2.0), \"hp\": 100.0 }) })").unwrap();
    assert!(game.reload_tuning(&mut rt, &dir).unwrap_err().contains("reload the config"));
}

// ---- G2: templates, startup, lifetime -----------------------------------------------------------
#[test]
fn g2_templates_startup_and_lifetimes() {
    let (mut rt, game) = setup("g2", &arena(), 4);
    // startup: a 10 x 10 grid of fast units with the template's (tuned) values
    let units = ids_of(rt.fabric(), "unit");
    assert_eq!(units.len(), 100);
    let mut xs: Vec<i32> = units.iter().map(|&u| read::<F3>(&rt, u, "Transform.pos")[0] as i32).collect();
    xs.sort();
    xs.dedup();
    assert_eq!(xs, (0..10).map(|k| -20 + 4 * k).collect::<Vec<_>>());
    for &u in &units {
        assert_eq!((read::<f32>(&rt, u, "Speed.v"), read::<f32>(&rt, u, "Health.hp"), read::<u32>(&rt, u, "Kind.row")), (4.0, 100.0, 0));
    }
    // host spawns with overrides
    let ids = game.spawn(&mut rt, "fast_unit", 3, |k, o| assert!(o.set("Health.hp", 50.0f32 + k as f32))).unwrap();
    assert_eq!(ids.iter().map(|&u| read::<f32>(&rt, u, "Health.hp")).collect::<Vec<_>>(), [50.0, 51.0, 52.0]);

    // a spark costs two records (spawn_template + one set); each lives three frames
    set_emit(&mut rt, true);
    let (mut spawned, mut despawned) = (0, 0);
    for frame in 0..40 {
        let st = rt.run_frame(0.01).unwrap();
        assert_eq!((st.world_overflow, st.records_overflow), (0, 0), "frame {frame}");
        spawned += st.spawned;
        despawned += st.despawned;
    }
    let live = active(rt.fabric(), "spark");
    assert_eq!(live.len(), 103 * 2, "103 emitters, two frames of life (0.025 s at 0.01 s steps)");
    assert_eq!(spawned - despawned, live.len() as u32 + 4 * 103 - 103 * 2, "items (2 per unit, frame 1) and sparks");
    for &s in &live {
        assert!((-21.0..=17.0).contains(&read::<F3>(&rt, s, "Transform.pos")[0]), "the set override placed the spark");
    }
}

// ---- G3: scopes ---------------------------------------------------------------------------------
#[test]
fn g3_scopes() {
    let (mut rt, mut game) = setup("g3", &arena(), 4);
    let global = game.global().expect("global singleton");
    assert_eq!(read::<u32>(&rt, global.id(), "GameState.wave"), 1, "from its template");
    assert_eq!((game.team(0).is_some(), game.team(1).is_some(), game.team(2)), (true, true, None));
    assert_eq!(read::<u32>(&rt, game.team(1).unwrap().id(), "Team.index"), 1);
    assert_eq!(read::<u32>(&rt, game.team(0).unwrap().id(), "TeamState.lives"), 3);

    // jobs read the global; the singleton cannot be despawned
    rt.commands().despawn(global);
    let st = rt.run_frame(0.01).unwrap();
    assert_eq!(st.scope_despawn_ignored, 1);
    assert!(rt.fabric().is_alive(global));
    let units = ids_of(rt.fabric(), "unit");
    assert_eq!(read::<u32>(&rt, units[0], "Wave.seen"), 1, "read before this frame's advance");
    assert_eq!(read::<u32>(&rt, global.id(), "GameState.wave"), 2);

    // a player joins: every unit scores for it through keyed AddScore commands
    let p = game.join(&mut rt, 0, 1).unwrap();
    assert_eq!(game.player(rt.fabric(), 0), Some(p));
    for _ in 0..5 {
        rt.run_frame(0.01).unwrap();
    }
    assert_eq!(read::<u32>(&rt, p.id(), "PlayerState.score"), 5 * 100 * 10, "5 frames x 100 units x 10 points");

    // the pawn link (relation "pawn"): possess, then the pawn dies and reads as absent
    let rel = game.gameplay.relation("pawn").unwrap() as u32;
    let pawn = rt.fabric().handle(units[7]);
    rt.commands().attach(pawn, p, rel);
    rt.run_frame(0.01).unwrap();
    assert_eq!(game.pawn(rt.fabric(), 0), Some(pawn));
    assert_eq!(read::<u64>(&rt, units[7], "Controlled.player"), p.0);
    rt.commands().despawn(pawn);
    rt.run_frame(0.01).unwrap();
    assert_eq!(game.pawn(rt.fabric(), 0), None);
    assert_eq!(read::<u64>(&rt, p.id(), "Player.pawn"), Handle::NULL.0, "the relation cleared the player's side");

    game.leave(&mut rt, 0).unwrap();
    rt.run_frame(0.01).unwrap();
    assert!(!rt.fabric().is_alive(p));
    assert_eq!(game.player(rt.fabric(), 0), None);
}

// ---- G4: relations ------------------------------------------------------------------------------
#[test]
fn g4_relations() {
    let (mut rt, game) = setup("g4", &arena(), 4);
    for _ in 0..3 {
        rt.run_frame(0.01).unwrap(); // frame 1 loots two items per unit
    }
    let units = ids_of(rt.fabric(), "unit");
    let items = ids_of(rt.fabric(), "item");
    assert_eq!(items.len(), 200);
    for &u in &units {
        assert_eq!((read::<u32>(&rt, u, "Loot.count"), read::<f32>(&rt, u, "Loot.sum")), (2, 3.0), "Children<Item>");
    }
    for &i in &items {
        assert_eq!(read::<f32>(&rt, i, "Item.owner_hp"), 100.0, "Parent<Health>");
    }
    rt.run_frame(0.01).unwrap(); // frame 3: owners double their items (RWChildren)
    for &u in &units {
        assert_eq!(read::<f32>(&rt, u, "Loot.sum"), 6.0);
    }

    // detach one item: both sides change
    let rel = game.gameplay.relation("inventory").unwrap() as u32;
    let (u0, it) = (
        units[0],
        rt.fabric().handle(items.iter().copied().find(|&i| read::<u64>(&rt, i, "Item.owner") == rt.fabric().handle(units[0]).0).unwrap()),
    );
    rt.commands().detach(it, rel);
    rt.run_frame(0.01).unwrap(); // applied at this frame's first sync point
    rt.run_frame(0.01).unwrap(); // item_owner sees it
    assert_eq!(read::<u32>(&rt, u0, "Loot.count"), 1);
    assert_eq!(read::<u64>(&rt, it.id(), "Item.owner"), Handle::NULL.0);
    assert_eq!(read::<f32>(&rt, it.id(), "Item.owner_hp"), -1.0, "no parent");

    // despawning an owner despawns its items (on_parent_despawn: Despawn); the detached one stays
    let u1 = units[1];
    let owned: Vec<u32> = items.iter().copied().filter(|&i| read::<u64>(&rt, i, "Item.owner") == rt.fabric().handle(u1).0).collect();
    assert_eq!(owned.len(), 2);
    let h0 = rt.fabric().handle(u0);
    let h1 = rt.fabric().handle(u1);
    rt.commands().despawn(h0);
    rt.commands().despawn(h1);
    let st = rt.run_frame(0.01).unwrap();
    assert_eq!(st.orphans, 3, "the relation policy job (spec 14 P3) decided for the three items");
    assert!(owned.iter().all(|&i| rt.fabric().pattern_of(i) == se_fabric::PATTERN_NONE));
    assert!(rt.fabric().is_alive(it), "detached items outlive their former owner");
    assert_eq!(ids_of(rt.fabric(), "item").len(), 200 - 3);
}

// ---- G5: pooled reuse ---------------------------------------------------------------------------
#[test]
fn g5_pooled_churn_leaves_unrelated_jobs_and_structure_alone() {
    let (mut rt, _game) = setup("g5", &arena(), 4);
    set_emit(&mut rt, true);
    for _ in 0..10 {
        rt.run_frame(0.01).unwrap();
    }
    let ex = rt.executor();
    let job = |n: &str| ex.job_id(n).unwrap();
    let (drift, score, mv) = (job("drift"), job("score"), job("move"));
    let rebuilds = |rt: &se_exec::runtime::Runtime| [drift, score, mv].map(|j| rt.executor().rebuilds(j));
    let before = rebuilds(&rt);
    let f = rt.fabric();
    let transform = f.schema().find_component("Transform").unwrap();
    let (epoch, host) = (f.stream_epoch(transform), rt.host_epoch());
    let tracked = active(rt.fabric(), "spark")[0];
    let old = rt.fabric().handle(tracked);
    let (mut spawned, mut grown, mut released) = (0, 0, 0);
    for _ in 0..50 {
        let st = rt.run_frame(0.01).unwrap();
        spawned += st.spawned;
        grown += st.pool_grown;
        released += st.released;
    }
    assert!(released > 0, "sparks are released by the pool release job (spec 14 P4)");
    let after = rebuilds(&rt);
    assert_eq!(spawned, 50 * 100);
    assert_eq!(grown, 0, "steady state: the pool does not grow");
    assert_eq!(after[0], before[0], "drift does not touch sparks: no rebuild");
    assert_eq!(after[1], before[1], "score does not touch sparks: no rebuild");
    assert!(after[2] > before[2], "move runs over sparks: it follows their activity");
    assert_eq!(rt.fabric().stream_epoch(transform), epoch, "no structural change of Transform (no full GPU mirror sync)");
    assert_eq!(rt.host_epoch(), host);
    // the tracked spark died and its id came back with a new generation
    assert!(!rt.fabric().is_alive(old), "stale handle");
    assert_ne!(rt.fabric().generation_of(tracked), old.generation());
    // the spatial index holds active sparks only: built in the move phase, before this frame's
    // lifetime phase retired the 100 oldest
    let d = rt.fabric().schema().find_domain("field").unwrap();
    assert_eq!(rt.executor().index_stats(d).unwrap().entries as usize, active(rt.fabric(), "spark").len() + 100);
    assert_eq!(active(rt.fabric(), "spark").len(), 200, "same count as structural spawns would give");
    assert!(rt.pool_free(rt.fabric().schema().find_pattern("spark").unwrap()) > 0);
    // a unit sees the three generations of sparks emitted at its position, never the inactive
    // ones parked in the pool
    let unit = ids_of(rt.fabric(), "unit")[0];
    assert_eq!(read::<u32>(&rt, unit, "Near.sparks"), 3);
}
