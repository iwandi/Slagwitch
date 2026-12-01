//! Spec 12 W2 exit tests: every procedural shape, generated in the mesh shader from its
//! parameters, covers the same pixels as the same shape built on the CPU as a mesh asset, in the
//! same colors; level of detail lowers the triangle count of far shapes. Skipped without a Vulkan
//! 1.3 device with mesh shaders.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_render::geometry::{build_meshes, generate};
use se_render::{Camera, RenderConfig, Renderer, Target};
use se_schema::ui::{MeshGen, Outline};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

const W: u32 = 200;
const H: u32 = 160;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/proc")
}

fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-render").join(test)
}

fn runtime(test: &str) -> Runtime {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let f = Fabric::create(c.arena, &c.schema).unwrap();
    let opts = BuildOptions { out_dir: out_dir(test), job_files: vec![], cpu_features: host_cpu_features() };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let solve = SolveOptions { phases: vec!["main".into()], ..Default::default() };
    Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 1, reserve: 0, pin: false }).unwrap()
}

fn renderer(rt: &Runtime, test: &str) -> Option<Renderer> {
    let cfg = RenderConfig { validation: true, out_dir: out_dir(test), vsync: true };
    match Renderer::new(Target::Offscreen { width: W, height: H }, rt.fabric(), &cfg) {
        Ok(mut r) => {
            r.stats = true;
            Some(r)
        }
        Err(e) if e.contains("no Vulkan") => {
            eprintln!("skipped: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

/// Spawns one instance of `pattern` at the origin with `color`; returns its id.
fn spawn(rt: &mut Runtime, pattern: &str, color: [f32; 4], pos: [f32; 3]) -> u32 {
    let f = rt.fabric_mut();
    let p = f.schema().find_pattern(pattern).unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 1, |r| ids.extend(r)).unwrap();
    let (c, t) = (f.field("Renderable.color").unwrap(), f.field("Transform.pos").unwrap());
    f.write(ids[0], c, color);
    f.write(ids[0], t, pos);
    ids[0]
}

fn set_shape(rt: &mut Runtime, id: u32, shape: u32, segments: u32, params: [f32; 4]) {
    let f = rt.fabric_mut();
    let (s, n, p) = (f.field("Procedural.shape").unwrap(), f.field("Procedural.segments").unwrap(), f.field("Procedural.params").unwrap());
    f.write(id, s, shape);
    f.write(id, n, segments);
    f.write(id, p, params);
}

fn hide(rt: &mut Runtime, id: u32) {
    let f = rt.fabric_mut();
    let t = f.field("Transform.pos").unwrap();
    f.write(id, t, [0.0f32, 0.0, 100.0]); // behind the camera
}

fn px(img: &[u8], i: usize) -> [i32; 3] {
    [img[4 * i] as i32, img[4 * i + 1] as i32, img[4 * i + 2] as i32]
}

#[test]
fn procedural_shapes_match_their_meshes() {
    let mut rt = runtime("proc_shapes");
    // (shape, segments, params) and the same shape as a CPU mesh
    let torus_profile: Vec<(f32, f32)> =
        (0..=12).map(|k| k as f32 * std::f32::consts::TAU / 12.0).map(|a| (0.45 + 0.18 * a.cos(), 0.18 * a.sin())).collect();
    let cases: Vec<(&str, u32, u32, [f32; 4], MeshGen)> = vec![
        ("box", 0, 4, [0.5, 0.4, 0.3, 0.0], MeshGen::Box { size: (1.0, 0.8, 0.6) }),
        ("sphere", 1, 24, [0.6, 0.0, 0.0, 0.0], MeshGen::Sphere { radius: 0.6, segments: 24, rings: Some(12), lods: 1 }),
        ("torus", 2, 24, [0.45, 0.18, 0.0, 0.0], MeshGen::Lathe { profile: torus_profile, segments: 24 }),
        (
            "frustum",
            3,
            24,
            [0.5, 0.2, 1.0, 0.0],
            MeshGen::Lathe { profile: vec![(0.0, -0.5), (0.5, -0.5), (0.2, 0.5), (0.0, 0.5)], segments: 24 },
        ),
        (
            "prism",
            4,
            5,
            [0.7, 0.3, 0.4, 0.0],
            MeshGen::Extrude {
                points: None,
                shape: Some(Outline::Star { points: 5, outer: 0.7, inner: 0.3, twist: 0.0 }),
                holes: vec![],
                height: 0.4,
                flat: true,
            },
        ),
    ];
    let named: Vec<(String, MeshGen)> = cases.iter().map(|c| (c.0.to_string(), c.4.clone())).collect();
    let ko = se_slang::kernel::KernelOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-render/proc-kernels"),
        files: se_render::kernel_files(),
        cpu_features: host_cpu_features(),
    };
    let mut k = se_slang::kernel::build_kernels(&rt.fabric().schema(), &ko).unwrap_or_else(|e| panic!("{e}"));
    let mesh_ids: Vec<u32> = build_meshes(rt.fabric_mut(), &mut k, &named, None).unwrap().into_iter().map(|(_, id)| id).collect();
    assert!(cases.iter().all(|c| !generate(&mut k, &c.4, None).unwrap().indices.is_empty()));
    let color = [0.9, 0.5, 0.2, 1.0];
    let proc_id = spawn(&mut rt, "shape", color, [0.0; 3]);
    let mesh_id = spawn(&mut rt, "mesh", color, [0.0, 0.0, 100.0]);
    let none = rt.fabric().field("Renderable.mesh").unwrap();
    rt.fabric_mut().write(proc_id, none, u32::MAX);
    let Some(mut ren) = renderer(&rt, "proc_shapes") else { return };
    // the meshes have no LOD chain: compare at full resolution
    ren.lod_px = 0.0;
    let cam = Camera::look_at([1.3, 1.1, 2.4], [0.0, 0.0, 0.0]);
    let bg = {
        hide(&mut rt, proc_id);
        rt.run_frame(1.0 / 60.0).unwrap();
        let img = ren.render_capture(&mut rt, &cam).unwrap();
        px(&img, 0)
    };
    for (k, (name, shape, seg, params, _)) in cases.iter().enumerate() {
        // the procedural shape
        set_shape(&mut rt, proc_id, *shape, *seg, *params);
        let t = rt.fabric().field("Transform.pos").unwrap();
        rt.fabric_mut().write(proc_id, t, [0.0f32; 3]);
        hide(&mut rt, mesh_id);
        rt.run_frame(1.0 / 60.0).unwrap();
        let a = ren.render_capture(&mut rt, &cam).unwrap();
        // the same shape as a mesh
        hide(&mut rt, proc_id);
        rt.fabric_mut().write(mesh_id, t, [0.0f32; 3]);
        rt.fabric_mut().write(mesh_id, none, mesh_ids[k]);
        rt.run_frame(1.0 / 60.0).unwrap();
        let b = ren.render_capture(&mut rt, &cam).unwrap();
        if let Ok(dir) = std::env::var("SE_PROC_CAPTURE") {
            se_render::png::write_rgba(&Path::new(&dir).join(format!("proc_{name}.png")), W, H, &a).unwrap();
            se_render::png::write_rgba(&Path::new(&dir).join(format!("mesh_{name}.png")), W, H, &b).unwrap();
        }
        let on = |img: &[u8], i: usize| px(img, i).iter().zip(bg).any(|(&x, y)| (x - y).abs() > 6);
        let (mut both, mut either, mut diff) = (0usize, 0usize, 0i64);
        for i in 0..(W * H) as usize {
            let (pa, pb) = (on(&a, i), on(&b, i));
            if pa || pb {
                either += 1;
            }
            if pa && pb {
                both += 1;
                diff += px(&a, i).iter().zip(px(&b, i)).map(|(&x, y)| (x - y).abs() as i64).sum::<i64>();
            }
        }
        let iou = both as f64 / either.max(1) as f64;
        let mean = diff as f64 / (3 * both.max(1)) as f64;
        eprintln!("{name}: {either} pixels, IoU {iou:.3}, mean color difference {mean:.1}");
        assert!(either > 1500, "{name} is drawn");
        assert!(iou > 0.96, "{name}: the procedural shape covers the mesh's pixels (IoU {iou:.3})");
        assert!(mean < 14.0, "{name}: same shading (mean difference {mean:.1})");
        hide(&mut rt, mesh_id);
    }
    ren.wait_idle();
    assert_eq!(se_render::validation_counts().0, 0, "validation errors");
}

#[test]
fn far_shapes_get_fewer_triangles() {
    let mut rt = runtime("proc_lod");
    let id = spawn(&mut rt, "shape", [1.0; 4], [0.0, 0.0, -2.0]);
    let none = rt.fabric().field("Renderable.mesh").unwrap();
    rt.fabric_mut().write(id, none, u32::MAX);
    set_shape(&mut rt, id, 1, 64, [0.8, 0.0, 0.0, 0.0]);
    let Some(mut ren) = renderer(&rt, "proc_lod") else { return };
    let cam = Camera::look_at([0.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
    let tris = |rt: &mut Runtime, ren: &mut Renderer| {
        let mut last = 0;
        for _ in 0..3 {
            rt.run_frame(1.0 / 60.0).unwrap();
            if let Some(g) = ren.render(rt, &cam).unwrap().gpu {
                last = g.proc_triangles;
            }
        }
        last
    };
    let near = tris(&mut rt, &mut ren);
    assert_eq!(near, 64 * 32 * 2, "full resolution up close");
    let t = rt.fabric().field("Transform.pos").unwrap();
    rt.fabric_mut().write(id, t, [0.0f32, 0.0, -60.0]);
    let far = tris(&mut rt, &mut ren);
    assert!(far > 0 && far * 8 <= near, "far: {far} triangles, near: {near}");
    ren.lod_px = 0.0;
    assert_eq!(tris(&mut rt, &mut ren), near, "no LOD: full resolution");
    ren.wait_idle();
    assert_eq!(se_render::validation_counts().0, 0, "validation errors");
}
