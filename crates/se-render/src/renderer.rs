//! The M8a renderer (spec 07 §3–§6): fabric mirror upload, GPU instance cull, compute meshlet
//! cull, mesh-shader draw. The CPU work per frame is independent of the instance count except for the
//! mirror sync (changed pages only); everything per instance runs on the GPU. With the UI module's
//! components in the schema, the UI pass (spec 11 §7) builds and draws the UI's quads on the GPU
//! too; textures are bindless images at their asset ids (11 §4).
use crate::assets::{AssetTypes, TEXTURE_RGBA8_SRGB, texture_record};
use crate::gpu::{self, Buffer, Gpu, Image, Mem};
use crate::gpujobs::{self, GpuJobs};
use crate::mesh::GROUP_MESHLETS;
use crate::mirror::{Mirror, UploadStats};
use crate::{shader, win32};
use ash::vk;
use se_exec::runtime::Runtime;
use se_fabric::{Fabric, PAGE_BITS};
use std::path::PathBuf;
use std::time::Instant;

const FRAMES: usize = 2;
const DEPTH: vk::Format = vk::Format::D32_SFLOAT;
const OFFSCREEN: vk::Format = vk::Format::R8G8B8A8_SRGB;
/// Draw records are 13 words (render.slang `Draw`: one per visible meshlet group).
const DRAW_BYTES: u64 = 52;
/// Words of the indirect buffer copied back: meshlet-cull grid, stats, draw count, draws wanted.
const INDIRECT_WORDS: usize = 9;
/// Indirect words at the start of a frame: empty grids, stats and counts zeroed; after the copied
/// words come the mesh workgroup grid and the item count (render.slang `MESH_GRID`, `ITEM_COUNT`).
const INDIRECT_INIT: [u32; 13] = [0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0];
/// Byte offset of the mesh workgroup grid in the indirect buffer.
const MESH_GRID_OFFSET: u64 = 36;
/// Items are (draw, meshlet) word pairs, one per mesh workgroup (render.slang `items`).
const ITEM_BYTES: u64 = 8;
/// Workgroups per grid row: devices wrap the X count at 2^16 whatever they report (render.slang `GRID_ROW`).
const GRID_ROW: u32 = 65535;
const PROBE_WORDS: usize = 16;
/// Storage-buffer bindings of set 0: the scene's (render.slang 0..5), the UI pass's (ui.slang
/// 6..9), procedural shapes (proc.slang 10..12), GPU-resident columns (13: this frame's copy,
/// 15: the last frame's) and GPU job parameter blocks (14, spec 12).
const BINDINGS: u32 = 16;
/// Bindless textures (set 1): texture asset ids below this are sampled.
pub const MAX_TEXTURES: u32 = 256;
/// UI elements sorted per frame (ui.slang `MAX_ELEMS`): gathered and sorted halves of `ui_elems`.
const UI_MAX_ELEMS: u64 = 16384;
/// ui.slang `SORT_CHUNK`, `MERGE_LEVELS`.
const UI_SORT_CHUNK: u64 = 2048;
const UI_MERGE_LEVELS: u32 = 3;
const UI_QUAD_BYTES: u64 = 128;
/// ui.slang `ui_args`: counts, indirect draw, emit grid.
const UI_ARGS: [u32; 10] = [0; 10];
const UI_ARG_DRAW: u64 = 8;
const UI_ARG_GRID: u64 = 24;
/// The UI module's mirrored components (spec 11 §6.1).
const UI_COMPONENTS: [&str; 5] = ["UiLayout", "UiStyle", "UiText", "UiIcon", "UiImage"];
/// Id pages with UI elements the gather pass walks (after `UiView` in its buffer).
const UI_MAX_PAGES: usize = 256;
/// proc.slang `proc_args`: mesh grid, items, items wanted, triangles (zeroed per frame).
const PROC_ARGS: [u32; 8] = [0; 8];
/// Pages of Procedural instances the cull walks (after `ProcView`).
const PROC_MAX_PAGES: usize = 4096;
/// Stats words: the scene's, the UI pass's (2), the procedural pass's (2).
const STATS_WORDS: usize = INDIRECT_WORDS + 4;

pub struct RenderConfig {
    /// Khronos validation layer (if installed).
    pub validation: bool,
    /// Where `schema.slang` and the SPIR-V go.
    pub out_dir: PathBuf,
    /// FIFO when true; MAILBOX (or IMMEDIATE) otherwise.
    pub vsync: bool,
}

pub enum Target<'a> {
    Window(&'a win32::Window),
    Offscreen { width: u32, height: u32 },
}

/// Right-handed camera; reverse-Z with an infinite far plane.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub eye: [f32; 3],
    pub target: [f32; 3],
    pub up: [f32; 3],
    /// Vertical field of view in radians.
    pub fov_y: f32,
    pub near: f32,
}

impl Camera {
    pub fn look_at(eye: [f32; 3], target: [f32; 3]) -> Camera {
        Camera { eye, target, up: [0.0, 1.0, 0.0], fov_y: 60f32.to_radians(), near: 0.1 }
    }
}

/// Which GPU culling stages run (they never change the image, only the work).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Culling {
    pub instance_frustum: bool,
    pub meshlet_frustum: bool,
    pub meshlet_cone: bool,
}

/// Counters of one GPU frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuStats {
    /// Draws: visible meshlet groups of the instances the cull passed (one per small mesh).
    pub dispatched: u32,
    /// Draws the meshlet cull processed (equals `dispatched`; only with `Renderer::stats`).
    pub visible: u32,
    pub meshlets_in: u32,
    pub meshlets_drawn: u32,
    pub triangles: u32,
    /// UI elements drawn and the quads they asked for (the UI pass, spec 11 §7).
    pub ui_elements: u32,
    pub ui_quads: u32,
    /// Procedural shapes (spec 12 §4): tiles generated, triangles (only with `Renderer::stats`).
    pub proc_tiles: u32,
    pub proc_triangles: u32,
    /// GPU time of the frame's command buffer.
    pub gpu_ms: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameReport {
    pub frame: u64,
    pub upload: UploadStats,
    /// CPU time of `render` (mirror sync, recording, submit, present), excluding waits.
    pub cpu_ms: f64,
    pub upload_ms: f64,
    /// Time `render` waited for the frame slot's fence and the swapchain image.
    pub wait_ms: f64,
    /// Stats of the frame that last used this slot (two frames ago), if any.
    pub gpu: Option<GpuStats>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct View {
    vp: [[f32; 4]; 4],
    planes: [[f32; 4]; 5],
    camera: [f32; 4],
    light: [f32; 4],
    id_end: u32,
    shift: u32,
    transform_l1: u32,
    renderable_l1: u32,
    mesh_count: u32,
    flags: u32,
    draw_capacity: u32,
    cull_row: u32,
    lod_scale: f32,
    lod_px: f32,
    // index blocks of the mesh asset types (render.slang `View`)
    mesh_ix: u32,
    vertex_ix: u32,
    meshlet_ix: u32,
    meshlet_vertex_ix: u32,
    meshlet_triangle_ix: u32,
    group_ix: u32,
    material_ix: u32,
    item_capacity: u32,
}

/// ui.slang `UiView`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UiView {
    screen: [f32; 2],
    id_end: u32,
    shift: u32,
    layout_l1: u32,
    style_l1: u32,
    text_l1: u32,
    icon_l1: u32,
    image_l1: u32,
    atlas_ix: u32,
    glyph_ix: u32,
    kerning_ix: u32,
    /// Id pages listed after the view (the pages holding UiLayout).
    page_count: u32,
    max_quads: u32,
    atlas_count: u32,
    layout_col: u32,
    layout_words: u32,
    pad: [u32; 3],
}

/// proc.slang `ProcView` (the page list follows it).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcView {
    vp: [[f32; 4]; 4],
    planes: [[f32; 4]; 5],
    camera: [f32; 4],
    light: [f32; 4],
    shift: u32,
    transform_l1: u32,
    renderable_l1: u32,
    proc_l1: u32,
    proc_col: u32,
    proc_words: u32,
    page_count: u32,
    item_capacity: u32,
    lod_scale: f32,
    lod_px: f32,
    flags: u32,
    pad: u32,
}

/// The procedural pass (spec 12 §4).
struct ProcPass {
    cull: vk::Pipeline,
    finalize: vk::Pipeline,
    draw: vk::Pipeline,
    comp: u32,
}

/// The UI pass's pipelines and the component ids it reads.
struct UiPass {
    gather: vk::Pipeline,
    local_sort: vk::Pipeline,
    merge: vk::Pipeline,
    scan: vk::Pipeline,
    emit: vk::Pipeline,
    draw: vk::Pipeline,
    /// UiLayout, UiStyle, UiText, UiIcon, UiImage (u32::MAX: not in the schema).
    comps: [u32; 5],
}

/// One instance as the GPU reads it from the mirror (`Renderer::probe`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Probe {
    pub transform: Option<([f32; 3], [f32; 4], [f32; 3])>,
    pub renderable: Option<(u32, [f32; 4])>,
}

struct FrameRes {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    image_ready: vk::Semaphore,
    set: vk::DescriptorSet,
    mirror: Buffer,
    view: Buffer,
    draws: Buffer,
    items: Buffer,
    indirect: Buffer,
    stats: Buffer,
    queries: vk::QueryPool,
    ui_view: Buffer,
    ui_elems: Buffer,
    ui_quads: Buffer,
    ui_args: Buffer,
    /// Quads the UI pass wanted in this slot's last frame (grows `ui_quads`).
    ui_wanted: u32,
    /// Procedural shapes (spec 12 §4): view and page list, (instance, tile) items, counts.
    proc_view: Buffer,
    proc_items: Buffer,
    proc_args: Buffer,
    /// GPU job parameter blocks (spec 12 §3).
    job_params: Buffer,
    /// Procedural tiles the last frame in this slot wanted (grows `proc_items`).
    proc_wanted: u32,
    used: bool,
    captured: bool,
    /// Draws the cull wanted in this slot's last frame (grows `draws`).
    wanted: u32,
}

struct Swapchain {
    handle: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    render_done: Vec<vk::Semaphore>,
}

pub struct Renderer {
    gpu: Gpu,
    swapchain: Option<Swapchain>,
    present_mode: vk::PresentModeKHR,
    offscreen: Option<Image>,
    depth: Image,
    extent: vk::Extent2D,
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    desc_pool: vk::DescriptorPool,
    cull: vk::Pipeline,
    finalize: vk::Pipeline,
    meshlet_cull: vk::Pipeline,
    finalize_items: vk::Pipeline,
    probe_pipe: vk::Pipeline,
    draw: vk::Pipeline,
    ui: Option<UiPass>,
    proc: Option<ProcPass>,
    /// GPU jobs (spec 12 §3) and the GPU-resident columns they write (`gcol_ids` ids each), one
    /// copy per frame slot: a frame's jobs read the last frame's copy and write their own, so no
    /// frame waits for the previous one's readers.
    gjobs: Option<GpuJobs>,
    gcol: [Buffer; FRAMES],
    gcol_ids: u32,
    started: Instant,
    last_frame: Instant,
    tex_layout: vk::DescriptorSetLayout,
    tex_pool: vk::DescriptorPool,
    tex_set: vk::DescriptorSet,
    sampler: vk::Sampler,
    /// GPU images of the texture assets, by id.
    textures: Vec<Option<Image>>,
    /// Stream epochs of the texture types at the last upload.
    tex_epoch: Option<(u32, u32)>,
    assets: AssetTypes,
    probe: Buffer,
    capture: Buffer,
    frames: Vec<FrameRes>,
    mirror: Mirror,
    /// Mirrored components and watched asset types (the mirror is rebuilt with GPU jobs).
    mirror_comps: Vec<u32>,
    mirror_assets: Vec<u32>,
    gjob_pipes: Vec<vk::Pipeline>,
    transform: u32,
    renderable: u32,
    /// Mesh workgroups one indirect draw can launch: the cap on (draw, meshlet) items per frame.
    max_items: u32,
    pub culling: Culling,
    /// Projected radius (pixels) below which the next coarser level is drawn; halves per
    /// level. 0 disables LOD.
    pub lod_px: f32,
    /// Count culled draws, meshlets and triangles on the GPU (`GpuStats`): contended atomics per
    /// workgroup. The draw count (`dispatched`) and GPU time are always measured.
    pub stats: bool,
    frame: u64,
    need_recreate: bool,
}

fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}

impl Renderer {
    /// Creates the device and compiles the scene shaders against `fabric`'s schema. The schema
    /// must have `Transform { pos, rot, scale }`, `Renderable { mesh, color }` (spec 07 §6.1) and
    /// the render module's mesh assets: `Renderable.mesh` is a `Mesh` asset id (`store_meshes`,
    /// `se_import`). Meshes stored later are drawn too.
    pub fn new(target: Target, fabric: &Fabric, cfg: &RenderConfig) -> Result<Renderer, String> {
        let s = fabric.schema();
        let comp = |n: &str| s.find_component(n).ok_or(format!("render needs component \"{n}\""));
        let (transform, renderable) = (comp("Transform")?, comp("Renderable")?);
        let t0 = Instant::now();
        let spirv = shader::compile_scene(&s, &cfg.out_dir)?;
        // the UI pass when the schema has the UI module (its layout component)
        let ui_comps = UI_COMPONENTS.map(|n| s.find_component(n).unwrap_or(u32::MAX));
        let ui_spirv = if ui_comps[0] != u32::MAX { Some(shader::compile_ui(&cfg.out_dir)?) } else { None };
        // procedural shapes when the schema has Procedural (spec 12 §4)
        let proc_comp = s.find_component("Procedural");
        let proc_spirv = if proc_comp.is_some() { Some(shader::compile_proc(&cfg.out_dir)?) } else { None };
        let compile_ms = t0.elapsed().as_secs_f64() * 1e3;
        let window = match target {
            Target::Window(w) => Some(w),
            Target::Offscreen { .. } => None,
        };
        let gpu = Gpu::new(window, cfg.validation)?;
        let d = &gpu.device;
        let mut mesh_props = vk::PhysicalDeviceMeshShaderPropertiesEXT::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut mesh_props);
        unsafe { gpu.instance.get_physical_device_properties2(gpu.pdev, &mut props2) };
        // mesh grid rows of GRID_ROW workgroups, one per item
        let max_items = mesh_props.max_mesh_work_group_total_count.min(mesh_props.max_mesh_work_group_count[1].saturating_mul(GRID_ROW));

        // meshes and materials are fabric assets (spec 07 §7): read from the mirror every frame
        let assets = AssetTypes::of(fabric)?;
        let ssbo = vk::BufferUsageFlags::STORAGE_BUFFER;

        // ---- pipelines -------------------------------------------------------------------------------
        let stages =
            vk::ShaderStageFlags::COMPUTE | vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT;
        let bindings: Vec<_> = (0..BINDINGS)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(stages)
            })
            .collect();
        let (set_layout, tex_layout, layout, desc_pool, sets, module) = unsafe {
            let set_layout = d
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                .map_err(|e| format!("{e:?}"))?;
            // set 1: bindless textures, written when texture assets appear (partially bound)
            let tex_binding = [vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(MAX_TEXTURES)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT | vk::ShaderStageFlags::COMPUTE)];
            let flags = [vk::DescriptorBindingFlags::PARTIALLY_BOUND];
            let mut flags_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&flags);
            let tex_layout = d
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&tex_binding).push_next(&mut flags_info),
                    None,
                )
                .map_err(|e| format!("{e:?}"))?;
            let layouts = [set_layout, tex_layout];
            // a GPU job's parameter block offset (spec 12 §3)
            let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::COMPUTE).offset(0).size(4)];
            let layout = d
                .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts).push_constant_ranges(&push), None)
                .map_err(|e| format!("{e:?}"))?;
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: BINDINGS * FRAMES as u32 }];
            let desc_pool = d
                .create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(FRAMES as u32).pool_sizes(&sizes), None)
                .map_err(|e| format!("{e:?}"))?;
            let ls = [set_layout; FRAMES];
            let sets = d
                .allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(desc_pool).set_layouts(&ls))
                .map_err(|e| format!("{e:?}"))?;
            let module = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&spirv), None).map_err(|e| format!("{e:?}"))?;
            (set_layout, tex_layout, layout, desc_pool, sets, module)
        };
        let (tex_pool, tex_set, sampler) = unsafe {
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: MAX_TEXTURES }];
            let pool = d
                .create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None)
                .map_err(|e| format!("{e:?}"))?;
            let ls = [tex_layout];
            let set = d
                .allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&ls))
                .map_err(|e| format!("{e:?}"))?[0];
            let sampler = d
                .create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .max_lod(0.0),
                    None,
                )
                .map_err(|e| format!("{e:?}"))?;
            (pool, set, sampler)
        };
        let compute_in = |module: vk::ShaderModule, name: &std::ffi::CStr| -> Result<vk::Pipeline, String> {
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(name);
            unsafe {
                d.create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)],
                    None,
                )
                .map(|p| p[0])
                .map_err(|(_, e)| format!("compute pipeline: {e:?}"))
            }
        };
        let compute = |name: &std::ffi::CStr| compute_in(module, name);
        let cull = compute(c"cullMain")?;
        let finalize = compute(c"finalizeMain")?;
        let meshlet_cull = compute(c"meshletCullMain")?;
        let finalize_items = compute(c"finalizeItemsMain")?;
        let probe_pipe = compute(c"probeMain")?;

        // ---- target ------------------------------------------------------------------------------
        let present_mode = if cfg.vsync { vk::PresentModeKHR::FIFO } else { vk::PresentModeKHR::MAILBOX };
        let (swapchain, offscreen, color_format, extent) = match target {
            Target::Window(w) => {
                let sc = create_swapchain(&gpu, w.client_size(), present_mode, vk::SwapchainKHR::null())?;
                let (f, e) = (sc.format, sc.extent);
                (Some(sc), None, f, e)
            }
            Target::Offscreen { width, height } => {
                let e = vk::Extent2D { width, height };
                let img = gpu.image(
                    e,
                    OFFSCREEN,
                    vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                    vk::ImageAspectFlags::COLOR,
                )?;
                (None, Some(img), OFFSCREEN, e)
            }
        };
        let draw = create_draw_pipeline(d, module, layout, color_format, c"meshMain", c"fragMain")?;
        unsafe { d.destroy_shader_module(module, None) };
        let ui = match ui_spirv {
            Some(code) => {
                let module_of = |code: &[u32]| unsafe {
                    d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(code), None).map_err(|e| format!("{e:?}"))
                };
                // each compute entry from its own module (only its own groupshared arrays)
                let mut cs = Vec::new();
                for (spv, name) in code.compute.iter().zip(shader::UI_COMPUTE) {
                    let m = module_of(spv)?;
                    let entry = std::ffi::CString::new(name).unwrap();
                    let p = compute_in(m, &entry);
                    unsafe { d.destroy_shader_module(m, None) };
                    cs.push(p?);
                }
                let m = module_of(&code.module)?;
                let draw = create_ui_pipeline(d, m, layout, color_format);
                unsafe { d.destroy_shader_module(m, None) };
                let pass =
                    UiPass { gather: cs[0], local_sort: cs[1], merge: cs[2], scan: cs[3], emit: cs[4], draw: draw?, comps: ui_comps };
                Some(pass)
            }
            None => None,
        };
        let proc = match (proc_spirv, proc_comp) {
            (Some(code), Some(comp)) => {
                let m = unsafe {
                    d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(|e| format!("{e:?}"))?
                };
                let pass = ProcPass {
                    cull: compute_in(m, c"procCullMain")?,
                    finalize: compute_in(m, c"procFinalizeMain")?,
                    draw: create_draw_pipeline(d, m, layout, color_format, c"procMeshMain", c"procFragMain")?,
                    comp,
                };
                unsafe { d.destroy_shader_module(m, None) };
                Some(pass)
            }
            _ => None,
        };
        let depth = gpu.image(extent, DEPTH, vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT, vk::ImageAspectFlags::DEPTH)?;

        // ---- frames ------------------------------------------------------------------------------
        let cmds = unsafe {
            d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(gpu.pool).command_buffer_count(FRAMES as u32))
                .map_err(|e| format!("{e:?}"))?
        };
        let mut frames = Vec::new();
        for (k, &cmd) in cmds.iter().enumerate() {
            let f = unsafe {
                FrameRes {
                    cmd,
                    fence: d.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None).unwrap(),
                    image_ready: d.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap(),
                    set: sets[k],
                    mirror: gpu.buffer(1 << 20, ssbo, Mem::Upload)?,
                    view: gpu.buffer(std::mem::size_of::<View>() as u64, ssbo, Mem::Upload)?,
                    draws: gpu.buffer(DRAW_BYTES * 1024, ssbo, Mem::Device)?,
                    items: gpu.buffer(ITEM_BYTES * 1024 * GROUP_MESHLETS as u64, ssbo, Mem::Device)?,
                    indirect: gpu.buffer(
                        std::mem::size_of_val(&INDIRECT_INIT) as u64,
                        ssbo | vk::BufferUsageFlags::INDIRECT_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                        Mem::Device,
                    )?,
                    stats: gpu.buffer(4 * STATS_WORDS as u64, vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback)?,
                    queries: d
                        .create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(2), None)
                        .map_err(|e| format!("{e:?}"))?,
                    ui_view: gpu.buffer((std::mem::size_of::<UiView>() + 4 * UI_MAX_PAGES) as u64, ssbo, Mem::Upload)?,
                    ui_elems: gpu.buffer(3 * UI_MAX_ELEMS * 16, ssbo, Mem::Device)?,
                    ui_quads: gpu.buffer(UI_QUAD_BYTES * 1024, ssbo, Mem::Device)?,
                    ui_args: gpu.buffer(
                        std::mem::size_of_val(&UI_ARGS) as u64,
                        ssbo | vk::BufferUsageFlags::INDIRECT_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                        Mem::Device,
                    )?,
                    ui_wanted: 0,
                    proc_view: gpu.buffer((std::mem::size_of::<ProcView>() + 4 * PROC_MAX_PAGES) as u64, ssbo, Mem::Upload)?,
                    proc_items: gpu.buffer(8 * 1024, ssbo, Mem::Device)?,
                    proc_args: gpu.buffer(
                        64,
                        ssbo | vk::BufferUsageFlags::INDIRECT_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                        Mem::Device,
                    )?,
                    job_params: gpu.buffer(4096, ssbo, Mem::Upload)?,
                    proc_wanted: 0,
                    used: false,
                    captured: false,
                    wanted: 0,
                }
            };
            frames.push(f);
        }
        let probe = gpu.buffer(64, ssbo | vk::BufferUsageFlags::TRANSFER_SRC, Mem::Readback)?;
        let gcol_usage = ssbo | vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let gcol = [gpu.buffer(64, gcol_usage, Mem::Device)?, gpu.buffer(64, gcol_usage, Mem::Device)?];
        let capture = gpu.buffer(extent.width as u64 * extent.height as u64 * 4, vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback)?;
        let mut mirrored = vec![transform, renderable];
        mirrored.extend(ui_comps.iter().copied().filter(|&c| c != u32::MAX));
        mirrored.extend(proc_comp);
        let mirror_comps = mirrored.clone();
        let mut mirror = Mirror::new(fabric, &mirrored, FRAMES);
        // asset blobs the GPU reads from the mirror: rewrites reach it next frame (textures are
        // images, uploaded on their own)
        let watched: Vec<u32> =
            (0..s.component_count()).filter(|&c| s.is_asset(c) && c != assets.texture && c != assets.texture_pixels).collect();
        mirror.watch_assets(&watched);
        let mirror_assets = watched;
        let r = Renderer {
            gpu,
            swapchain,
            present_mode,
            offscreen,
            depth,
            extent,
            set_layout,
            layout,
            desc_pool,
            cull,
            finalize,
            meshlet_cull,
            finalize_items,
            probe_pipe,
            draw,
            ui,
            proc,
            gjobs: None,
            gcol,
            gcol_ids: 0,
            started: Instant::now(),
            last_frame: Instant::now(),
            tex_layout,
            tex_pool,
            tex_set,
            sampler,
            textures: Vec::new(),
            tex_epoch: None,
            assets,
            probe,
            capture,
            frames,
            mirror,
            mirror_comps,
            mirror_assets,
            gjob_pipes: Vec::new(),
            transform,
            renderable,
            max_items,
            culling: Culling { instance_frustum: true, meshlet_frustum: true, meshlet_cone: true },
            lod_px: 48.0,
            stats: false,
            frame: 0,
            need_recreate: false,
        };
        for k in 0..FRAMES {
            r.write_set(k);
        }
        eprintln!(
            "se-render: {} (validation {}), mirror memory {}, scene shader {compile_ms:.0} ms, meshlets <= {} per frame",
            r.gpu.name,
            if r.gpu.validation { "on" } else { "off" },
            if r.frames[0].mirror.device_local {
                "device-local (resizable BAR)"
            } else {
                "host (no resizable BAR: the GPU reads over the bus)"
            },
            r.max_items
        );
        Ok(r)
    }

    pub fn device_name(&self) -> &str {
        &self.gpu.name
    }
    pub fn extent(&self) -> (u32, u32) {
        (self.extent.width, self.extent.height)
    }

    fn write_set(&self, k: usize) {
        let f = &self.frames[k];
        let bufs = [
            &f.mirror,
            &f.view,
            &f.draws,
            &f.indirect,
            &self.probe,
            &f.items,
            &f.ui_view,
            &f.ui_elems,
            &f.ui_quads,
            &f.ui_args,
            &f.proc_view,
            &f.proc_items,
            &f.proc_args,
            &self.gcol[k],
            &f.job_params,
            &self.gcol[(k + 1) % FRAMES],
        ];
        let infos: Vec<[vk::DescriptorBufferInfo; 1]> =
            bufs.iter().map(|b| [vk::DescriptorBufferInfo { buffer: b.buffer, offset: 0, range: vk::WHOLE_SIZE }]).collect();
        let writes: Vec<_> = infos
            .iter()
            .enumerate()
            .map(|(i, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(f.set)
                    .dst_binding(i as u32)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(info)
            })
            .collect();
        unsafe { self.gpu.device.update_descriptor_sets(&writes, &[]) };
    }

    /// Waits for frame slot `k`, reads its stats and grows its buffers for `f`.
    fn acquire_slot(&mut self, k: usize, f: &Fabric) -> Result<Option<GpuStats>, String> {
        let d = &self.gpu.device;
        unsafe { d.wait_for_fences(&[self.frames[k].fence], true, u64::MAX).map_err(|e| format!("{e:?}"))? };
        let fr = &mut self.frames[k];
        let stats = if fr.used {
            let w = unsafe { std::slice::from_raw_parts(fr.stats.ptr as *const u32, STATS_WORDS) };
            fr.wanted = w[8];
            fr.ui_wanted = w[INDIRECT_WORDS + 1];
            fr.proc_wanted = w[INDIRECT_WORDS + 2];
            let mut ts = [0u64; 2];
            let gpu_ms = match unsafe { d.get_query_pool_results(fr.queries, 0, &mut ts, vk::QueryResultFlags::TYPE_64) } {
                Ok(()) => ts[1].wrapping_sub(ts[0]) as f64 * self.gpu.timestamp_period as f64 * 1e-6,
                Err(_) => 0.0,
            };
            Some(GpuStats {
                dispatched: w[7],
                visible: w[3],
                meshlets_in: w[4],
                meshlets_drawn: w[5],
                triangles: w[6],
                ui_elements: w[INDIRECT_WORDS].min(UI_MAX_ELEMS as u32),
                ui_quads: w[INDIRECT_WORDS + 1],
                proc_tiles: w[INDIRECT_WORDS + 2],
                proc_triangles: w[INDIRECT_WORDS + 3],
                gpu_ms,
            })
        } else {
            None
        };
        let need = Mirror::required_bytes(f) as u64;
        let ids = (f.id_page_end() as u64) << PAGE_BITS;
        let mut changed = false;
        if fr.mirror.size < need {
            let size = need.next_power_of_two().max(64 << 20);
            self.gpu.destroy_buffer(&fr.mirror);
            fr.mirror = self.gpu.buffer(size, vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Upload)?;
            changed = true;
        }
        // a draw per visible meshlet group: at least one per id, more when the cull wanted more
        // (the frame that overflowed drops draws; the next has room)
        let want = ids.max(fr.wanted as u64 + fr.wanted as u64 / 2).max(1024) * DRAW_BYTES;
        if fr.draws.size < want {
            self.gpu.destroy_buffer(&fr.draws);
            fr.draws = self.gpu.buffer(want.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        // up to GROUP_MESHLETS items per draw, capped at one mesh dispatch
        let items = (fr.draws.size / DRAW_BYTES * GROUP_MESHLETS as u64).min(self.max_items as u64) * ITEM_BYTES;
        if fr.items.size < items {
            self.gpu.destroy_buffer(&fr.items);
            fr.items = self.gpu.buffer(items.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        // UI quads: what the last frame in this slot wanted (it dropped the rest), with headroom
        let quads = (fr.ui_wanted as u64 + fr.ui_wanted as u64 / 2).max(1024) * UI_QUAD_BYTES;
        if fr.ui_quads.size < quads {
            self.gpu.destroy_buffer(&fr.ui_quads);
            fr.ui_quads = self.gpu.buffer(quads.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        // procedural tiles: what the last frame wanted, with headroom, at most one mesh dispatch
        let tiles = ((fr.proc_wanted as u64 + fr.proc_wanted as u64 / 2).max(1024)).min(self.max_items as u64) * 8;
        if fr.proc_items.size < tiles {
            self.gpu.destroy_buffer(&fr.proc_items);
            fr.proc_items = self.gpu.buffer(tiles.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        if changed {
            self.mirror.invalidate_copy(k);
            self.write_set(k);
        }
        Ok(stats)
    }

    /// Loads the module's GPU jobs (spec 12 §3): compiles them, mirrors what they read and keeps
    /// columns for the components they write. `phases` orders them (the project's pipeline).
    pub fn load_gpu_jobs(&mut self, rt: &Runtime, phases: &[String], out_dir: &std::path::Path) -> Result<(), String> {
        let set = rt.executor().gpu_jobs().clone();
        if set.is_empty() {
            return Ok(());
        }
        let f = rt.fabric();
        let code = gpujobs::compile(&set, out_dir)?;
        let jobs = GpuJobs::new(&set, f, phases);
        let d = &self.gpu.device;
        let module =
            unsafe { d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None).map_err(|e| format!("{e:?}"))? };
        let mut pipes = Vec::new();
        for j in &set.jobs {
            let name = std::ffi::CString::new(j.entry.clone()).unwrap();
            let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(&name);
            let p = unsafe {
                d.create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default().stage(stage).layout(self.layout)],
                    None,
                )
                .map(|p| p[0])
                .map_err(|(_, e)| format!("GPU job {}: {e:?}", j.name))?
            };
            pipes.push(p);
        }
        unsafe { d.destroy_shader_module(module, None) };
        // mirror what GPU jobs read and the structure of what they write
        let mut comps = self.mirror_comps.clone();
        comps.extend(set.mirrored.iter().chain(&set.resident).copied().filter(|c| !self.mirror_comps.contains(c)));
        let watched = std::mem::take(&mut self.mirror_assets);
        self.mirror = Mirror::new(f, &comps, FRAMES);
        self.mirror.watch_assets(&watched);
        self.mirror_assets = watched;
        self.mirror_comps = comps;
        self.gjob_pipes = pipes;
        self.gjobs = Some(jobs);
        self.gcol_ids = 0;
        self.ensure_gcol(f)?;
        Ok(())
    }

    /// Sets a uniform of a GPU job (`name` as the job's parameter) from its 32-bit words.
    pub fn set_gpu_uniform(&mut self, job: &str, name: &str, words: &[u32]) -> Result<(), String> {
        let g = self.gjobs.as_mut().ok_or("no GPU jobs loaded")?;
        let ji = g.set.jobs.iter().position(|j| j.name == job).ok_or_else(|| format!("no GPU job \"{job}\""))?;
        let mut at = 0usize;
        for u in &g.set.jobs[ji].uniforms {
            if u.name == name {
                if words.len() != u.words as usize {
                    return Err(format!("GPU job {job}: uniform {name} is {} words", u.words));
                }
                g.uniforms[ji][at..at + words.len()].copy_from_slice(words);
                return Ok(());
            }
            at += u.words as usize;
        }
        Err(format!("GPU job {job} has no uniform {name}"))
    }

    /// Grows the GPU-resident columns to the fabric's id range, keeping their values.
    fn ensure_gcol(&mut self, f: &Fabric) -> Result<(), String> {
        let Some(g) = &self.gjobs else { return Ok(()) };
        let ids = f.id_page_end() << PAGE_BITS;
        if ids <= self.gcol_ids && self.gcol[0].size >= 4 * g.col_words(self.gcol_ids) {
            return Ok(());
        }
        let cap = ids.max(1024).next_power_of_two();
        self.wait_idle();
        let ssbo = vk::BufferUsageFlags::STORAGE_BUFFER;
        let old_ids = self.gcol_ids;
        for slot in 0..FRAMES {
            let new = self.gpu.buffer(
                (4 * g.col_words(cap)).max(64),
                ssbo | vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST,
                Mem::Device,
            )?;
            let (old, d) = (&self.gcol[slot], &self.gpu.device);
            let copies: Vec<vk::BufferCopy> = g
                .cols
                .iter()
                .filter(|_| old_ids > 0)
                .map(|c| vk::BufferCopy {
                    src_offset: 4 * g.col_base(c.comp, old_ids).unwrap() as u64,
                    dst_offset: 4 * g.col_base(c.comp, cap).unwrap() as u64,
                    size: 4 * c.words as u64 * old_ids as u64,
                })
                .collect();
            self.gpu.one_shot(|cmd| unsafe {
                d.cmd_fill_buffer(cmd, new.buffer, 0, vk::WHOLE_SIZE, 0);
                gpu::memory_barrier(
                    d,
                    cmd,
                    (vk::PipelineStageFlags2::CLEAR, vk::AccessFlags2::TRANSFER_WRITE),
                    (vk::PipelineStageFlags2::COPY, vk::AccessFlags2::TRANSFER_WRITE),
                );
                if !copies.is_empty() {
                    d.cmd_copy_buffer(cmd, old.buffer, new.buffer, &copies);
                }
            })?;
            self.gpu.destroy_buffer(&self.gcol[slot]);
            self.gcol[slot] = new;
        }
        self.gcol_ids = cap;
        for k in 0..FRAMES {
            self.write_set(k);
        }
        Ok(())
    }

    /// The value of GPU-resident component `comp` (written by GPU jobs) of instance `id`, copied
    /// back after the GPU finished every submitted frame: for tests and tools (spec 12 §2).
    pub fn read_gpu(&mut self, rt: &Runtime, comp: u32, id: u32) -> Option<Vec<u8>> {
        let g = self.gjobs.as_ref()?;
        let f = rt.fabric();
        if id >= self.gcol_ids || !f.has(id, comp) {
            return None;
        }
        let stride = f.schema().c_stride(comp) as u64;
        let words = g.cols.iter().find(|c| c.comp == comp)?.words as u64;
        let src = 4 * (g.col_base(comp, self.gcol_ids)? as u64 + id as u64 * words);
        self.wait_idle();
        let rb = self.gpu.buffer(stride.max(16), vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback).ok()?;
        // the copy of the last rendered frame
        let last = (self.frame + FRAMES as u64 - 1) as usize % FRAMES;
        let (d, gcol) = (&self.gpu.device, self.gcol[last].buffer);
        self.gpu
            .one_shot(|cmd| unsafe {
                d.cmd_copy_buffer(cmd, gcol, rb.buffer, &[vk::BufferCopy { src_offset: src, dst_offset: 0, size: stride }]);
                gpu::memory_barrier(
                    d,
                    cmd,
                    (vk::PipelineStageFlags2::COPY, vk::AccessFlags2::TRANSFER_WRITE),
                    (vk::PipelineStageFlags2::HOST, vk::AccessFlags2::HOST_READ),
                );
            })
            .ok()?;
        let out = unsafe { std::slice::from_raw_parts(rb.ptr, stride as usize) }.to_vec();
        self.gpu.destroy_buffer(&rb);
        Some(out)
    }

    /// Writes this frame's GPU job parameter blocks (growing their buffer).
    fn write_job_blocks(&mut self, f: &Fabric, k: usize, cam: &Camera) -> Result<(), String> {
        if self.gjobs.is_none() {
            return Ok(());
        }
        self.ensure_gcol(f)?;
        let need = 4 * self.gjobs.as_ref().unwrap().block_words(f) as u64;
        if self.frames[k].job_params.size < need {
            self.wait_idle();
            self.gpu.destroy_buffer(&self.frames[k].job_params);
            self.frames[k].job_params = self.gpu.buffer(need.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Upload)?;
            self.write_set(k);
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        let (vp, _) = view_projection(cam, self.extent.width as f32 / self.extent.height.max(1) as f32);
        let mut view = [0u32; 24];
        view[..5].copy_from_slice(&[
            (self.extent.width as f32).to_bits(),
            (self.extent.height as f32).to_bits(),
            now.duration_since(self.started).as_secs_f32().to_bits(),
            dt.to_bits(),
            self.frame as u32,
        ]);
        for (r, row) in vp.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                view[8 + 4 * r + c] = v.to_bits();
            }
        }
        let fr = &self.frames[k];
        let (ptr, cap) = (fr.job_params.ptr as *mut u32, (fr.job_params.size / 4) as usize);
        let ids = self.gcol_ids;
        unsafe { self.gjobs.as_mut().unwrap().write_blocks(f, ptr, cap, ids, view) };
        Ok(())
    }

    /// Uploads the texture assets again when their blobs changed (bindless at their ids). Waits
    /// for the GPU: textures change at load time and on rare host edits.
    fn sync_textures(&mut self, f: &Fabric) -> Result<(), String> {
        let (tt, tp) = (self.assets.texture, self.assets.texture_pixels);
        let epoch = (f.stream_epoch(tt), f.stream_epoch(tp));
        if self.tex_epoch == Some(epoch) {
            return Ok(());
        }
        self.wait_idle();
        let n = f.asset_count(tt).min(MAX_TEXTURES);
        self.textures.resize_with(self.textures.len().max(n as usize), || None);
        for id in 0..n {
            let Some(rec) = texture_record(f, id) else { continue };
            let Some(px) = f.asset(tp, rec.pixels) else { continue };
            if px.len() != rec.width as usize * rec.height as usize * 4 || rec.width == 0 || rec.height == 0 {
                continue;
            }
            let format = if rec.format == TEXTURE_RGBA8_SRGB { vk::Format::R8G8B8A8_SRGB } else { vk::Format::R8G8B8A8_UNORM };
            let extent = vk::Extent2D { width: rec.width, height: rec.height };
            let slot = &mut self.textures[id as usize];
            match slot {
                Some(img) if img.extent == extent && img.format == format => self.gpu.upload_image(img, px)?,
                _ => {
                    if let Some(old) = slot.take() {
                        self.gpu.destroy_image(&old);
                    }
                    let img = self.gpu.sampled_image(extent, format, px)?;
                    let info = [vk::DescriptorImageInfo {
                        sampler: self.sampler,
                        image_view: img.view,
                        image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    }];
                    let write = vk::WriteDescriptorSet::default()
                        .dst_set(self.tex_set)
                        .dst_binding(0)
                        .dst_array_element(id)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&info);
                    unsafe { self.gpu.device.update_descriptor_sets(&[write], &[]) };
                    *slot = Some(img);
                }
            }
        }
        self.tex_epoch = Some(epoch);
        Ok(())
    }

    /// The UI view and the id pages holding UI elements (written after it): the gather pass walks
    /// those pages only, not every id of the fabric.
    fn write_ui_view(&self, f: &Fabric, ui: &UiPass, k: usize) -> u32 {
        let lv = f.lookup_view().expect("mirrorable arena");
        let ids = f.id_page_end() << PAGE_BITS;
        let pages = self.frames[k].ui_view.ptr.wrapping_add(std::mem::size_of::<UiView>()) as *mut u32;
        let mut page_count = 0usize;
        for page in 0..f.id_page_end() {
            if page_count < UI_MAX_PAGES && f.page_loc(ui.comps[0], page).is_some() {
                unsafe { pages.add(page_count).write_unaligned(page) };
                page_count += 1;
            }
        }
        let l1 = |c: u32| if c == u32::MAX { 0 } else { f.stream_l1(c) };
        let view = UiView {
            screen: [self.extent.width as f32, self.extent.height as f32],
            id_end: ids,
            shift: lv.block_shift,
            layout_l1: l1(ui.comps[0]),
            style_l1: l1(ui.comps[1]),
            text_l1: l1(ui.comps[2]),
            icon_l1: l1(ui.comps[3]),
            image_l1: l1(ui.comps[4]),
            atlas_ix: f.asset_index(self.assets.sdf_atlas),
            glyph_ix: f.asset_index(self.assets.sdf_glyph),
            kerning_ix: f.asset_index(self.assets.sdf_kerning),
            page_count: page_count as u32,
            max_quads: (self.frames[k].ui_quads.size / UI_QUAD_BYTES) as u32,
            atlas_count: f.asset_count(self.assets.sdf_atlas),
            layout_col: self.gjobs.as_ref().and_then(|g| g.col_base(ui.comps[0], self.gcol_ids)).unwrap_or(u32::MAX),
            layout_words: (f.schema().c_stride(ui.comps[0]) as u32).div_ceil(4),
            pad: [0; 3],
        };
        unsafe { (self.frames[k].ui_view.ptr as *mut UiView).write_unaligned(view) };
        page_count as u32
    }

    /// The procedural view and the pages holding Procedural (after it); returns the page count.
    fn write_proc_view(&self, f: &Fabric, p: &ProcPass, view: &View, k: usize) -> u32 {
        let lv = f.lookup_view().expect("mirrorable arena");
        let fr = &self.frames[k];
        let pages = fr.proc_view.ptr.wrapping_add(std::mem::size_of::<ProcView>()) as *mut u32;
        let mut n = 0usize;
        for page in 0..f.id_page_end() {
            if n < PROC_MAX_PAGES && f.page_loc(p.comp, page).is_some() {
                unsafe { pages.add(n).write_unaligned(page) };
                n += 1;
            }
        }
        let col = self.gjobs.as_ref().and_then(|g| g.col_base(p.comp, self.gcol_ids));
        let pv = ProcView {
            vp: view.vp,
            planes: view.planes,
            camera: view.camera,
            light: view.light,
            shift: lv.block_shift,
            transform_l1: view.transform_l1,
            renderable_l1: view.renderable_l1,
            proc_l1: f.stream_l1(p.comp),
            proc_col: col.unwrap_or(u32::MAX),
            proc_words: (f.schema().c_stride(p.comp) as u32).div_ceil(4),
            page_count: n as u32,
            item_capacity: ((fr.proc_items.size / 8) as u32).min(self.max_items),
            lod_scale: view.lod_scale,
            lod_px: view.lod_px,
            flags: self.stats as u32,
            pad: 0,
        };
        unsafe { (fr.proc_view.ptr as *mut ProcView).write_unaligned(pv) };
        n as u32
    }

    fn view_for(&self, f: &Fabric, cam: &Camera, k: usize) -> View {
        let lv = f.lookup_view().expect("mirrorable arena");
        let ids = f.id_page_end() << PAGE_BITS;
        let groups = ids.div_ceil(64);
        let gx = groups.min(65535);
        let aspect = self.extent.width as f32 / self.extent.height.max(1) as f32;
        let (vp, planes) = view_projection(cam, aspect);
        let capacity = (self.frames[k].draws.size / DRAW_BYTES).min(u32::MAX as u64) as u32;
        let item_capacity = ((self.frames[k].items.size / ITEM_BYTES) as u32).min(self.max_items);
        View {
            vp,
            planes,
            camera: [cam.eye[0], cam.eye[1], cam.eye[2], 0.0],
            light: [0.4, 0.8, 0.45, 0.0],
            id_end: ids,
            shift: lv.block_shift,
            transform_l1: f.stream_l1(self.transform),
            renderable_l1: f.stream_l1(self.renderable),
            mesh_count: f.asset_count(self.assets.mesh),
            flags: self.culling.meshlet_cone as u32
                | (self.culling.meshlet_frustum as u32) << 1
                | (self.culling.instance_frustum as u32) << 2
                | (self.stats as u32) << 3,
            draw_capacity: capacity,
            cull_row: gx * 64,
            lod_scale: 0.5 * self.extent.height as f32 / (cam.fov_y * 0.5).tan(),
            lod_px: self.lod_px,
            mesh_ix: f.asset_index(self.assets.mesh),
            vertex_ix: f.asset_index(self.assets.vertex),
            meshlet_ix: f.asset_index(self.assets.meshlet),
            meshlet_vertex_ix: f.asset_index(self.assets.meshlet_vertex),
            meshlet_triangle_ix: f.asset_index(self.assets.meshlet_triangle),
            group_ix: f.asset_index(self.assets.group),
            material_ix: f.asset_index(self.assets.material),
            item_capacity,
        }
    }

    /// Renders one frame of the runtime's fabric: syncs this frame's mirror copy, then records
    /// the fixed command buffer (cull, meshlet draw) and submits it (and presents).
    pub fn render(&mut self, rt: &mut Runtime, cam: &Camera) -> Result<FrameReport, String> {
        let t_wait = Instant::now();
        let k = (self.frame % FRAMES as u64) as usize;
        let host_epoch = rt.host_epoch();
        let gpu_stats = self.acquire_slot(k, rt.fabric())?;
        let wait_ms = t_wait.elapsed().as_secs_f64() * 1e3;
        let t0 = Instant::now();
        if self.need_recreate {
            self.recreate_swapchain()?;
        }
        self.sync_textures(rt.fabric())?;
        self.write_job_blocks(rt.fabric(), k, cam)?;
        // ---- mirror + view ------------------------------------------------------------------------
        let (f, ex) = rt.parts_mut();
        let fr = &self.frames[k];
        let upload = unsafe { self.mirror.sync(k, f, ex, host_epoch, fr.mirror.ptr, fr.mirror.size as usize) };
        let upload_ms = t0.elapsed().as_secs_f64() * 1e3;
        let view = self.view_for(f, cam, k);
        unsafe { (self.frames[k].view.ptr as *mut View).write_unaligned(view) };
        let ui_pages = self.ui.as_ref().map_or(0, |ui| self.write_ui_view(f, ui, k));
        let proc_pages = self.proc.as_ref().map_or(0, |p| self.write_proc_view(f, p, &view, k));

        // ---- acquire --------------------------------------------------------------------------------
        let d = &self.gpu.device;
        let fr = &self.frames[k];
        let t_acquire = Instant::now();
        let image_index = match &self.swapchain {
            Some(sc) => match unsafe {
                self.gpu.swapchain_fn.as_ref().unwrap().acquire_next_image(sc.handle, u64::MAX, fr.image_ready, vk::Fence::null())
            } {
                Ok((i, suboptimal)) => {
                    self.need_recreate |= suboptimal;
                    Some(i as usize)
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.need_recreate = true;
                    return Ok(FrameReport { frame: self.frame, upload, wait_ms, gpu: gpu_stats, ..Default::default() });
                }
                Err(e) => return Err(format!("acquire_next_image: {e:?}")),
            },
            None => None,
        };
        let acquire_ms = t_acquire.elapsed().as_secs_f64() * 1e3;
        unsafe { d.reset_fences(&[fr.fence]).map_err(|e| format!("{e:?}"))? };
        let capture = self.frames[k].captured;
        self.record(k, &view, [ui_pages, proc_pages], image_index, capture);
        let fr = &mut self.frames[k];
        fr.used = true;
        unsafe {
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(fr.cmd)];
            let mut wait = Vec::new();
            let mut signal = Vec::new();
            if let (Some(sc), Some(i)) = (&self.swapchain, image_index) {
                wait.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(fr.image_ready)
                        .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT),
                );
                signal.push(
                    vk::SemaphoreSubmitInfo::default().semaphore(sc.render_done[i]).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                );
            }
            let submit = vk::SubmitInfo2::default().wait_semaphore_infos(&wait).command_buffer_infos(&cmds).signal_semaphore_infos(&signal);
            d.queue_submit2(self.gpu.queue, &[submit], fr.fence).map_err(|e| format!("queue_submit2: {e:?}"))?;
            if let (Some(sc), Some(i)) = (&self.swapchain, image_index) {
                let waits = [sc.render_done[i]];
                let swapchains = [sc.handle];
                let indices = [i as u32];
                match self.gpu.swapchain_fn.as_ref().unwrap().queue_present(
                    self.gpu.queue,
                    &vk::PresentInfoKHR::default().wait_semaphores(&waits).swapchains(&swapchains).image_indices(&indices),
                ) {
                    Ok(suboptimal) => self.need_recreate |= suboptimal,
                    Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.need_recreate = true,
                    Err(e) => return Err(format!("queue_present: {e:?}")),
                }
            }
        }
        self.frame += 1;
        let cpu_ms = t0.elapsed().as_secs_f64() * 1e3 - acquire_ms;
        Ok(FrameReport { frame: self.frame - 1, upload, cpu_ms, upload_ms, wait_ms: wait_ms + acquire_ms, gpu: gpu_stats })
    }

    fn record(&self, k: usize, view: &View, [ui_pages, proc_pages]: [u32; 2], image_index: Option<usize>, capture: bool) {
        use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
        let d = &self.gpu.device;
        let fr = &self.frames[k];
        let cmd = fr.cmd;
        let (image, image_view) = match (&self.swapchain, image_index, &self.offscreen) {
            (Some(sc), Some(i), _) => (sc.images[i], sc.views[i]),
            (_, _, Some(o)) => (o.image, o.view),
            _ => unreachable!(),
        };
        let color = vk::ImageAspectFlags::COLOR;
        unsafe {
            d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()).unwrap();
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .unwrap();
            d.cmd_reset_query_pool(cmd, fr.queries, 0, 2);
            d.cmd_write_timestamp2(cmd, S::TOP_OF_PIPE, fr.queries, 0);
            // indirect = empty grids, stats and counts zeroed
            d.cmd_update_buffer(cmd, fr.indirect.buffer, 0, as_bytes(&INDIRECT_INIT));
            if self.ui.is_some() {
                d.cmd_update_buffer(cmd, fr.ui_args.buffer, 0, as_bytes(&UI_ARGS));
            }
            if self.proc.is_some() {
                d.cmd_update_buffer(cmd, fr.proc_args.buffer, 0, as_bytes(&PROC_ARGS));
            }
            gpu::memory_barrier(
                d,
                cmd,
                (S::COPY, A::TRANSFER_WRITE),
                (S::COMPUTE_SHADER, A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
            );
            // GPU jobs (spec 12 §3), in order: they write this slot's column copy, which the
            // frame two back (finished: the slot's fence) read last
            if let Some(g) = &self.gjobs {
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[fr.set, self.tex_set], &[]);
                for &ji in &g.order {
                    let (base, pages) = g.blocks[ji];
                    if pages == 0 {
                        continue;
                    }
                    d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.gjob_pipes[ji]);
                    d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &base.to_ne_bytes());
                    d.cmd_dispatch(cmd, pages * 4, 1, 1);
                    gpu::memory_barrier(
                        d,
                        cmd,
                        (S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE),
                        (S::COMPUTE_SHADER, A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
                    );
                }
                gpu::memory_barrier(
                    d,
                    cmd,
                    (S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE),
                    (S::COMPUTE_SHADER | S::MESH_SHADER_EXT | S::VERTEX_SHADER | S::FRAGMENT_SHADER, A::SHADER_STORAGE_READ),
                );
            }
            // instance cull
            let groups = view.id_end.div_ceil(64);
            let gx = groups.min(65535);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.cull);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[fr.set, self.tex_set], &[]);
            if groups > 0 {
                d.cmd_dispatch(cmd, gx, groups.div_ceil(gx), 1);
            }
            let compute_rw = (S::COMPUTE_SHADER, A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE);
            let compute_w = (S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE);
            // meshlet-cull grid from the draw count
            gpu::memory_barrier(d, cmd, compute_w, compute_rw);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.finalize);
            d.cmd_dispatch(cmd, 1, 1, 1);
            gpu::memory_barrier(
                d,
                cmd,
                compute_w,
                (S::DRAW_INDIRECT | S::COMPUTE_SHADER, A::INDIRECT_COMMAND_READ | A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
            );
            // meshlet cull: (draw, meshlet) items
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.meshlet_cull);
            d.cmd_dispatch_indirect(cmd, fr.indirect.buffer, 0);
            // mesh grid from the item count
            gpu::memory_barrier(d, cmd, compute_w, compute_rw);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.finalize_items);
            d.cmd_dispatch(cmd, 1, 1, 1);
            gpu::memory_barrier(
                d,
                cmd,
                compute_w,
                (S::DRAW_INDIRECT | S::MESH_SHADER_EXT, A::INDIRECT_COMMAND_READ | A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
            );
            // procedural shapes: cull, tiles -> the mesh grid
            if let Some(p) = &self.proc {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, p.cull);
                if proc_pages > 0 {
                    d.cmd_dispatch(cmd, proc_pages * 4, 1, 1);
                }
                gpu::memory_barrier(d, cmd, compute_w, compute_rw);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, p.finalize);
                d.cmd_dispatch(cmd, 1, 1, 1);
                gpu::memory_barrier(
                    d,
                    cmd,
                    compute_w,
                    (S::DRAW_INDIRECT | S::MESH_SHADER_EXT, A::INDIRECT_COMMAND_READ | A::SHADER_STORAGE_READ),
                );
            }
            // UI: gather visible elements, sort them by draw key, emit their quads
            if let Some(ui) = &self.ui {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, ui.gather);
                if ui_pages > 0 {
                    d.cmd_dispatch(cmd, ui_pages * 4, 1, 1);
                }
                gpu::memory_barrier(d, cmd, compute_w, compute_rw);
                // sort: chunks, merge levels, the quad prefix sum
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, ui.local_sort);
                d.cmd_dispatch(cmd, (UI_MAX_ELEMS / UI_SORT_CHUNK) as u32, 1, 1);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, ui.merge);
                for level in 0..UI_MERGE_LEVELS {
                    gpu::memory_barrier(d, cmd, compute_w, compute_rw);
                    d.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &level.to_ne_bytes());
                    d.cmd_dispatch(cmd, (UI_MAX_ELEMS / 64) as u32, 1, 1);
                }
                gpu::memory_barrier(d, cmd, compute_w, compute_rw);
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, ui.scan);
                d.cmd_dispatch(cmd, 1, 1, 1);
                gpu::memory_barrier(
                    d,
                    cmd,
                    compute_w,
                    (S::DRAW_INDIRECT | S::COMPUTE_SHADER, A::INDIRECT_COMMAND_READ | A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
                );
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, ui.emit);
                d.cmd_dispatch_indirect(cmd, fr.ui_args.buffer, UI_ARG_GRID);
                gpu::memory_barrier(
                    d,
                    cmd,
                    compute_w,
                    (S::DRAW_INDIRECT | S::VERTEX_SHADER | S::FRAGMENT_SHADER, A::INDIRECT_COMMAND_READ | A::SHADER_STORAGE_READ),
                );
            }
            // meshlet draw
            gpu::barrier(
                d,
                cmd,
                image,
                color,
                (L::UNDEFINED, S::COLOR_ATTACHMENT_OUTPUT, A::NONE),
                (L::COLOR_ATTACHMENT_OPTIMAL, S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_WRITE),
            );
            let ds = S::EARLY_FRAGMENT_TESTS | S::LATE_FRAGMENT_TESTS;
            gpu::barrier(
                d,
                cmd,
                self.depth.image,
                vk::ImageAspectFlags::DEPTH,
                (L::UNDEFINED, ds, A::DEPTH_STENCIL_ATTACHMENT_WRITE),
                (L::DEPTH_ATTACHMENT_OPTIMAL, ds, A::DEPTH_STENCIL_ATTACHMENT_READ | A::DEPTH_STENCIL_ATTACHMENT_WRITE),
            );
            let att = [vk::RenderingAttachmentInfo::default()
                .image_view(image_view)
                .image_layout(L::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.02, 0.025, 0.035, 1.0] } })];
            let depth = vk::RenderingAttachmentInfo::default()
                .image_view(self.depth.view)
                .image_layout(L::DEPTH_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::DONT_CARE)
                .clear_value(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: 0.0, stencil: 0 } });
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: self.extent };
            d.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&att).depth_attachment(&depth),
            );
            d.cmd_set_viewport(
                cmd,
                0,
                &[vk::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: self.extent.width as f32,
                    height: self.extent.height as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }],
            );
            d.cmd_set_scissor(cmd, 0, &[area]);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, self.draw);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[fr.set, self.tex_set], &[]);
            self.gpu.mesh_fn.cmd_draw_mesh_tasks_indirect(cmd, fr.indirect.buffer, MESH_GRID_OFFSET, 1, 12);
            if let Some(p) = &self.proc {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, p.draw);
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[fr.set, self.tex_set], &[]);
                self.gpu.mesh_fn.cmd_draw_mesh_tasks_indirect(cmd, fr.proc_args.buffer, 0, 1, 12);
            }
            // UI over the scene: one instance per quad, back to front
            if let Some(ui) = &self.ui {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, ui.draw);
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[fr.set, self.tex_set], &[]);
                d.cmd_draw_indirect(cmd, fr.ui_args.buffer, UI_ARG_DRAW, 1, 16);
            }
            d.cmd_end_rendering(cmd);
            // stats readback
            gpu::memory_barrier(d, cmd, (S::COMPUTE_SHADER | S::MESH_SHADER_EXT, A::SHADER_STORAGE_WRITE), (S::COPY, A::TRANSFER_READ));
            d.cmd_copy_buffer(
                cmd,
                fr.indirect.buffer,
                fr.stats.buffer,
                &[vk::BufferCopy { src_offset: 0, dst_offset: 0, size: 4 * INDIRECT_WORDS as u64 }],
            );
            if self.ui.is_some() {
                d.cmd_copy_buffer(
                    cmd,
                    fr.ui_args.buffer,
                    fr.stats.buffer,
                    &[vk::BufferCopy { src_offset: 0, dst_offset: 4 * INDIRECT_WORDS as u64, size: 8 }],
                );
            }
            if self.proc.is_some() {
                // tiles wanted, triangles
                d.cmd_copy_buffer(
                    cmd,
                    fr.proc_args.buffer,
                    fr.stats.buffer,
                    &[vk::BufferCopy { src_offset: 16, dst_offset: 4 * (INDIRECT_WORDS as u64 + 2), size: 8 }],
                );
            }
            let after = (L::COLOR_ATTACHMENT_OPTIMAL, S::COLOR_ATTACHMENT_OUTPUT, A::COLOR_ATTACHMENT_WRITE);
            let xfer = (L::TRANSFER_SRC_OPTIMAL, S::COPY, A::TRANSFER_READ);
            if capture {
                gpu::barrier(d, cmd, image, color, after, xfer);
                let region = vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers { aspect_mask: color, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                    .image_extent(vk::Extent3D { width: self.extent.width, height: self.extent.height, depth: 1 });
                d.cmd_copy_image_to_buffer(cmd, image, L::TRANSFER_SRC_OPTIMAL, self.capture.buffer, &[region]);
            }
            if self.swapchain.is_some() {
                let present = (L::PRESENT_SRC_KHR, S::NONE, A::NONE);
                gpu::barrier(d, cmd, image, color, if capture { xfer } else { after }, present);
            }
            gpu::memory_barrier(d, cmd, (S::COPY, A::TRANSFER_WRITE), (S::HOST, A::HOST_READ));
            d.cmd_write_timestamp2(cmd, S::ALL_COMMANDS, fr.queries, 1);
            d.end_command_buffer(cmd).unwrap();
        }
    }

    /// Copies the next rendered frame into host memory; `take_capture` returns it.
    pub fn capture_next(&mut self) {
        let k = (self.frame % FRAMES as u64) as usize;
        for f in &mut self.frames {
            f.captured = false;
        }
        self.frames[k].captured = true;
    }

    /// RGBA8 (sRGB) pixels of the captured frame, after waiting for it.
    pub fn take_capture(&mut self) -> Option<Vec<u8>> {
        let k = self.frames.iter().position(|f| f.captured && f.used)?;
        unsafe { self.gpu.device.wait_for_fences(&[self.frames[k].fence], true, u64::MAX).ok()? };
        self.frames[k].captured = false;
        let n = self.extent.width as usize * self.extent.height as usize * 4;
        let px = unsafe { std::slice::from_raw_parts(self.capture.ptr, n) };
        let bgra = self.swapchain.as_ref().is_some_and(|s| matches!(s.format, vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM));
        Some(if bgra { px.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect() } else { px.to_vec() })
    }

    /// Renders a frame offscreen (or to the window) and returns its pixels.
    pub fn render_capture(&mut self, rt: &mut Runtime, cam: &Camera) -> Result<Vec<u8>, String> {
        self.capture_next();
        self.render(rt, cam)?;
        self.take_capture().ok_or_else(|| "capture failed".into())
    }

    /// Syncs a mirror copy and reads every instance's Transform and Renderable back through the
    /// GPU loaders (`probeMain`): what the GPU sees, for parity tests.
    pub fn probe(&mut self, rt: &mut Runtime) -> Result<Vec<Probe>, String> {
        let k = (self.frame % FRAMES as u64) as usize;
        let host_epoch = rt.host_epoch();
        self.acquire_slot(k, rt.fabric())?;
        let ids = (rt.fabric().id_page_end() as usize) << PAGE_BITS;
        let need = (ids * PROBE_WORDS * 4) as u64;
        if self.probe.size < need {
            self.wait_idle(); // every frame's set refers to the probe buffer
            self.gpu.destroy_buffer(&self.probe);
            self.probe = self.gpu.buffer(need.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Readback)?;
            for j in 0..FRAMES {
                self.write_set(j);
            }
        }
        let (f, ex) = rt.parts_mut();
        let fr = &self.frames[k];
        unsafe { self.mirror.sync(k, f, ex, host_epoch, fr.mirror.ptr, fr.mirror.size as usize) };
        let view = self.view_for(f, &Camera::look_at([0.0; 3], [0.0, 0.0, -1.0]), k);
        unsafe {
            (fr.view.ptr as *mut View).write_unaligned(view);
            std::ptr::write_bytes(self.probe.ptr, 0, need as usize);
        }
        let (set, tex_set, pipe, layout) = (fr.set, self.tex_set, self.probe_pipe, self.layout);
        let d = &self.gpu.device;
        self.gpu.one_shot(|cmd| unsafe {
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipe);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[set, tex_set], &[]);
            let groups = view.id_end.div_ceil(64);
            let gx = groups.min(65535);
            if groups > 0 {
                d.cmd_dispatch(cmd, gx, groups.div_ceil(gx), 1);
            }
            gpu::memory_barrier(
                d,
                cmd,
                (vk::PipelineStageFlags2::COMPUTE_SHADER, vk::AccessFlags2::SHADER_STORAGE_WRITE),
                (vk::PipelineStageFlags2::HOST, vk::AccessFlags2::HOST_READ),
            );
        })?;
        let w = unsafe { std::slice::from_raw_parts(self.probe.ptr as *const u32, ids * PROBE_WORDS) };
        let fl = |x: &[u32]| -> Vec<f32> { x.iter().map(|&b| f32::from_bits(b)).collect() };
        Ok(w.as_chunks::<PROBE_WORDS>()
            .0
            .iter()
            .map(|p| Probe {
                transform: (p[0] & 1 != 0).then(|| {
                    let (a, b, c) = (fl(&p[1..4]), fl(&p[4..8]), fl(&p[8..11]));
                    ([a[0], a[1], a[2]], [b[0], b[1], b[2], b[3]], [c[0], c[1], c[2]])
                }),
                renderable: (p[0] & 2 != 0).then(|| {
                    let c = fl(&p[12..16]);
                    (p[11], [c[0], c[1], c[2], c[3]])
                }),
            })
            .collect())
    }

    fn recreate_swapchain(&mut self) -> Result<(), String> {
        let Some(old) = self.swapchain.take() else { return Ok(()) };
        unsafe { self.gpu.device.device_wait_idle().map_err(|e| format!("{e:?}"))? };
        let caps = unsafe {
            self.gpu.surface_fn.get_physical_device_surface_capabilities(self.gpu.pdev, self.gpu.surface).map_err(|e| format!("{e:?}"))?
        };
        let size = (caps.current_extent.width, caps.current_extent.height);
        if size.0 == 0 || size.1 == 0 {
            self.swapchain = Some(old); // minimized: try again next frame
            return Ok(());
        }
        let new = create_swapchain(&self.gpu, size, self.present_mode, old.handle)?;
        destroy_swapchain(&self.gpu, &old);
        self.extent = new.extent;
        self.swapchain = Some(new);
        self.gpu.destroy_image(&self.depth);
        self.depth = self.gpu.image(self.extent, DEPTH, vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT, vk::ImageAspectFlags::DEPTH)?;
        self.gpu.destroy_buffer(&self.capture);
        self.capture =
            self.gpu.buffer(self.extent.width as u64 * self.extent.height as u64 * 4, vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback)?;
        self.need_recreate = false;
        Ok(())
    }

    /// Recreates the swapchain before the next frame (the window was resized).
    pub fn resize(&mut self) {
        self.need_recreate = self.swapchain.is_some();
    }

    /// Waits for the GPU to finish all submitted frames.
    pub fn wait_idle(&self) {
        unsafe {
            let _ = self.gpu.device.device_wait_idle();
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let g = &self.gpu;
        unsafe {
            let _ = g.device.device_wait_idle();
            for f in &self.frames {
                g.device.destroy_fence(f.fence, None);
                g.device.destroy_semaphore(f.image_ready, None);
                g.device.destroy_query_pool(f.queries, None);
                for b in [
                    &f.mirror,
                    &f.view,
                    &f.draws,
                    &f.items,
                    &f.indirect,
                    &f.stats,
                    &f.ui_view,
                    &f.ui_elems,
                    &f.ui_quads,
                    &f.ui_args,
                    &f.proc_view,
                    &f.proc_items,
                    &f.proc_args,
                    &f.job_params,
                ] {
                    g.destroy_buffer(b);
                }
            }
            for p in &self.gjob_pipes {
                g.device.destroy_pipeline(*p, None);
            }
            for b in [&self.probe, &self.capture, &self.gcol[0], &self.gcol[1]] {
                g.destroy_buffer(b);
            }
            g.device.destroy_pipeline(self.cull, None);
            g.device.destroy_pipeline(self.finalize, None);
            g.device.destroy_pipeline(self.meshlet_cull, None);
            g.device.destroy_pipeline(self.finalize_items, None);
            g.device.destroy_pipeline(self.probe_pipe, None);
            g.device.destroy_pipeline(self.draw, None);
            if let Some(ui) = &self.ui {
                for p in [ui.gather, ui.local_sort, ui.merge, ui.scan, ui.emit, ui.draw] {
                    g.device.destroy_pipeline(p, None);
                }
            }
            if let Some(pp) = &self.proc {
                for p in [pp.cull, pp.finalize, pp.draw] {
                    g.device.destroy_pipeline(p, None);
                }
            }
            for img in self.textures.iter().flatten() {
                g.destroy_image(img);
            }
            g.device.destroy_sampler(self.sampler, None);
            g.device.destroy_descriptor_pool(self.tex_pool, None);
            g.device.destroy_descriptor_set_layout(self.tex_layout, None);
            g.device.destroy_pipeline_layout(self.layout, None);
            g.device.destroy_descriptor_pool(self.desc_pool, None);
            g.device.destroy_descriptor_set_layout(self.set_layout, None);
            g.destroy_image(&self.depth);
            if let Some(o) = &self.offscreen {
                g.destroy_image(o);
            }
            if let Some(sc) = &self.swapchain {
                destroy_swapchain(g, sc);
            }
        }
    }
}

fn create_draw_pipeline(
    d: &ash::Device,
    module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    format: vk::Format,
    mesh: &std::ffi::CStr,
    frag: &std::ffi::CStr,
) -> Result<vk::Pipeline, String> {
    let stages = [
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::MESH_EXT).module(module).name(mesh),
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(module).name(frag),
    ];
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::BACK)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth = vk::PipelineDepthStencilStateCreateInfo::default()
        .depth_test_enable(true)
        .depth_write_enable(true)
        .depth_compare_op(vk::CompareOp::GREATER);
    let blend_att = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_att);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
    let formats = [format];
    let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(DEPTH);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .push_next(&mut rendering)
        .stages(&stages)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout);
    unsafe {
        d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
            .map(|p| p[0])
            .map_err(|(_, e)| format!("mesh pipeline: {e:?}"))
    }
}

/// The UI pass's draw: no vertex input (quads from the instance index), premultiplied alpha
/// blending, no depth test or culling; inside the scene's rendering pass (same formats).
fn create_ui_pipeline(
    d: &ash::Device,
    module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    format: vk::Format,
) -> Result<vk::Pipeline, String> {
    let stages = [
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(module).name(c"uiVertexMain"),
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(module).name(c"uiFragMain"),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .line_width(1.0);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let depth = vk::PipelineDepthStencilStateCreateInfo::default();
    let blend_att = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_att);
    let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
    let formats = [format];
    let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(DEPTH);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .push_next(&mut rendering)
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&multisample)
        .depth_stencil_state(&depth)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout);
    unsafe {
        d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None).map(|p| p[0]).map_err(|(_, e)| format!("UI pipeline: {e:?}"))
    }
}

fn create_swapchain(gpu: &Gpu, size: (u32, u32), present: vk::PresentModeKHR, old: vk::SwapchainKHR) -> Result<Swapchain, String> {
    let sfn = gpu.swapchain_fn.as_ref().ok_or("no swapchain support")?;
    unsafe {
        let caps = gpu.surface_fn.get_physical_device_surface_capabilities(gpu.pdev, gpu.surface).map_err(|e| format!("{e:?}"))?;
        let formats = gpu.surface_fn.get_physical_device_surface_formats(gpu.pdev, gpu.surface).map_err(|e| format!("{e:?}"))?;
        let format = formats
            .iter()
            .copied()
            .find(|f| f.format == vk::Format::B8G8R8A8_SRGB && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .unwrap_or(formats[0]);
        let modes = gpu.surface_fn.get_physical_device_surface_present_modes(gpu.pdev, gpu.surface).map_err(|e| format!("{e:?}"))?;
        let mode = if modes.contains(&present) {
            present
        } else if present != vk::PresentModeKHR::FIFO && modes.contains(&vk::PresentModeKHR::IMMEDIATE) {
            vk::PresentModeKHR::IMMEDIATE
        } else {
            vk::PresentModeKHR::FIFO
        };
        let extent = if caps.current_extent.width != u32::MAX {
            caps.current_extent
        } else {
            vk::Extent2D {
                width: size.0.clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                height: size.1.clamp(caps.min_image_extent.height, caps.max_image_extent.height),
            }
        };
        let mut count = caps.min_image_count + 1;
        if caps.max_image_count > 0 {
            count = count.min(caps.max_image_count);
        }
        let handle = sfn
            .create_swapchain(
                &vk::SwapchainCreateInfoKHR::default()
                    .surface(gpu.surface)
                    .min_image_count(count)
                    .image_format(format.format)
                    .image_color_space(format.color_space)
                    .image_extent(extent)
                    .image_array_layers(1)
                    .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
                    .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .pre_transform(caps.current_transform)
                    .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                    .present_mode(mode)
                    .clipped(true)
                    .old_swapchain(old),
                None,
            )
            .map_err(|e| format!("create_swapchain: {e:?}"))?;
        let images = sfn.get_swapchain_images(handle).map_err(|e| format!("{e:?}"))?;
        let views = images
            .iter()
            .map(|&image| {
                gpu.device
                    .create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(image)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(format.format)
                            .subresource_range(gpu::range(vk::ImageAspectFlags::COLOR)),
                        None,
                    )
                    .unwrap()
            })
            .collect();
        let render_done = images.iter().map(|_| gpu.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
        Ok(Swapchain { handle, format: format.format, extent, images, views, render_done })
    }
}

fn destroy_swapchain(gpu: &Gpu, sc: &Swapchain) {
    unsafe {
        for &v in &sc.views {
            gpu.device.destroy_image_view(v, None);
        }
        for &s in &sc.render_done {
            gpu.device.destroy_semaphore(s, None);
        }
        gpu.swapchain_fn.as_ref().unwrap().destroy_swapchain(sc.handle, None);
    }
}

/// View-projection rows (reverse-Z, infinite far, Vulkan clip space with y down) and the five
/// world-space frustum planes (left, right, bottom, top, near), normalized.
pub fn view_projection(cam: &Camera, aspect: f32) -> ([[f32; 4]; 4], [[f32; 4]; 5]) {
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f32; 3], b: [f32; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let norm = |a: [f32; 3]| {
        let l = dot(a, a).sqrt();
        [a[0] / l, a[1] / l, a[2] / l]
    };
    let f = norm(sub(cam.target, cam.eye));
    let s = norm(cross(f, cam.up));
    let u = cross(s, f);
    let row = |a: [f32; 3], k: f32| [a[0] * k, a[1] * k, a[2] * k, -dot(a, cam.eye) * k];
    let g = 1.0 / (cam.fov_y * 0.5).tan();
    let vp = [row(s, g / aspect), row(u, -g), [0.0, 0.0, 0.0, cam.near], row(f, 1.0)];
    let add = |a: [f32; 4], b: [f32; 4], k: f32| [a[0] + k * b[0], a[1] + k * b[1], a[2] + k * b[2], a[3] + k * b[3]];
    let planes =
        [add(vp[3], vp[0], 1.0), add(vp[3], vp[0], -1.0), add(vp[3], vp[1], 1.0), add(vp[3], vp[1], -1.0), add(vp[3], vp[2], -1.0)].map(
            |p| {
                let l = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
                [p[0] / l, p[1] / l, p[2] / l, p[3] / l]
            },
        );
    (vp, planes)
}
