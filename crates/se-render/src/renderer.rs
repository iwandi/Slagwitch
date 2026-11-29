//! The M8a renderer (spec 07 §3–§6): fabric mirror upload, GPU instance cull, compute meshlet
//! cull, mesh-shader draw. The CPU work per frame is independent of the instance count except for the
//! mirror sync (changed pages only); everything per instance runs on the GPU.
use crate::gpu::{self, Buffer, Gpu, Image, Mem};
use crate::mesh::{MAX_MESHLETS, Mesh, Meshlet, Vertex};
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
/// Draw records are 12 words (render.slang `Draw`).
const DRAW_BYTES: u64 = 48;
/// Items are (draw, meshlet) word pairs, one per mesh workgroup (render.slang `items`).
const ITEM_BYTES: u64 = 8;
/// Indirect words: meshlet-cull grid, stats, draw count, mesh grid, item count (render.slang).
const INDIRECT_INIT: [u32; 12] = [0, 1, 1, 0, 0, 0, 0, 0, 0, 1, 1, 0];
/// Byte offset of the mesh workgroup grid in the indirect buffer (render.slang `MESH_GRID`).
const MESH_GRID_OFFSET: u64 = 32;
/// Workgroups per grid row: devices wrap the X count at 2^16 whatever they report (render.slang `GRID_ROW`).
const GRID_ROW: u32 = 65535;
const PROBE_WORDS: usize = 16;
/// Storage-buffer bindings of the scene set (render.slang bindings 0..10).
const BINDINGS: u32 = 11;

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
    /// Instances the cull passed (draws).
    pub dispatched: u32,
    /// Draws the meshlet cull processed (equals `dispatched`; only with `Renderer::stats`).
    pub visible: u32,
    pub meshlets_in: u32,
    pub meshlets_drawn: u32,
    pub triangles: u32,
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
    item_capacity: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MeshInfo {
    sphere: [f32; 4],
    meshlet_offset: u32,
    meshlet_count: u32,
    lod_first: u32,
    lod_count: u32,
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
    used: bool,
    captured: bool,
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
    geometry: [Buffer; 5],
    probe: Buffer,
    capture: Buffer,
    frames: Vec<FrameRes>,
    mirror: Mirror,
    transform: u32,
    renderable: u32,
    mesh_count: u32,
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
    /// Creates the device, compiles the scene shaders against `fabric`'s schema and uploads the
    /// mesh table (`Renderable.mesh` indexes `meshes`). The schema must have `Transform { pos,
    /// rot, scale }` and `Renderable { mesh, color }` (spec 07 §6.1).
    pub fn new(target: Target, fabric: &Fabric, meshes: &[Mesh], cfg: &RenderConfig) -> Result<Renderer, String> {
        let s = fabric.schema();
        let comp = |n: &str| s.find_component(n).ok_or(format!("render needs component \"{n}\""));
        let (transform, renderable) = (comp("Transform")?, comp("Renderable")?);
        let t0 = Instant::now();
        let spirv = shader::compile_scene(&s, &cfg.out_dir)?;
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

        // ---- geometry pool -----------------------------------------------------------------------
        let (mut infos, mut mls, mut mverts, mut mtris, mut verts) =
            (Vec::new(), Vec::<Meshlet>::new(), Vec::<u32>::new(), Vec::<u32>::new(), Vec::<Vertex>::new());
        // entries 0..meshes.len() are the meshes (Renderable.mesh), their coarser levels follow
        let mut levels: Vec<(usize, &Mesh)> = meshes.iter().enumerate().collect();
        let mut next = meshes.len() as u32;
        let mut lod_of = Vec::new();
        for m in meshes {
            lod_of.push((next, m.lods.len() as u32));
            next += m.lods.len() as u32;
        }
        for (i, m) in meshes.iter().enumerate() {
            levels.extend(m.lods.iter().map(|l| (i, l)));
        }
        for (k, &(i, m)) in levels.iter().enumerate() {
            let b = m.meshlets();
            if b.meshlets.len() > MAX_MESHLETS {
                return Err(format!("mesh {i}: {} meshlets (at most {MAX_MESHLETS} in M8a)", b.meshlets.len()));
            }
            let (lod_first, lod_count) = if k < meshes.len() { lod_of[k] } else { (0, 0) };
            infos.push(MeshInfo {
                sphere: b.sphere,
                meshlet_offset: mls.len() as u32,
                meshlet_count: b.meshlets.len() as u32,
                lod_first,
                lod_count,
            });
            let (vbase, mvbase, tbase) = (verts.len() as u32, mverts.len() as u32, mtris.len() as u32);
            mls.extend(b.meshlets.iter().map(|x| Meshlet {
                vertex_offset: x.vertex_offset + mvbase,
                triangle_offset: x.triangle_offset + tbase,
                ..*x
            }));
            mverts.extend(b.vertices.iter().map(|v| v + vbase));
            mtris.extend_from_slice(&b.triangles);
            verts.extend_from_slice(&m.vertices);
        }
        let ssbo = vk::BufferUsageFlags::STORAGE_BUFFER;
        let upload = |bytes: &[u8]| -> Result<Buffer, String> {
            let b = gpu.buffer(bytes.len() as u64, ssbo, Mem::Upload)?;
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), b.ptr, bytes.len()) };
            Ok(b)
        };
        let geometry = [
            upload(as_bytes(&infos))?,
            upload(as_bytes(&mls))?,
            upload(as_bytes(&mverts))?,
            upload(as_bytes(&mtris))?,
            upload(as_bytes(&verts))?,
        ];

        // ---- pipelines -------------------------------------------------------------------------------
        let stages = vk::ShaderStageFlags::COMPUTE | vk::ShaderStageFlags::MESH_EXT | vk::ShaderStageFlags::FRAGMENT;
        let bindings: Vec<_> = (0..BINDINGS)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(stages)
            })
            .collect();
        let (set_layout, layout, desc_pool, sets, module) = unsafe {
            let set_layout = d
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                .map_err(|e| format!("{e:?}"))?;
            let layouts = [set_layout];
            let layout = d
                .create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&layouts), None)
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
            (set_layout, layout, desc_pool, sets, module)
        };
        let compute = |name: &std::ffi::CStr| -> Result<vk::Pipeline, String> {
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
        let draw = create_draw_pipeline(d, module, layout, color_format)?;
        unsafe { d.destroy_shader_module(module, None) };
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
                    items: gpu.buffer(ITEM_BYTES * 1024 * MAX_MESHLETS as u64, ssbo, Mem::Device)?,
                    indirect: gpu.buffer(
                        std::mem::size_of_val(&INDIRECT_INIT) as u64,
                        ssbo | vk::BufferUsageFlags::INDIRECT_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_DST
                            | vk::BufferUsageFlags::TRANSFER_SRC,
                        Mem::Device,
                    )?,
                    stats: gpu.buffer(32, vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback)?,
                    queries: d
                        .create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(2), None)
                        .map_err(|e| format!("{e:?}"))?,
                    used: false,
                    captured: false,
                }
            };
            frames.push(f);
        }
        let probe = gpu.buffer(64, ssbo | vk::BufferUsageFlags::TRANSFER_SRC, Mem::Readback)?;
        let capture = gpu.buffer(extent.width as u64 * extent.height as u64 * 4, vk::BufferUsageFlags::TRANSFER_DST, Mem::Readback)?;
        let mirror = Mirror::new(fabric, &[transform, renderable], FRAMES);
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
            geometry,
            probe,
            capture,
            frames,
            mirror,
            transform,
            renderable,
            mesh_count: meshes.len() as u32,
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
            &self.geometry[0],
            &self.geometry[1],
            &self.geometry[2],
            &self.geometry[3],
            &self.geometry[4],
            &f.draws,
            &f.indirect,
            &self.probe,
            &f.items,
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
            let w = unsafe { std::slice::from_raw_parts(fr.stats.ptr as *const u32, 8) };
            let mut ts = [0u64; 2];
            let gpu_ms = match unsafe { d.get_query_pool_results(fr.queries, 0, &mut ts, vk::QueryResultFlags::TYPE_64) } {
                Ok(()) => ts[1].wrapping_sub(ts[0]) as f64 * self.gpu.timestamp_period as f64 * 1e-6,
                Err(_) => 0.0,
            };
            Some(GpuStats { dispatched: w[7], visible: w[3], meshlets_in: w[4], meshlets_drawn: w[5], triangles: w[6], gpu_ms })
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
        if fr.draws.size < ids * DRAW_BYTES {
            self.gpu.destroy_buffer(&fr.draws);
            fr.draws = self.gpu.buffer((ids * DRAW_BYTES).next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        let items = (ids * MAX_MESHLETS as u64).min(self.max_items as u64) * ITEM_BYTES;
        if fr.items.size < items {
            self.gpu.destroy_buffer(&fr.items);
            fr.items = self.gpu.buffer(items.next_power_of_two(), vk::BufferUsageFlags::STORAGE_BUFFER, Mem::Device)?;
            changed = true;
        }
        if changed {
            self.mirror.invalidate_copy(k);
            self.write_set(k);
        }
        Ok(stats)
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
            mesh_count: self.mesh_count,
            flags: self.culling.meshlet_cone as u32
                | (self.culling.meshlet_frustum as u32) << 1
                | (self.culling.instance_frustum as u32) << 2
                | (self.stats as u32) << 3,
            draw_capacity: capacity,
            cull_row: gx * 64,
            lod_scale: 0.5 * self.extent.height as f32 / (cam.fov_y * 0.5).tan(),
            lod_px: self.lod_px,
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
        // ---- mirror + view ------------------------------------------------------------------------
        let (f, ex) = rt.parts_mut();
        let fr = &self.frames[k];
        let upload = unsafe { self.mirror.sync(k, f, ex, host_epoch, fr.mirror.ptr, fr.mirror.size as usize) };
        let upload_ms = t0.elapsed().as_secs_f64() * 1e3;
        let view = self.view_for(f, cam, k);
        unsafe { (self.frames[k].view.ptr as *mut View).write_unaligned(view) };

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
        self.record(k, &view, image_index, capture);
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

    fn record(&self, k: usize, view: &View, image_index: Option<usize>, capture: bool) {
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
            gpu::memory_barrier(
                d,
                cmd,
                (S::COPY, A::TRANSFER_WRITE),
                (S::COMPUTE_SHADER, A::SHADER_STORAGE_READ | A::SHADER_STORAGE_WRITE),
            );
            // instance cull
            let groups = view.id_end.div_ceil(64);
            let gx = groups.min(65535);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.cull);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, self.layout, 0, &[fr.set], &[]);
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
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[fr.set], &[]);
            self.gpu.mesh_fn.cmd_draw_mesh_tasks_indirect(cmd, fr.indirect.buffer, MESH_GRID_OFFSET, 1, 12);
            d.cmd_end_rendering(cmd);
            // stats readback
            gpu::memory_barrier(d, cmd, (S::COMPUTE_SHADER | S::MESH_SHADER_EXT, A::SHADER_STORAGE_WRITE), (S::COPY, A::TRANSFER_READ));
            d.cmd_copy_buffer(cmd, fr.indirect.buffer, fr.stats.buffer, &[vk::BufferCopy { src_offset: 0, dst_offset: 0, size: 32 }]);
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
        let (set, pipe, layout) = (fr.set, self.probe_pipe, self.layout);
        let d = &self.gpu.device;
        self.gpu.one_shot(|cmd| unsafe {
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipe);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[set], &[]);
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
                for b in [&f.mirror, &f.view, &f.draws, &f.items, &f.indirect, &f.stats] {
                    g.destroy_buffer(b);
                }
            }
            for b in self.geometry.iter().chain([&self.probe, &self.capture]) {
                g.destroy_buffer(b);
            }
            g.device.destroy_pipeline(self.cull, None);
            g.device.destroy_pipeline(self.finalize, None);
            g.device.destroy_pipeline(self.meshlet_cull, None);
            g.device.destroy_pipeline(self.finalize_items, None);
            g.device.destroy_pipeline(self.probe_pipe, None);
            g.device.destroy_pipeline(self.draw, None);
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
) -> Result<vk::Pipeline, String> {
    let stages = [
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::MESH_EXT).module(module).name(c"meshMain"),
        vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(module).name(c"fragMain"),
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
