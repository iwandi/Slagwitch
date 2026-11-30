//! Spec 13 N1/N2 exit tests: the nav module's jobs plan the same paths as the Rust reference for
//! 1 000 agents, agents walk their paths to the goal, and loaded polygons send replans around.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, FieldRef};
use se_nav::NavMesh;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/nav")
}

fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-nav").join(test)
}

struct World {
    rt: Runtime,
    mesh: NavMesh,
    map: se_schema::nav::MapCfg,
    agents: Vec<u32>,
    crowd: Vec<u32>,
}

fn field(rt: &Runtime, p: &str) -> FieldRef {
    rt.fabric().field(p).unwrap()
}

/// `n` agents on spread walkable cells, all heading for the exit.
fn world(test: &str, n: usize) -> World {
    let project = se_schema::load_project(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let map = project.maps[0].def.clone();
    let mesh = NavMesh::build(&map).unwrap();
    let installed = se_nav::install(&mut f, &mesh).unwrap();
    let mesh_id = installed.mesh;
    let pat = f.schema().find_pattern("agent").unwrap();
    let mut agents = Vec::new();
    f.spawn(pat, n as u32, |r| agents.extend(r)).unwrap();
    let free: Vec<(usize, usize)> = map.cells_of('.');
    let exit = map.cells_of('E')[0];
    let goal = map.center(exit.0, exit.1);
    let fr = |f: &Fabric, p: &str| f.field(p).unwrap();
    let (pos, gf, mf, sp, last) =
        (fr(&f, "Transform.pos"), fr(&f, "NavAgent.goal"), fr(&f, "NavAgent.mesh"), fr(&f, "NavAgent.speed"), fr(&f, "NavAgent.last"));
    for (k, &id) in agents.iter().enumerate() {
        let (x, r) = free[(k * 7919) % free.len()];
        let p = map.center(x, r);
        f.write(id, pos, p);
        f.write(id, last, p);
        f.write(id, gf, goal);
        f.write(id, mf, mesh_id);
        f.write(id, sp, 4.0f32);
    }
    let mut job_files = se_nav::module_jobs();
    job_files.push(data().join("jobs/move.slang"));
    let m = build_jobs(&f.schema(), &BuildOptions { out_dir: out_dir(test), job_files, cpu_features: host_cpu_features() })
        .unwrap_or_else(|e| panic!("{e}"));
    let solve = SolveOptions { phases: project.pipeline.phases.clone(), ..Default::default() };
    let rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 4, reserve: 0, pin: false }).unwrap();
    World { rt, mesh, map, agents, crowd: installed.crowd }
}

fn path_of(rt: &Runtime, id: u32) -> (Vec<[f32; 2]>, bool) {
    let f = rt.fabric();
    let n = f.read::<u32>(id, field(rt, "NavPath.n")).unwrap() as usize;
    let complete = f.read::<u32>(id, field(rt, "NavPath.complete")).unwrap() != 0;
    let pts = f.read::<[f32; 16]>(id, field(rt, "NavPath.pts")).unwrap();
    ((0..n).map(|k| [pts[2 * k], pts[2 * k + 1]]).collect(), complete)
}

#[test]
fn jobs_plan_like_the_reference() {
    let mut w = world("plan_reference", 1000);
    w.rt.run_frame(1.0 / 60.0).unwrap();
    let exit = w.map.cells_of('E')[0];
    let g = w.map.center(exit.0, exit.1);
    let (mut compared, mut matched) = (0, 0);
    for &id in &w.agents {
        let p = w.rt.fabric().read::<[f32; 3]>(id, field(&w.rt, "NavAgent.last")).unwrap();
        // the plan was made from the position before this frame's walk: the start cell's center
        let start = w.map.center(
            ((p[0] / w.map.cell) + 0.5 * w.map.width() as f32) as usize,
            ((p[2] / w.map.cell) + 0.5 * w.map.height() as f32) as usize,
        );
        let want = w.mesh.find_path([start[0], start[2]], [g[0], g[2]], 0.3, &|_| 0.0);
        let (got, complete) = path_of(&w.rt, id);
        let status = w.rt.fabric().read::<u32>(id, field(&w.rt, "NavAgent.status")).unwrap();
        let Some(want) = want else {
            assert_eq!(status, 1, "no path in the reference: the job agrees");
            continue;
        };
        let k = want.len().min(8);
        assert_eq!(complete, want.len() <= 8, "agent {id}: completeness");
        let exact = got.len() == k && got.iter().zip(&want).all(|(a, b)| (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3);
        if exact {
            matched += 1;
        } else if complete {
            // near-equal routes (around a pillar either way) may differ by float rounding: the
            // lengths agree
            let len = |pts: &[[f32; 2]]| {
                let mut from = [start[0], start[2]];
                pts.iter().fold(0.0f32, |acc, q| {
                    let d = ((q[0] - from[0]).powi(2) + (q[1] - from[1]).powi(2)).sqrt();
                    from = *q;
                    acc + d
                })
            };
            let (a, b) = (len(&got), len(&want));
            assert!((a - b).abs() <= 0.01 * b, "agent {id} from {start:?}: length {a} vs {b}: {got:?} vs {want:?}");
        }
        compared += 1;
    }
    assert!(compared > 900, "{compared} paths compared");
    assert!(matched * 100 >= compared * 95, "{matched} of {compared} corner for corner");
    let plans: u32 = w.agents.iter().map(|&id| w.rt.fabric().read::<u32>(id, field(&w.rt, "NavAgent.plans")).unwrap()).sum();
    assert_eq!(plans as usize, w.agents.len(), "one plan each in the first frame");
}

#[test]
fn agents_walk_to_the_goal() {
    let mut w = world("plan_walk", 300);
    for _ in 0..60 * 30 {
        w.rt.run_frame(1.0 / 60.0).unwrap();
    }
    let arrived = w.agents.iter().filter(|&&id| w.rt.fabric().read::<u32>(id, field(&w.rt, "NavAgent.status")).unwrap() == 2).count();
    for &id in w.agents.iter().filter(|&&id| w.rt.fabric().read::<u32>(id, field(&w.rt, "NavAgent.status")).unwrap() != 2).take(5) {
        let f = w.rt.fabric();
        eprintln!(
            "agent {id}: status {} pos {:?} path {:?} plans {}",
            f.read::<u32>(id, field(&w.rt, "NavAgent.status")).unwrap(),
            f.read::<[f32; 3]>(id, field(&w.rt, "Transform.pos")).unwrap(),
            path_of(&w.rt, id),
            f.read::<u32>(id, field(&w.rt, "NavAgent.plans")).unwrap()
        );
    }
    assert!(arrived * 100 >= w.agents.len() * 98, "{arrived} of {} arrived", w.agents.len());
    // every agent stayed on the mesh
    for &id in &w.agents {
        let p = w.rt.fabric().read::<[f32; 3]>(id, field(&w.rt, "Transform.pos")).unwrap();
        assert!(w.mesh.locate([p[0], p[2]]).is_some(), "agent {id} left the mesh at {p:?}");
    }
}

#[test]
fn loaded_lanes_are_avoided() {
    let mut w = world("plan_crowd", 1);
    let id = w.agents[0];
    let start = w.map.cells_of('S')[0];
    let p = w.map.center(start.0, start.1);
    let pos_f = field(&w.rt, "Transform.pos");
    w.rt.fabric_mut().write(id, pos_f, p);
    w.rt.run_frame(1.0 / 60.0).unwrap();
    // the short upper lane (row 4)
    let (free, _) = path_of(&w.rt, id);
    assert!(free.iter().all(|q| q[1] < 0.0), "the free path takes the upper lane: {free:?}");
    // load the upper lane's polygons: the replan goes through the lower field
    let lane: Vec<u32> = (12..28)
        .filter_map(|x| {
            w.mesh.locate({
                let c = w.map.center(x, 4);
                [c[0], c[2]]
            })
        })
        .collect();
    let load = field(&w.rt, "NavCrowd.mass");
    for &poly in &lane {
        w.rt.write(w.crowd[poly as usize], load, 400.0f32);
    }
    w.rt.fabric_mut().write(id, pos_f, p);
    w.rt.write(id, field(&w.rt, "NavAgent.replan"), 0.0f32);
    w.rt.run_frame(1.0 / 60.0).unwrap();
    let (around, _) = path_of(&w.rt, id);
    assert!(around.iter().any(|q| q[1] > 2.0), "the replan avoids the loaded lane: {around:?}");
    let reference = w
        .mesh
        .find_path(
            [p[0], p[2]],
            {
                let e = w.map.cells_of('E')[0];
                let g = w.map.center(e.0, e.1);
                [g[0], g[2]]
            },
            0.3,
            &|q| if lane.contains(&q) { 400.0 } else { 0.0 },
        )
        .unwrap();
    assert_eq!(around.len(), reference.len().min(8));
}
