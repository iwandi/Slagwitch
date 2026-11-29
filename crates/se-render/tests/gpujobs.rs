//! Spec 12 W0/W1 exit tests: GPU jobs compute from mirrored fields, a lookup, a uniform and the
//! engine view for 10 000 instances; a later phase reads the first job's GPU-resident output; the
//! values read back match a CPU reference; a CPU job touching a GPU-resident component does not
//! build. Skipped without a Vulkan 1.3 device with mesh shaders.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_render::{Camera, RenderConfig, Renderer, Target};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const N: u32 = 10_000;
const W: u32 = 64;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/gpujob")
}

fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-render").join(test)
}

fn build(test: &str, extra: &[&str]) -> Result<(Fabric, se_slang::JobModule), String> {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f = Fabric::create(c.arena, &c.schema).unwrap();
    let mut job_files = vec![data().join("jobs/gpu.slang")];
    job_files.extend(extra.iter().map(|e| data().join(e)));
    let opts = BuildOptions { out_dir: out_dir(test), job_files, cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts)?;
    Ok((f, m))
}

#[test]
fn a_cpu_job_cannot_read_a_gpu_resident_component() {
    let e = build("gpujob_bad", &["bad/cpu_reads.slang"]).err().expect("the build fails");
    assert!(e.contains("job peek") && e.contains("Out is written by GPU jobs"), "{e}");
}

#[test]
fn gpu_jobs_match_the_cpu_reference() {
    let (mut f, m) = build("gpujob", &[]).unwrap_or_else(|e| panic!("{e}"));
    let set = &m.gpu;
    assert_eq!(set.jobs.len(), 2);
    let names = ["Out", "Out2", "Seed", "Link", "Transform"].map(|n| f.schema().find_component(n).unwrap());
    let comp = |n: &str| names[["Out", "Out2", "Seed", "Link", "Transform"].iter().position(|x| *x == n).unwrap()];
    assert_eq!(set.resident, vec![comp("Out"), comp("Out2")]);
    assert!(set.mirrored.contains(&comp("Seed")) && set.mirrored.contains(&comp("Link")) && set.mirrored.contains(&comp("Transform")));
    // instances: positions, factors, a link to the previous one; some of the other pattern
    let (thing, other) = (f.schema().find_pattern("thing").unwrap(), f.schema().find_pattern("other").unwrap());
    let mut ids = Vec::new();
    f.spawn(thing, N, |r| ids.extend(r)).unwrap();
    let mut others = Vec::new();
    f.spawn(other, 300, |r| others.extend(r)).unwrap();
    let fr = |f: &Fabric, p: &str| f.field(p).unwrap();
    let (pos, k, to) = (fr(&f, "Transform.pos"), fr(&f, "Seed.k"), fr(&f, "Link.to"));
    let p = |i: u32| [i as f32 * 0.5, -(i as f32), (i % 7) as f32];
    for (n, &id) in ids.iter().enumerate() {
        f.write(id, pos, p(n as u32));
        f.write(id, k, 0.25 + (n % 5) as f32);
        let prev = if n > 0 { f.handle(ids[n - 1]) } else { Handle::NULL };
        f.write(id, to, prev.0);
    }
    let solve = SolveOptions { phases: vec!["a".into(), "b".into()], ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 1, reserve: 0, pin: false }).unwrap();
    let cfg = RenderConfig { validation: true, out_dir: out_dir("gpujob"), vsync: true };
    let mut ren = match Renderer::new(Target::Offscreen { width: W, height: W }, rt.fabric(), &cfg) {
        Ok(r) => r,
        Err(e) if e.contains("no Vulkan") => return eprintln!("skipped: {e}"),
        Err(e) => panic!("{e}"),
    };
    ren.load_gpu_jobs(&rt, &["a".into(), "b".into()], &out_dir("gpujob")).unwrap_or_else(|e| panic!("{e}"));
    ren.set_gpu_uniform("compute_out", "gain", &[3.0f32.to_bits()]).unwrap();
    assert!(ren.set_gpu_uniform("compute_out", "nope", &[0]).is_err());
    let cam = Camera::look_at([0.0, 0.0, 5.0], [0.0; 3]);
    for _ in 0..3 {
        rt.run_frame(1.0 / 60.0).unwrap();
        ren.render(&mut rt, &cam).unwrap();
    }
    let f4 = |b: &[u8], at: usize| -> [f32; 4] {
        std::array::from_fn(|i| f32::from_le_bytes(b[at + 4 * i..at + 4 * i + 4].try_into().unwrap()))
    };
    let (out, out2) = (comp("Out"), comp("Out2"));
    for n in [0usize, 1, 2, 777, 4096, N as usize - 1] {
        let id = ids[n];
        let kf = 0.25 + (n % 5) as f32;
        let other = if n > 0 { p(n as u32 - 1) } else { [0.0; 3] };
        let pp = p(n as u32);
        let want = [pp[0] * kf * 3.0 + other[0], pp[1] * kf * 3.0 + other[1], pp[2] * kf * 3.0 + other[2], id as f32 + W as f32];
        let got = f4(&ren.read_gpu(&rt, out, id).unwrap(), 0);
        for c in 0..4 {
            assert!((got[c] - want[c]).abs() <= 1e-3 * want[c].abs().max(1.0), "instance {n}: {got:?} vs {want:?}");
        }
        // the later phase doubled it; its inout counter ran once per frame
        let b2 = ren.read_gpu(&rt, out2, id).unwrap();
        let v = f4(&b2, 0);
        assert!((0..4).all(|c| (v[c] - 2.0 * got[c]).abs() <= 1e-3 * got[c].abs().max(1.0)), "doubled: {v:?}");
        assert_eq!(u32::from_le_bytes(b2[16..20].try_into().unwrap()), 3, "inout keeps its value across frames");
    }
    // instances without Seed are skipped: their Out stays zero
    assert_eq!(f4(&ren.read_gpu(&rt, out, others[5]).unwrap(), 0), [0.0; 4]);
    assert!(ren.read_gpu(&rt, out2, others[5]).is_none(), "the other pattern has no Out2");
    ren.wait_idle();
    assert_eq!(se_render::validation_counts().0, 0, "validation errors");
}
