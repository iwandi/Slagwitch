//! TQ4 (spec 09 §8): the cost of routing animation contributions. 100k animated values, on 1 and
//! all threads: by animators (sampled and resolved in one job, no routing), by one track each
//! (sampled in `animate`, gathered, sorted by target, resolved in `resolve`), and by two blended
//! tracks per value (200k tracks).
//!   cargo run -p se-exec --release --example anim_bench
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::Path;
use std::time::Instant;

const N: u32 = 100_000;
const FRAMES: u32 = 100;

#[derive(Clone, Copy)]
enum Mode {
    Animators,
    Tracks(u32),
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let data = root.join("tests/data/anim");
    let c = se_schema::load_and_compile(&data).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let pipeline = se_schema::load_project(&data).unwrap().pipeline;
    let solve = SolveOptions { phases: pipeline.phases, phase_clocks: pipeline.phase_clocks.into_iter().collect(), ..Default::default() };
    let f0 = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions {
        out_dir: root.join("../../target/anim_bench"),
        job_files: vec![data.join("jobs/anim.slang")],
        cpu_features: host_cpu_features(),
    };
    let module = build_jobs(&f0.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    drop(f0);
    let all = std::thread::available_parallelism().map(|x| x.get()).unwrap_or(1).saturating_sub(1).max(1);
    println!("{N} animated Transform.pos values, {FRAMES} frames (best of 3), ms per frame");
    println!("{:>22} {:>8} {:>10} {:>10} {:>10}", "", "threads", "frame", "animate", "resolve");
    for (name, mode) in [("animators", Mode::Animators), ("1 track each", Mode::Tracks(1)), ("2 tracks each", Mode::Tracks(2))] {
        for threads in [1, all] {
            let fabric = Fabric::create(c.arena, &c.schema).unwrap();
            let ex = Executor::load(module.clone()).unwrap();
            let mut rt = Runtime::new(fabric, ex, &solve, RuntimeConfig { threads, reserve: 0, pin: true }).unwrap();
            setup(&mut rt, mode);
            for _ in 0..10 {
                rt.run_frame(1.0 / 60.0).unwrap(); // warm-up
            }
            let mut best = (f64::MAX, 0.0, 0.0);
            for _ in 0..3 {
                let (mut animate, mut resolve) = (0u64, 0u64);
                let t = Instant::now();
                for _ in 0..FRAMES {
                    let st = rt.run_frame(1.0 / 60.0).unwrap();
                    animate += st.phase_us[0] as u64;
                    resolve += st.phase_us[1] as u64;
                }
                let frame = t.elapsed().as_secs_f64() * 1e3 / FRAMES as f64;
                if frame < best.0 {
                    best = (frame, animate as f64 / 1e3 / FRAMES as f64, resolve as f64 / 1e3 / FRAMES as f64);
                }
            }
            println!("{name:>22} {threads:>8} {:>10.3} {:>10.3} {:>10.3}", best.0, best.1, best.2);
        }
    }
}

fn setup(rt: &mut Runtime, mode: Mode) {
    let f = rt.fabric_mut();
    let crate_ = f.schema().find_pattern("crate").unwrap();
    let mut ids = Vec::new();
    f.spawn(crate_, N, |r| ids.extend(r)).unwrap();
    let ex = rt.executor_mut();
    let clips: Vec<u32> = (0..16)
        .map(|k| {
            let k = k as f32;
            ex.add_clip("Transform.pos", &[(0.0f32, [k, 0.0, 0.0]), (0.5 + 0.1 * k, [0.0, k, 1.0]), (2.0, [-k, 1.0, 0.0])]).unwrap()
        })
        .collect();
    let f = rt.fabric_mut();
    match mode {
        Mode::Animators => {
            let a = f.schema().find_component("Animator_Transform_pos").unwrap();
            let clip = f.field("Animator_Transform_pos.clip").unwrap();
            for (i, &id) in ids.iter().enumerate() {
                f.add_component(f.handle(id), a).unwrap();
                f.write(id, clip, clips[i % 16]);
            }
        }
        Mode::Tracks(per) => {
            let track = f.schema().find_pattern("track").unwrap();
            let mut tracks = Vec::new();
            f.spawn(track, N * per, |r| tracks.extend(r)).unwrap();
            let (target, clip, weight) = (
                f.field("Track_Transform_pos.target").unwrap(),
                f.field("Track_Transform_pos.clip").unwrap(),
                f.field("Track_Transform_pos.weight").unwrap(),
            );
            // tracks in a different order than their targets (as gameplay would create them)
            for (k, &t) in tracks.iter().enumerate() {
                let i = (k as u64 * 7919 % (N as u64 * per as u64)) as usize / per as usize;
                f.write(t, target, f.handle(ids[i]).0);
                f.write(t, clip, clips[k % 16]);
                f.write(t, weight, 1.0 / per as f32);
            }
        }
    }
}
