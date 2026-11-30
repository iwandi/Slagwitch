//! Spec 14 K4: the ragdoll as a prefab (templates/ragdoll.ron of the stack test scene): eleven
//! bodies and ten joints spawned together, linked by refs and JointEdges lists, set up by the body
//! setup jobs; it falls onto the ground and stays in one piece.
mod common;
use common::{DT, data, ground, module, pos, runtime};
use se_game::Game;

#[test]
fn a_prefab_ragdoll_falls_in_one_piece() {
    let m = module("prefab");
    let (c, mut game) = Game::load(&data()).unwrap_or_else(|e| panic!("{e}"));
    let mut f = se_fabric::Fabric::create(c.arena, &c.schema).unwrap();
    game.prepare_fabric(&mut f).unwrap();
    ground(&mut f, 20.0);
    let mut rt = runtime(&m, f, 4);
    game.install(&mut rt).unwrap();
    let parts = game.spawn_prefab(&mut rt, "ragdoll", Some([0.0, 3.0, 0.0]), |_, _| {}).unwrap();
    assert_eq!(parts.len(), 21, "root, ten more bodies, ten joints");
    let h = |n: &str| parts.iter().find(|p| p.0 == n).unwrap().1;
    let (pelvis, head, foot) = (h("root"), h("head"), h("lower_leg_l"));
    let f = rt.fabric();
    assert_eq!(pos(f, head.id()), [0.0, 3.72, 0.0], "parts at the root plus their offsets");
    // links: the waist joint names pelvis and torso, the torso lists its four neighbours
    let fr = |p: &str| f.field(p).unwrap();
    assert_eq!(f.read::<u64>(h("waist").id(), fr("JointPair.a")), Some(pelvis.0));
    assert_eq!(f.read::<u64>(h("waist").id(), fr("JointPair.b")), Some(h("torso").0));
    assert_eq!(f.get(h("torso").id(), fr("JointEdges.other")).map(|b| b.len() / 8), Some(4));
    for _ in 0..180 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    let d = |a: se_fabric::Handle, b: se_fabric::Handle| {
        let (p, q) = (pos(f, a.id()), pos(f, b.id()));
        ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
    };
    assert!(pos(f, pelvis.id())[1] < 1.5, "it fell: pelvis at {:?}", pos(f, pelvis.id()));
    assert!(pos(f, foot.id())[1] > -0.1, "it did not sink");
    // jointed neighbours keep their distance (pelvis-torso 0.35 m, torso-head 0.37 m)
    assert!((d(pelvis, h("torso")) - 0.35).abs() < 0.05, "waist {}", d(pelvis, h("torso")));
    assert!((d(h("torso"), head) - 0.37).abs() < 0.05, "neck {}", d(h("torso"), head));
}

#[test]
fn a_job_spawns_a_prefab_and_its_parts_find_each_other() {
    let (c, mut game) = Game::load(&data()).unwrap_or_else(|e| panic!("{e}"));
    let mut f = se_fabric::Fabric::create(c.arena, &c.schema).unwrap();
    game.prepare_fabric(&mut f).unwrap();
    ground(&mut f, 20.0);
    // the generated spawn_prefab_ragdoll is part of the gameplay prelude
    let opts = se_slang::BuildOptions {
        out_dir: std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-physics").join("prefab_job"),
        job_files: [
            se_physics::job_files(),
            vec![data().join("jobs/probes.slang"), data().join("jobs/characters.slang"), data().join("jobs/spawner.slang")],
        ]
        .concat(),
        cpu_features: se_slang::host_cpu_features(),
    };
    let m = se_slang::build_jobs_with(&f.schema(), &opts, game.prelude()).unwrap_or_else(|e| panic!("{e}"));
    let mut rt = runtime(&m, f, 4);
    game.install(&mut rt).unwrap();
    let j = rt.executor().job_id("drop_ragdoll").unwrap();
    rt.executor_mut().set_uniform(j, "armed", 1u32).unwrap();
    let joint = rt.fabric().schema().find_pattern("joint").unwrap();
    for _ in 0..4 {
        rt.run_frame(DT).unwrap();
    }
    let f = rt.fabric();
    assert_eq!(f.pattern_live(joint), 10, "the ten joints of one ragdoll");
    // every joint names two living bodies: the parts' provisional handles were resolved
    let (a, b) = (f.field("JointPair.a").unwrap(), f.field("JointPair.b").unwrap());
    let ids: Vec<u32> = (0..f.id_page_end() << se_fabric::PAGE_BITS).filter(|&id| f.pattern_of(id) == joint).collect();
    assert_eq!(ids.len(), 10);
    for id in ids {
        for fr in [a, b] {
            let h = se_fabric::Handle(f.read::<u64>(id, fr).unwrap());
            assert!(f.is_alive(h), "joint {id}: {h:?} is not a living body");
        }
    }
    for _ in 0..120 {
        rt.run_frame(DT).unwrap();
    }
}
