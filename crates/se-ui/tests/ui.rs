//! Spec 11 exit tests for the UI: layout from RON screens at several window sizes (U4; the layout
//! runs as a GPU job since spec 12 W3 and is read back), text
//! written by a job only when its value changes (U4), and the GPU UI pass (U1, U3: panels, MTSDF
//! text and icons, images from bindless textures, hidden elements, a still UI uploading nothing,
//! texture rewrites without a full mirror sync). GPU tests are skipped without a suitable device.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{FrameStats, Runtime, RuntimeConfig};
use se_fabric::{Fabric, Handle};
use se_game::Game;
use se_render::{Camera, RenderConfig, Renderer, TEXTURE_RGBA8_SRGB, Target};
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use se_ui::Ui;
use std::path::{Path, PathBuf};

const W: u32 = 800;
const H: u32 = 600;
const TEX: u32 = 64;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/ui")
}

fn out_dir(test: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-ui").join(test)
}

/// 8-texel squares: red and green, alpha 255.
fn checker(phase: u32) -> Vec<u8> {
    (0..TEX * TEX)
        .flat_map(|i| {
            let (x, y) = (i % TEX, i / TEX);
            if ((x / 8) + (y / 8) + phase).is_multiple_of(2) { [220u8, 30, 30, 255] } else { [30u8, 200, 60, 255] }
        })
        .collect()
}

struct App {
    rt: Runtime,
    game: Game,
    ui: Ui,
    texture: u32,
}

fn app(test: &str) -> App {
    let project = se_schema::load_project(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    let (c, mut game) = Game::load(&data()).unwrap_or_else(|e| panic!("{e}"));
    let mut f = Fabric::create(c.arena, &c.schema).unwrap();
    let mut ui = Ui::new(&project);
    ui.prepare_fabric(&mut f, Some(&out_dir(test).join("atlas"))).unwrap_or_else(|e| panic!("{e}"));
    let texture = se_render::store_texture(&mut f, TEX, TEX, TEXTURE_RGBA8_SRGB, &checker(0)).unwrap();
    ui.name_texture("checker", texture);
    game.prepare_fabric(&mut f).unwrap_or_else(|e| panic!("{e}"));
    let mut job_files = vec![data().join("jobs/test.slang")];
    job_files.extend(se_game::module_jobs());
    job_files.extend(se_ui::module_jobs());
    let opts = BuildOptions { out_dir: out_dir(test), job_files, cpu_features: host_cpu_features() };
    let prelude = format!("{}{}", game.prelude(), ui.prelude());
    let mut m = build_jobs_with(&f.schema(), &opts, &prelude).unwrap_or_else(|e| panic!("{e}"));
    game.prepare_jobs(&f, &mut m);
    let solve = SolveOptions { phases: project.pipeline.phases.clone(), ..Default::default() };
    let mut rt = Runtime::new(f, Executor::load(m).unwrap(), &solve, RuntimeConfig { threads: 2, reserve: 1, pin: false })
        .unwrap_or_else(|e| panic!("{e:?}"));
    game.install(&mut rt).unwrap_or_else(|e| panic!("{e}"));
    ui.install(&mut rt, &game).unwrap_or_else(|e| panic!("{e}"));
    ui.spawn_screen(&mut rt, &game, "test").unwrap_or_else(|e| panic!("{e}"));
    App { rt, game, ui, texture }
}

fn frame(a: &mut App) -> FrameStats {
    a.rt.run_frame(1.0 / 60.0).unwrap()
}

/// A widget's layout as the GPU job wrote it (read back): rect, alpha, draw key.
fn layout(a: &App, ren: &mut Renderer, path: &str) -> ([f32; 4], f32, u64) {
    let h = a.ui.find(path).unwrap_or_else(|| panic!("no widget {path}"));
    let comp = a.rt.fabric().schema().find_component("UiLayout").unwrap();
    let b = ren.read_gpu(&a.rt, comp, h.id()).unwrap_or_else(|| panic!("no layout for {path}"));
    let f = |at: usize| f32::from_le_bytes(b[at..at + 4].try_into().unwrap());
    ([f(0), f(4), f(8), f(12)], f(40), u64::from_le_bytes(b[32..40].try_into().unwrap()))
}

#[test]
fn layout_at_three_sizes() {
    let mut a = app("layout");
    let cam = Camera::look_at([0.0, 0.0, 5.0], [0.0; 3]);
    for (k, (w, h)) in [(W, H), (1024u32, 768u32), (640, 360)].into_iter().enumerate() {
        let Some(mut ren) = renderer(&a, "layout", w, h) else { return };
        frame(&mut a);
        ren.render(&mut a.rt, &cam).unwrap();
        let (wf, hf) = (w as f32, h as f32);
        assert_eq!(layout(&a, &mut ren, "test").0, [0.0, 0.0, wf, hf]);
        assert_eq!(layout(&a, &mut ren, "test.count").0, [wf / 2.0 - 200.0, hf - 80.0, wf / 2.0 + 200.0, hf - 20.0]);
        assert_eq!(layout(&a, &mut ren, "test.image").0, [wf - 84.0, 20.0, wf - 20.0, 84.0]);
        assert_eq!(layout(&a, &mut ren, "test.panel").0, [20.0, 20.0, 320.0, 220.0]);
        if k > 0 {
            continue;
        }
        assert_eq!(layout(&a, &mut ren, "test.panel.title").0, [30.0, 30.0, 310.0, 70.0]);
        assert_eq!(layout(&a, &mut ren, "test.panel.row").0, [30.0, 170.0, 310.0, 210.0]);
        for i in 0..3 {
            let x = 30.0 + 50.0 * i as f32;
            assert_eq!(layout(&a, &mut ren, &format!("test.panel.row.box{i}")).0, [x, 170.0, x + 40.0, 210.0]);
        }
        assert_eq!(layout(&a, &mut ren, "test.hidden").1, 0.0, "invisible elements have alpha 0");
        assert_eq!(layout(&a, &mut ren, "test.panel").1, 1.0);
        // draw order: parents before children, siblings in order, depth first
        let keys: Vec<u64> =
            ["test", "test.panel", "test.panel.title", "test.panel.row", "test.panel.row.box0", "test.panel.row.box2", "test.count"]
                .iter()
                .map(|p| layout(&a, &mut ren, p).2)
                .collect();
        assert!(keys.windows(2).all(|w| w[0] < w[1]), "keys in draw order: {keys:x?}");
    }
}

#[test]
fn text_records_only_on_change() {
    let mut a = app("text");
    let count = a.ui.find("test.count").unwrap();
    frame(&mut a);
    frame(&mut a);
    assert_eq!(a.ui.text(&a.rt, count).as_deref(), Some("SCORE 0"));
    // frame k (from 1) advances the counter when k % 10 == 0: five text records then, none else
    for k in 3..=45u32 {
        let st = frame(&mut a);
        let want = if k % 10 == 0 { 5 } else { 0 };
        assert_eq!(st.sets, want, "field sets in frame {k}");
    }
    assert_eq!(a.ui.text(&a.rt, count).as_deref(), Some("SCORE 4"));
    // the host writes text too
    let title = a.ui.find("test.panel.title").unwrap();
    assert!(a.ui.set_text(&mut a.rt, title, "Grüße"));
    assert_eq!(a.ui.text(&a.rt, title).as_deref(), Some("Grüße"));
    assert!(!a.ui.set_text(&mut a.rt, a.ui.find("test.panel").unwrap(), "x"), "a panel has no text");
    // despawning the screen takes its widgets
    let live = |a: &App, h: Handle| a.rt.fabric().is_alive(h);
    a.ui.despawn_screen(&mut a.rt, "test");
    frame(&mut a);
    assert!(!live(&a, count) && !live(&a, title));
    let _ = &a.game;
}

/// An offscreen renderer of `w` x `h` running the UI module's GPU layout job.
fn renderer(a: &App, test: &str, w: u32, h: u32) -> Option<Renderer> {
    let cfg = RenderConfig { validation: true, out_dir: out_dir(test), vsync: true };
    match Renderer::new(Target::Offscreen { width: w, height: h }, a.rt.fabric(), &cfg) {
        Ok(mut r) => {
            r.stats = true;
            let phases = se_schema::load_project(&data()).unwrap().pipeline.phases;
            r.load_gpu_jobs(&a.rt, &phases, &out_dir(test)).unwrap_or_else(|e| panic!("{e}"));
            Some(r)
        }
        Err(e) if e.contains("no Vulkan") => {
            eprintln!("skipped: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

fn px(img: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

fn near(a: [u8; 4], b: [u8; 3], tol: i32) -> bool {
    (0..3).all(|k| (a[k] as i32 - b[k] as i32).abs() <= tol)
}

#[test]
fn gpu_ui_pass() {
    let mut a = app("gpu");
    let Some(mut ren) = renderer(&a, "gpu", W, H) else { return };
    let cam = Camera::look_at([0.0, 0.0, 5.0], [0.0; 3]);
    let mut last = None;
    for _ in 0..4 {
        frame(&mut a);
        last = Some(ren.render_capture(&mut a.rt, &cam).unwrap());
    }
    let img = last.unwrap();
    if let Ok(dir) = std::env::var("SE_UI_CAPTURE") {
        se_render::png::write_rgba(&Path::new(&dir).join("ui.png"), W, H, &img).unwrap();
    }
    let bg = px(&img, 400, 450);
    // the image: texels at pixel centers (1:1), sRGB in and out
    let tex = checker(0);
    for (tx, ty) in [(4u32, 4u32), (12, 4), (4, 12), (60, 60), (33, 17)] {
        let t = &tex[((ty * TEX + tx) * 4) as usize..][..3];
        assert!(near(px(&img, 716 + tx, 20 + ty), [t[0], t[1], t[2]], 1), "image texel ({tx}, {ty})");
    }
    // the panel: fill (linear 0.1, 0.2, 0.8 in an sRGB target), white border, rounded corner
    assert!(near(px(&img, 40, 120), [89, 124, 231], 3), "panel fill {:?}", px(&img, 40, 120));
    assert!(near(px(&img, 21, 120), [255, 255, 255], 8), "panel border {:?}", px(&img, 21, 120));
    assert!(near(px(&img, 20, 20), [bg[0], bg[1], bg[2]], 2), "rounded corner shows the background");
    // icons: the box fills 2/24 .. 22/24 of each stack slot
    for i in 0..3 {
        let p = px(&img, 50 + 50 * i, 190);
        assert!(p[0] > 200 && p[1] < 40 && p[2] < 40, "box {i}: {p:?}");
    }
    // text: white glyph pixels in the title and the counter, panel color between the lines
    let white = |x0: u32, y0: u32, x1: u32, y1: u32| {
        (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| px(&img, x, y)[1] > 240).count()
    };
    assert!(white(30, 30, 310, 70) > 300, "HELLO is drawn: {}", white(30, 30, 310, 70));
    assert!(white(200, 520, 600, 580) > 300, "the counter is drawn");
    assert_eq!(white(40, 80, 300, 160), 0, "nothing white inside the panel below the title");
    // the hidden panel is not drawn
    assert!(near(px(&img, 400, 300), [bg[0], bg[1], bg[2]], 1));
    // icons stay sharp at any size: across the big heart's middle row only its two edges are
    // partly covered (antialiasing over about a pixel each); the small one is drawn too
    let yellow = |x: u32, y: u32| (px(&img, x, y)[1] as f32 - bg[1] as f32) / (255.0 - bg[1] as f32);
    let partial = (20..148).filter(|&x| (0.15..0.85).contains(&yellow(x, 516))).count();
    assert!(yellow(84, 516) > 0.95 && partial <= 4, "sharp 128 px icon: {partial} partly covered pixels");
    assert!(yellow(168, 572) > 0.6, "16 px icon drawn");
    // panel, title (5), three boxes, counter ("SCORE 0"), image, two hearts
    let gs = ren.render(&mut a.rt, &cam).unwrap().gpu.unwrap();
    assert_eq!((gs.ui_elements, gs.ui_quads), (9, 1 + 5 + 3 + 7 + 1 + 2));

    // a still UI uploads nothing: without a change in this frame or the last (the mirror's two
    // copies each take a change once) no bytes are copied
    let (mut quiet, mut prev) = (0, 0);
    for _ in 0..24 {
        let st = frame(&mut a);
        let rep = ren.render(&mut a.rt, &cam).unwrap();
        if st.sets == 0 && prev == 0 {
            assert_eq!(rep.upload.bytes, 0, "a still UI uploads nothing");
            quiet += 1;
        } else {
            assert!(!rep.upload.full && rep.upload.bytes > 0, "a text change uploads its pages");
        }
        prev = st.sets;
    }
    assert!(quiet >= 16);

    // a rewritten texture shows next frame, without a full mirror sync
    se_render::update_texture(&mut a.rt, a.texture, &checker(1)).unwrap();
    frame(&mut a);
    ren.capture_next();
    let rep = ren.render(&mut a.rt, &cam).unwrap();
    let img = ren.take_capture().unwrap();
    assert!(!rep.upload.full, "textures are images, not mirrored");
    let t = &checker(1)[((4 * TEX + 4) * 4) as usize..][..3];
    assert!(near(px(&img, 720, 24), [t[0], t[1], t[2]], 1), "the new texture is drawn");
    ren.wait_idle();
    let (errors, _) = se_render::validation_counts();
    assert_eq!(errors, 0, "validation errors");
}

#[test]
fn text_meshes() {
    use se_render::geometry::generate;
    use se_schema::ui::{MeshGen, TextAlign};
    let a = app("text3d");
    let g = MeshGen::Text3D { font: "main".into(), text: "HI".into(), size: 2.0, depth: 0.3, align: TextAlign::Center };
    let opts = se_slang::kernel::KernelOptions {
        out_dir: out_dir("text3d").join("kernels"),
        files: se_render::kernel_files(),
        cpu_features: host_cpu_features(),
    };
    let mut k = se_slang::kernel::build_kernels(&a.rt.fabric().schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let m = generate(&mut k, &g, Some(&a.ui)).unwrap();
    assert!(m.indices.len() > 30);
    let xs = m.vertices.iter().map(|v| v.pos[0]);
    let (lo, hi) = (xs.clone().fold(f32::MAX, f32::min), xs.fold(f32::MIN, f32::max));
    assert!(lo < -0.5 && hi > 0.5 && (lo + hi).abs() < 0.3, "centered: {lo} .. {hi}");
    let zs: Vec<f32> = m.vertices.iter().map(|v| v.pos[2]).collect();
    assert!(zs.iter().all(|&z| (z.abs() - 0.15).abs() < 1e-5 || z.abs() <= 0.15 + 1e-5));
    // front faces look along +Z
    assert!(m.vertices.iter().any(|v| v.normal == [0.0, 0.0, 1.0]));
    assert!(
        generate(
            &mut k,
            &MeshGen::Text3D { font: "none".into(), text: "x".into(), size: 1.0, depth: 0.1, align: TextAlign::Left },
            Some(&a.ui)
        )
        .is_err()
    );
}
