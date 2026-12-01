//! Slang-Eng app shell (spec 14 §4): runs a project. A project is config, Slang jobs and assets;
//! its `engine.ron` names the modules it uses and the `app` section (window, stepping, startup
//! screens, players). [`App::open`] runs the load sequence every game used to hand-roll:
//!
//! 1. load the project and its modules, compile, create the fabric, build the modules' and the
//!    project's kernels (spec 15 §2);
//! 2. module load-time builds: SDF atlases (ui), generated meshes (render), the active map's
//!    navmesh (nav, kernel `nav_build`), then native [`ModuleHost`]s;
//! 3. the gameplay tables (tuning with map exports and `--set` overrides);
//! 4. build every module's and the project's jobs, solve the pipeline, start the runtime;
//! 5. install the gameplay and UI tables, open the window (or an offscreen target), load the
//!    GPU jobs, spawn the startup screens.
//!
//! [`App::run`] is the frame loop: window and devices, `Viewport` written before the steps,
//! fixed steps, `EngineStats` written after them, rendering from the fabric's `Camera`
//! singleton, captures and the report line. Load time allocates; the loop allocates only in
//! reports and player events.
use se_exec::Executor;
use se_exec::pacing::FixedStep;
use se_exec::runtime::{FrameStats, Runtime, RuntimeConfig};
use se_fabric::{Fabric, FieldRef, Handle};
use se_game::Game;
use se_game::input::{DevicesWriter, SOURCE_AI};
use se_input::{Devices, RawEvent};
use se_render::{Camera, RenderConfig, Renderer, Target, view_projection, win32};
use se_schema::Project;
use se_schema::gameplay::Value;
use se_slang::kernel::{KernelLib, KernelOptions, build_kernels};
use se_slang::{BuildOptions, build_jobs_with, host_cpu_features};
use se_ui::Ui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub use se_exec;
pub use se_fabric;
pub use se_game;
pub use se_render;
pub use se_schema;

// ---- options ------------------------------------------------------------------------------------
/// Command-line options, common to every project.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Stop after this many presented frames.
    pub frames: Option<u64>,
    /// No window: render to an offscreen target, one step per frame (deterministic captures).
    pub offscreen: bool,
    /// Write the last frame to this PNG.
    pub capture: Option<PathBuf>,
    pub validation: bool,
    pub novsync: bool,
    /// Worker threads (0: logical CPUs minus `engine.ron` `threads.reserve`).
    pub threads: usize,
    /// Module options (`ui.cpu_layout`), added to `engine.ron` `options`.
    pub opts: Vec<String>,
    /// Tuning overrides: (path, value as RON).
    pub sets: Vec<(String, String)>,
    /// Variables (`map`), over `engine.ron` `app.vars`.
    pub vars: BTreeMap<String, String>,
    /// Print the stats line every report window.
    pub report: bool,
    /// No UI screens at start.
    pub no_screens: bool,
    /// Where generated Slang, binaries and caches go (default `target/<project>`).
    pub out_dir: Option<PathBuf>,
}

pub const USAGE: &str = "options: --frames N  --offscreen  --capture out.png  --validation  --novsync  --threads N\n\
         \x20        --opt module.option  --set group.field=value  --var name=value  --report  --noscreens  --out DIR";

impl Options {
    /// Parses `args` (without the program name).
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
        let mut o = Options::default();
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            let mut val = |what: &str| it.next().ok_or_else(|| format!("{a}: {what} expected"));
            match a.as_str() {
                "--frames" => o.frames = Some(val("N")?.parse().map_err(|_| "--frames N")?),
                "--offscreen" => o.offscreen = true,
                "--capture" => o.capture = Some(PathBuf::from(val("a file")?)),
                "--validation" => o.validation = true,
                "--novsync" => o.novsync = true,
                "--threads" => o.threads = val("N")?.parse().map_err(|_| "--threads N")?,
                "--opt" => o.opts.push(val("module.option")?),
                "--set" => {
                    let v = val("group.field=value")?;
                    let (k, x) = v.split_once('=').ok_or("--set group.field=value")?;
                    o.sets.push((k.into(), x.into()));
                }
                "--var" => {
                    let v = val("name=value")?;
                    let (k, x) = v.split_once('=').ok_or("--var name=value")?;
                    o.vars.insert(k.into(), x.into());
                }
                "--report" => o.report = true,
                "--noscreens" => o.no_screens = true,
                "--out" => o.out_dir = Some(PathBuf::from(val("a directory")?)),
                "--help" | "-h" => return Err(USAGE.into()),
                x => return Err(format!("unknown argument {x}\n{USAGE}")),
            }
        }
        Ok(o)
    }
}

// ---- native module hosts ------------------------------------------------------------------------
/// What a module host sees at load time, after the engine modules' builds.
pub struct LoadCtx<'a> {
    pub project: &'a Project,
    pub fabric: &'a mut Fabric,
    pub game: &'a mut Game,
    pub out_dir: &'a Path,
    /// `--var` values over `engine.ron` `app.vars`.
    pub vars: &'a BTreeMap<String, String>,
    /// The modules' and the project's kernels (spec 15 §2).
    pub kernels: &'a mut KernelLib,
}

/// Rust a project brings for a module of its own (D14.2): I/O, and calling its kernels at load
/// time. Algorithms are Slang kernels and jobs (spec 15).
pub trait ModuleHost {
    /// Load-time builds into the fabric (before the tuning blobs and the jobs).
    fn prepare_fabric(&mut self, _cx: &mut LoadCtx) -> Result<(), String> {
        Ok(())
    }
    /// Slang appended to the generated schema module.
    fn prelude(&self) -> String {
        String::new()
    }
    /// After the runtime and the gameplay tables exist.
    fn install(&mut self, _rt: &mut Runtime, _game: &mut Game) -> Result<(), String> {
        Ok(())
    }
    /// Before every fixed step.
    fn step(&mut self, _rt: &mut Runtime, _game: &mut Game) -> Result<(), String> {
        Ok(())
    }
}

/// Opens a project with extra native module hosts.
pub struct Builder {
    dir: PathBuf,
    opts: Options,
    hosts: Vec<Box<dyn ModuleHost>>,
}

impl Builder {
    pub fn host(mut self, h: Box<dyn ModuleHost>) -> Builder {
        self.hosts.push(h);
        self
    }
    pub fn open(self) -> Result<App, String> {
        App::open_with(&self.dir, self.opts, self.hosts)
    }
}

// ---- the app ------------------------------------------------------------------------------------
struct ViewFields {
    size: FieldRef,
    vp: [FieldRef; 4],
    cursor: FieldRef,
    hover: FieldRef,
}

struct StatFields {
    fps: FieldRef,
    sim_ms: FieldRef,
    gpu_ms: FieldRef,
    render_ms: FieldRef,
    frame: FieldRef,
    steps: FieldRef,
    dropped: FieldRef,
    phase_ms: FieldRef,
    live: [FieldRef; 4],
}

struct CameraFields {
    eye: FieldRef,
    target: FieldRef,
    up: FieldRef,
    fov_y: FieldRef,
    near: FieldRef,
}

/// Window averages behind `EngineStats` and the report line.
#[derive(Default)]
struct Window {
    steps: u32,
    frames: u32,
    sim_ms: f64,
    gpu_ms: f64,
    gpu_n: u32,
    render_ms: f64,
    phase_us: [u64; 16],
    dropped: u32,
    upload: usize,
}

pub struct App {
    pub project: Project,
    pub opts: Options,
    pub out_dir: PathBuf,
    pub rt: Runtime,
    pub game: Game,
    pub ui: Option<Ui>,
    /// The modules' and the project's kernels (spec 15 §2), for load-time and run-time builds.
    pub kernels: KernelLib,
    pub devices: Devices,
    devices_out: Option<DevicesWriter>,
    /// Slots and sources of the players last frame (join and leave messages).
    seen: [Option<u32>; 8],
    hosts: Vec<Box<dyn ModuleHost>>,
    // the renderer goes before the window it presents to
    ren: Option<Renderer>,
    window: Option<win32::Window>,
    view: Option<(Handle, ViewFields)>,
    stats: Option<(Handle, StatFields)>,
    camera: Option<(Handle, CameraFields)>,
    /// Presented frames so far.
    pub frame: u64,
    /// Total steps so far.
    pub steps: u64,
}

fn fields<const N: usize>(f: &Fabric, comp: &str, names: [&str; N]) -> Option<[FieldRef; N]> {
    let v: Vec<FieldRef> = names.iter().map(|n| f.field(&format!("{comp}.{n}"))).collect::<Option<_>>()?;
    v.try_into().ok()
}

impl App {
    /// A builder for projects with native module hosts.
    pub fn builder(dir: &Path, opts: Options) -> Builder {
        Builder { dir: dir.to_path_buf(), opts, hosts: Vec::new() }
    }

    /// Opens project `dir` (spec 14 §4): everything up to the first frame.
    pub fn open(dir: &Path, opts: Options) -> Result<App, String> {
        App::open_with(dir, opts, Vec::new())
    }

    fn open_with(dir: &Path, mut opts: Options, mut hosts: Vec<Box<dyn ModuleHost>>) -> Result<App, String> {
        let t0 = Instant::now();
        let project = se_schema::load_project(dir).map_err(|e| se_schema::report(&e))?;
        let compiled = se_schema::compile(&project).map_err(|e| se_schema::report(&e))?;
        let gameplay = project.gameplay().map_err(|e| se_schema::report(&e))?;
        let app_cfg = project.engine.app.clone();
        for (k, v) in &app_cfg.vars {
            opts.vars.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if opts.offscreen && opts.frames.is_none() {
            opts.frames = Some(app_cfg.offscreen_frames);
        }
        let name = dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "project".into());
        let out_dir = opts.out_dir.clone().unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target").join(&name));

        let mut game = Game::new(gameplay);
        if let Some(m) = opts.vars.get("map") {
            game.set_active_map(m)?;
        }
        for (path, text) in &opts.sets {
            let v: Value = se_schema::parse_str(None, text).map_err(|e| format!("--set {path}={text}: {e}"))?;
            game.override_tuning(path, v).map_err(|e| format!("--set {path}: {e}"))?;
        }
        let mut f = Fabric::create(compiled.arena, &compiled.schema).map_err(|e| format!("fabric: {e:?}"))?;
        let ko = KernelOptions { out_dir: out_dir.join("kernels"), files: project.kernel_files(), cpu_features: host_cpu_features() };
        let mut kernels = build_kernels(&f.schema(), &ko)?;

        // module load-time builds
        let mut ui = None;
        if project.has_module("ui") {
            let mut u = Ui::new(&project);
            u.prepare_fabric(&mut f, Some(&out_dir.join("atlas")))?;
            ui = Some(u);
        }
        if project.has_module("render") && !project.meshes.is_empty() {
            let meshes: Vec<_> = project.meshes.iter().map(|d| (d.name.clone(), d.def.clone())).collect();
            let outlines = ui.as_ref().map(|u| u as &dyn se_render::geometry::OutlineSource);
            for (name, id) in se_render::geometry::build_meshes(&mut f, &mut kernels, &meshes, outlines)? {
                game.name_asset(&name, id);
            }
        }
        if project.has_module("nav")
            && let Some((name, map)) = game.active_map().map(|(n, m)| (n.to_string(), m.clone()))
        {
            let (_, nav) = se_nav::build_and_install(&mut kernels, &mut f, &map)?;
            game.name_asset(&format!("nav.{name}"), nav.mesh);
        }
        for h in &mut hosts {
            h.prepare_fabric(&mut LoadCtx {
                project: &project,
                fabric: &mut f,
                game: &mut game,
                out_dir: &out_dir,
                vars: &opts.vars,
                kernels: &mut kernels,
            })?;
        }
        game.prepare_fabric(&mut f)?;

        // jobs, plan, runtime
        let mut prelude = game.prelude().to_string();
        if let Some(u) = &ui {
            prelude.push_str(&u.prelude());
        }
        for h in &hosts {
            prelude.push_str(&h.prelude());
        }
        // pipeline phases by index (EngineStats.phase_ms)
        let solve = se_host::solve_options(&project);
        prelude.push_str(
            "
// ---- GENERATED phases (spec 14 §4.1) ----
",
        );
        for (k, p) in solve.phases.iter().enumerate() {
            if p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                prelude.push_str(&format!(
                    "public static const uint PHASE_{p} = {k}u;
"
                ));
            }
        }
        let job_files = project.job_files(&opts.opts);
        let bo = BuildOptions { out_dir: out_dir.clone(), job_files, cpu_features: host_cpu_features() };
        let mut m = build_jobs_with(&f.schema(), &bo, &prelude)?;
        game.prepare_jobs(&f, &mut m);
        let rc = RuntimeConfig { threads: opts.threads, reserve: project.engine.threads.reserve as usize, pin: false };
        let mut rt = Runtime::new(f, Executor::load(m).map_err(|e| format!("{e:?}"))?, &solve, rc).map_err(|e| format!("{e:?}"))?;
        game.install(&mut rt)?;
        if let Some(u) = &mut ui {
            u.install(&mut rt, &game)?;
        }
        for h in &mut hosts {
            h.install(&mut rt, &mut game)?;
        }

        // window and renderer
        let (mut window, mut ren) = (None, None);
        if project.has_module("render") {
            if !opts.offscreen {
                window = Some(win32::Window::new(&app_cfg.title, app_cfg.size.0 as i32, app_cfg.size.1 as i32));
            }
            let target = match &window {
                Some(w) => Target::Window(w),
                None => Target::Offscreen { width: app_cfg.size.0, height: app_cfg.size.1 },
            };
            let rc = RenderConfig { validation: opts.validation, out_dir: out_dir.clone(), vsync: !opts.novsync };
            let mut r = Renderer::new(target, rt.fabric(), &rc)?;
            if let Some(px) = app_cfg.lod_px {
                r.lod_px = px;
            }
            r.load_gpu_jobs(&rt, &solve.phases, &out_dir)?;
            ren = Some(r);
        }
        if let Some(u) = &mut ui
            && !opts.no_screens
        {
            for s in &app_cfg.screens {
                u.spawn_screen(&mut rt, &game, s)?;
            }
        }
        let mut devices = if window.is_some() { Devices::new() } else { Devices::headless() };
        if let Some(r) = &ren {
            let (w, h) = r.extent();
            devices.feed(RawEvent::Resize(w, h));
        }
        let f = rt.fabric();
        let devices_out = game.global_of(f, "InputDevices").and_then(|h| DevicesWriter::new(f, h));
        let view = game.global_of(f, "Viewport").zip(
            fields(f, "Viewport", ["size", "vp0", "vp1", "vp2", "vp3", "cursor", "hover"])
                .map(|[size, a, b, c, d, cursor, hover]| ViewFields { size, vp: [a, b, c, d], cursor, hover }),
        );
        let stats = game.global_of(f, "EngineStats").zip(
            fields(
                f,
                "EngineStats",
                ["fps", "sim_ms", "gpu_ms", "render_ms", "frame", "steps", "dropped", "phase_ms", "live0", "live1", "live2", "live3"],
            )
            .map(|[fps, sim_ms, gpu_ms, render_ms, frame, steps, dropped, phase_ms, l0, l1, l2, l3]| StatFields {
                fps,
                sim_ms,
                gpu_ms,
                render_ms,
                frame,
                steps,
                dropped,
                phase_ms,
                live: [l0, l1, l2, l3],
            }),
        );
        let camera = game.global_of(f, "Camera").zip(
            fields(f, "Camera", ["eye", "target", "up", "fov_y", "near"]).map(|[eye, target, up, fov_y, near]| CameraFields {
                eye,
                target,
                up,
                fov_y,
                near,
            }),
        );
        if opts.report {
            println!(
                "{name}: opened in {:.0} ms ({} jobs, {} phases)",
                t0.elapsed().as_secs_f64() * 1e3,
                rt.executor().job_count(),
                solve.phases.len()
            );
        }
        Ok(App {
            project,
            opts,
            out_dir,
            rt,
            game,
            ui,
            kernels,
            devices,
            devices_out,
            seen: [None; 8],
            hosts,
            ren,
            window,
            view,
            stats,
            camera,
            frame: 0,
            steps: 0,
        })
    }

    /// The camera the app renders from: the `Camera` singleton (a default without one).
    pub fn camera(&self) -> Camera {
        let Some((h, c)) = &self.camera else { return Camera::look_at([0.0, 10.0, 10.0], [0.0; 3]) };
        let f = self.rt.fabric();
        let r3 = |fr| f.read::<[f32; 3]>(h.id(), fr).unwrap_or([0.0; 3]);
        Camera {
            eye: r3(c.eye),
            target: r3(c.target),
            up: r3(c.up),
            fov_y: f.read::<f32>(h.id(), c.fov_y).unwrap_or(1.047),
            near: f.read::<f32>(h.id(), c.near).unwrap_or(0.1),
        }
    }

    /// The renderer (projects with the render module).
    pub fn renderer(&mut self) -> Option<&mut Renderer> {
        self.ren.as_mut()
    }

    fn extent(&self) -> (u32, u32) {
        self.ren.as_ref().map(|r| r.extent()).unwrap_or(self.project.engine.app.size)
    }

    /// Writes `Viewport` (before the steps).
    fn write_view(&mut self) {
        let (w, h) = self.extent();
        let (vp, _) = view_projection(&self.camera(), w as f32 / h.max(1) as f32);
        if let Some((hd, v)) = &self.view {
            let id = hd.id();
            let cursor = self.devices.cursor_ndc();
            let c = self.devices.cursor;
            let hover = (c[0] >= 0 && c[1] >= 0 && (c[0] as u32) < w && (c[1] as u32) < h) as u32;
            self.rt.write(id, v.size, [w as f32, h as f32]);
            for (k, fr) in v.vp.iter().enumerate() {
                self.rt.write(id, *fr, vp[k]);
            }
            self.rt.write(id, v.cursor, cursor);
            self.rt.write(id, v.hover, hover);
        }
        if let Some(u) = &mut self.ui {
            u.set_view(&mut self.rt, w, h, &vp);
        }
    }

    /// Runs one fixed step (the devices' state, hosts, the frame; the gameplay module's jobs turn
    /// devices into players and PlayerInput).
    pub fn step(&mut self, dt: f32) -> Result<FrameStats, String> {
        if let Some(w) = &self.devices_out {
            w.write(&mut self.rt, &self.devices.state());
        }
        for h in &mut self.hosts {
            h.step(&mut self.rt, &mut self.game)?;
        }
        let st = self.rt.run_frame(dt).map_err(|e| format!("{e:?}"))?;
        self.steps += 1;
        self.report_players();
        Ok(st)
    }

    /// Prints local players joining and leaving (from the player table).
    fn report_players(&mut self) {
        let f = self.rt.fabric();
        let Some(src) = f.field("Player.source") else { return };
        for slot in 0..8 {
            let now = self.game.player(f, slot).and_then(|h| f.read::<u32>(h.id(), src));
            let local = |s: Option<u32>| s.is_some_and(|s| s != SOURCE_AI);
            match (local(self.seen[slot]), local(now)) {
                (false, true) => println!("player {} joined", slot + 1),
                (true, false) => println!("player {} left", slot + 1),
                _ => {}
            }
            self.seen[slot] = now;
        }
    }

    fn write_stats(&mut self, w: &Window, secs: f64) {
        let Some((h, s)) = &self.stats else { return };
        let id = h.id();
        let n = w.steps.max(1) as f64;
        let mut phase = [0f32; 16];
        for (k, p) in phase.iter_mut().enumerate() {
            *p = (w.phase_us[k] as f64 / n / 1e3) as f32;
        }
        self.rt.write(id, s.fps, (w.frames as f64 / secs.max(1e-9)) as f32);
        self.rt.write(id, s.sim_ms, (w.sim_ms / n) as f32);
        self.rt.write(id, s.gpu_ms, (w.gpu_ms / w.gpu_n.max(1) as f64) as f32);
        self.rt.write(id, s.render_ms, (w.render_ms / w.frames.max(1) as f64) as f32);
        self.rt.write(id, s.steps, w.steps);
        self.rt.write(id, s.dropped, w.dropped);
        self.rt.write(id, s.phase_ms, phase);
        let mut live = [0u32; 64];
        let f = self.rt.fabric();
        for (p, n) in live.iter_mut().enumerate().take(f.schema().pattern_count() as usize) {
            *n = f.pattern_live(p as u16).saturating_sub(self.rt.pool_free(p as u16) as u32);
        }
        for (k, fr) in s.live.iter().enumerate() {
            let part: [u32; 16] = live[k * 16..k * 16 + 16].try_into().unwrap();
            self.rt.write(id, *fr, part);
        }
    }

    /// The frame loop until the window closes or `--frames` is reached; writes the capture.
    pub fn run(&mut self) -> Result<(), String> {
        let app = self.project.engine.app.clone();
        let mut pace = FixedStep::new(app.fixed_hz).with_max_steps(app.max_steps);
        let dt = pace.dt();
        let mut real_t = Instant::now();
        let mut win = Window::default();
        let mut win_t = Instant::now();
        let phases = self.project.pipeline.phases.clone();
        loop {
            self.devices.begin_frame();
            if let Some(w) = &self.window {
                if !w.pump() {
                    break;
                }
                if w.take_resized()
                    && let Some(r) = &mut self.ren
                {
                    r.resize();
                }
                let devices = &mut self.devices;
                w.drain_input(|e| devices.feed(e));
                self.devices.poll_pads();
            }
            if self.opts.frames.is_some_and(|k| self.frame >= k) {
                break;
            }
            // fixed steps however fast the display presents; one per frame offscreen (deterministic)
            let n = if self.window.is_some() { pace.advance(real_t.elapsed().as_secs_f64()) } else { 1 };
            real_t = Instant::now();
            self.write_view();
            for _ in 0..n {
                let t = Instant::now();
                let st = self.step(dt)?;
                win.sim_ms += t.elapsed().as_secs_f64() * 1e3;
                win.steps += 1;
                for (k, us) in st.phase_us.iter().enumerate() {
                    win.phase_us[k] += *us as u64;
                }
                win.dropped += st.world_overflow + st.records_overflow + st.pool_exhausted;
            }
            if let Some((h, s)) = &self.stats {
                self.rt.write(h.id(), s.frame, self.frame as u32);
            }
            let cam = self.camera();
            if let Some(r) = &mut self.ren {
                if self.opts.capture.is_some() && self.opts.frames.is_some_and(|k| self.frame + 1 == k) {
                    r.capture_next();
                }
                let rep = r.render(&mut self.rt, &cam)?;
                if let Some(g) = rep.gpu {
                    win.gpu_ms += g.gpu_ms;
                    win.gpu_n += 1;
                }
                win.render_ms += rep.cpu_ms;
                win.upload += rep.upload.bytes;
            }
            self.frame += 1;
            win.frames += 1;
            let due = if self.window.is_some() { win_t.elapsed().as_secs_f32() >= 0.5 } else { self.frame.is_multiple_of(300) };
            if due {
                let secs = win_t.elapsed().as_secs_f64();
                self.write_stats(&win, secs);
                if self.opts.report {
                    self.print_report(&win, secs, &phases);
                }
                win = Window::default();
                win_t = Instant::now();
            }
        }
        if let Some(r) = &mut self.ren {
            if let Some(path) = &self.opts.capture
                && let Some(px) = r.take_capture()
            {
                let (w, h) = r.extent();
                se_render::png::write_rgba(path, w, h, &px).map_err(|e| format!("{}: {e}", path.display()))?;
                println!("captured {}", path.display());
            }
            r.wait_idle();
        }
        if self.opts.report && self.ren.is_some() {
            let (e, w) = se_render::validation_counts();
            println!("frames: {}, validation: {e} errors, {w} warnings", self.frame);
        }
        Ok(())
    }

    fn print_report(&self, w: &Window, secs: f64, phases: &[String]) {
        let n = w.steps.max(1) as f64;
        let mut ph = String::new();
        for (k, p) in phases.iter().enumerate().take(16) {
            let ms = w.phase_us[k] as f64 / n / 1e3;
            if ms >= 0.005 {
                ph.push_str(&format!(" {p} {ms:.2}"));
            }
        }
        println!(
            "frame {}: sim {:.3} ms ({}) render cpu {:.3} ms gpu {:.3} ms  {:.0} fps  dropped {}  upload {} B",
            self.frame,
            w.sim_ms / n,
            ph.trim_start(),
            w.render_ms / w.frames.max(1) as f64,
            w.gpu_ms / w.gpu_n.max(1) as f64,
            w.frames as f64 / secs.max(1e-9),
            w.dropped,
            w.upload
        );
    }
}

/// Runs project `rel` (relative to `base`, usually `env!("CARGO_MANIFEST_DIR")`) with the
/// process's command line: the `main` of an example.
pub fn main_in(base: &str, rel: &str) {
    let opts = match Options::parse(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let dir = Path::new(base).join(rel);
    let res = App::open(&dir, opts).and_then(|mut a| a.run());
    if let Err(e) = res {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
