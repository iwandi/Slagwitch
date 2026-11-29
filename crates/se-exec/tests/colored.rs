//! P0 (spec 08 §4): `[Colored]` constraint jobs writing other instances through `RWLookup<C>`,
//! resolved references, repeated phases. Distance links between masses are relaxed Gauss-Seidel
//! style per graph color; the result is bit-exact against a Rust reference that colors the same
//! way, on 1–32 threads.
use se_exec::Executor;
use se_exec::plan::{SolveOptions, solve};
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_slang::{BuildOptions, JobModule, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const COLORS: usize = 23; // + overflow (se_exec::MAX_COLORS)

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/colored")
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

fn module(test: &str, files: &[&str]) -> Result<JobModule, String> {
    let f = fabric();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-exec").join(test),
        job_files: files.iter().map(|x| data().join("jobs").join(x)).collect(),
        cpu_features: host_cpu_features(),
    };
    build_jobs(&f.schema(), &opts)
}

fn opts() -> SolveOptions {
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    SolveOptions { phases: p.phases, repeat: p.repeat.into_iter().collect(), ..Default::default() }
}

fn hash(i: u32) -> u32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^ (x >> 12)
}

struct World {
    nodes: Vec<Handle>,
    links: Vec<(u32, Handle, Handle, f32)>, // (link id, a, b, rest)
}

/// A chain of masses plus random cross links, a hub with more links than colors (overflow),
/// links to ghosts (no Mass: they do not take colors and are skipped by the job), and a few
/// static masses (w = 0).
fn build(f: &mut Fabric) -> World {
    let pat = |f: &Fabric, n: &str| f.schema().find_pattern(n).unwrap();
    let (x, w) = (f.field("Mass.x").unwrap(), f.field("Mass.w").unwrap());
    let mut ids = Vec::new();
    f.spawn(pat(f, "node"), 2000, |r| ids.extend(r)).unwrap();
    let nodes: Vec<Handle> = ids.iter().map(|&i| f.handle(i)).collect();
    for (k, &id) in ids.iter().enumerate() {
        f.write(id, x, k as f32 * 1.5 + (hash(id) % 100) as f32 * 0.01);
        f.write(id, w, if k % 97 == 0 { 0.0f32 } else { 0.5 + (hash(id * 3) % 10) as f32 * 0.1 });
    }
    let mut g = Vec::new();
    f.spawn(pat(f, "ghost"), 3, |r| g.extend(r)).unwrap();
    let ghosts: Vec<Handle> = g.iter().map(|&i| f.handle(i)).collect();
    let mut pairs: Vec<(Handle, Handle, f32)> = Vec::new();
    for k in 0..nodes.len() - 1 {
        pairs.push((nodes[k], nodes[k + 1], 1.0));
    }
    for k in 0..1500u32 {
        let (i, j) = (hash(k * 7) as usize % nodes.len(), hash(k * 7 + 1) as usize % nodes.len());
        if i != j {
            pairs.push((nodes[i], nodes[j], (hash(k) % 50) as f32 * 0.1));
        }
    }
    for k in 1..60 {
        pairs.push((nodes[5], nodes[k * 11], 2.0)); // hub: 59 links at node 5
    }
    for (k, &gh) in ghosts.iter().enumerate() {
        pairs.push((nodes[k * 3], gh, 1.0));
    }
    let mut lids = Vec::new();
    f.spawn(pat(f, "link"), pairs.len() as u32, |r| lids.extend(r)).unwrap();
    let (fa, fb, fr) = (f.field("Link.a").unwrap(), f.field("Link.b").unwrap(), f.field("Link.rest").unwrap());
    let mut links = Vec::new();
    for (&id, &(a, b, rest)) in lids.iter().zip(&pairs) {
        f.write(id, fa, a.0);
        f.write(id, fb, b.0);
        f.write(id, fr, rest);
        links.push((id, a, b, rest));
    }
    links.sort_by_key(|l| l.0);
    let mut c = Vec::new();
    f.spawn(pat(f, "clock"), 1, |r| c.extend(r)).unwrap();
    World { nodes, links }
}

/// Rust reference: the same greedy coloring in id order, colors in order (overflow last),
/// links within a color in id order, `iterations` Gauss-Seidel sweeps per frame.
fn reference(f: &Fabric, w: &World, frames: u32, iterations: u32) -> Vec<f32> {
    let (fx, fw) = (f.field("Mass.x").unwrap(), f.field("Mass.w").unwrap());
    let pos: std::collections::HashMap<u64, usize> = w.nodes.iter().enumerate().map(|(i, h)| (h.0, i)).collect();
    let idx = |h: Handle| pos.get(&h.0).copied();
    let mut x: Vec<f32> = w.nodes.iter().map(|h| f.read(h.id(), fx).unwrap()).collect();
    let m: Vec<f32> = w.nodes.iter().map(|h| f.read(h.id(), fw).unwrap()).collect();
    let mut taken: Vec<Vec<bool>> = vec![vec![false; w.nodes.len()]; COLORS];
    let mut colors: Vec<Vec<usize>> = vec![Vec::new(); COLORS + 1];
    for (li, &(_, a, b, _)) in w.links.iter().enumerate() {
        let mut t: Vec<usize> = [a, b].iter().filter_map(|&h| idx(h)).collect();
        t.dedup();
        match (0..COLORS).find(|&c| t.iter().all(|&n| !taken[c][n])) {
            Some(c) => {
                t.iter().for_each(|&n| taken[c][n] = true);
                colors[c].push(li);
            }
            None => colors[COLORS].push(li),
        }
    }
    assert!(!colors[COLORS].is_empty(), "the hub overflows the colors");
    for _ in 0..frames * iterations {
        for c in &colors {
            for &li in c {
                let (_, a, b, rest) = w.links[li];
                let (Some(ia), Some(ib)) = (idx(a), idx(b)) else { continue };
                let s = m[ia] + m[ib];
                if s <= 0.0 {
                    continue;
                }
                let d = x[ib] - x[ia] - rest;
                x[ia] += d * m[ia] / s;
                x[ib] -= d * m[ib] / s;
            }
        }
    }
    x
}

fn runtime(m: &JobModule, threads: usize) -> (Runtime, World) {
    let mut f = fabric();
    let w = build(&mut f);
    let ex = Executor::load(m.clone()).unwrap();
    (Runtime::new(f, ex, &opts(), RuntimeConfig { threads, reserve: 0, pin: false }).unwrap(), w)
}

#[test]
fn colored_links_match_the_sequential_reference_on_any_thread_count() {
    let m = module("colored", &["links.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let (frames, iterations) = (3, 4);
    let mut results: Vec<Vec<u32>> = Vec::new();
    for threads in [1, 4, 16, 32] {
        let (mut rt, w) = runtime(&m, threads);
        let want = reference(rt.fabric(), &w, frames, iterations);
        for _ in 0..frames {
            rt.run_frame(1.0 / 60.0).unwrap();
        }
        let f = rt.fabric();
        let fx = f.field("Mass.x").unwrap();
        let got: Vec<f32> = w.nodes.iter().map(|h| f.read(h.id(), fx).unwrap()).collect();
        for (i, (g, e)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g.to_bits(), e.to_bits(), "node {i} on {threads} threads: {g} vs {e}");
        }
        // links to ghosts never ran; every other link ran once per iteration
        let hits = f.field("Link.hits").unwrap();
        let ghost_links = w.links.iter().filter(|l| !w.nodes.contains(&l.2)).count();
        let ran = w.links.iter().filter(|l| f.read::<u32>(l.0, hits).unwrap() == frames * iterations).count();
        assert_eq!(ran + ghost_links, w.links.len());
        let relax = rt.executor().job_id("relax").unwrap();
        let sizes = rt.executor().color_sizes(relax).unwrap();
        assert_eq!(sizes.len(), se_exec::MAX_COLORS);
        assert!(sizes[se_exec::MAX_COLORS - 1] > 0, "overflow color used: {sizes:?}");
        results.push(got.iter().map(|v| v.to_bits()).collect());
    }
    assert!(results.windows(2).all(|p| p[0] == p[1]));
}

#[test]
fn repeated_phases_run_their_levels_n_times() {
    let m = module("repeat", &["links.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let (mut rt, _) = runtime(&m, 4);
    assert!(rt.plan().dump(rt.executor()).contains("phase solve (x4)"));
    let f = rt.fabric();
    let clock = (0..f.id_page_end() << 8).find(|&i| f.has(i, f.schema().find_component("Clock").unwrap())).unwrap();
    let (sum, steps) = (f.field("Clock.sum").unwrap(), f.field("Clock.steps").unwrap());
    rt.run_frame(0.1).unwrap();
    assert_eq!(rt.fabric().read::<u32>(clock, sum), Some(1 + 2 + 3 + 4));
    assert_eq!(rt.fabric().read::<u32>(clock, steps), Some(4));
    rt.set_repeat("solve", 2).unwrap();
    rt.run_frame(0.1).unwrap();
    assert_eq!(rt.fabric().read::<u32>(clock, sum), Some(10 + 1 + 2));
    assert!(rt.set_repeat("prep", 3).is_err(), "only repeated phases change their count");
}

#[test]
fn rwlookup_needs_colors_and_colored_fields_stay_put() {
    let e = module("bad_rw", &["bad_rw.slang"]).err().expect("RWLookup without [Colored] must fail");
    assert!(e.contains("[Colored"), "{e}");
    let m = module("bad_write", &["links.slang", "bad_write.slang"]).unwrap_or_else(|e| panic!("{e}"));
    let ex = Executor::load(m).unwrap();
    let e = solve(&ex, &opts()).err().expect("writing a colored field must fail").join("\n");
    assert!(e.contains("retarget writes Link.a, a [Colored] field of job relax"), "{e}");
}
