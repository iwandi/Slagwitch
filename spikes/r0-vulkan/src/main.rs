//! Spike R0: raw Win32 window, Vulkan 1.3+ device via ash, swapchain, dynamic rendering,
//! Slang -> SPIR-V triangle with shader hot reload. See docs/spec/07-rendering.md §9.
//!
//!   cargo run --release                                  # interactive; edit shaders/triangle.slang live
//!   cargo run --release -- --frames 300 --capture out.png  # auto-exit, write last frame as PNG
mod png;
mod win32;

use ash::vk;
use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

const FRAMES_IN_FLIGHT: usize = 2;

// ---------------------------------------------------------------------------
// Validation messages
// ---------------------------------------------------------------------------
static VALIDATION_ERRORS: AtomicU32 = AtomicU32::new(0);
static VALIDATION_WARNINGS: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn debug_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _types: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _user: *mut c_void,
) -> vk::Bool32 {
    let msg = unsafe { CStr::from_ptr((*data).p_message) }.to_string_lossy();
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) {
        VALIDATION_ERRORS.fetch_add(1, Ordering::Relaxed);
        eprintln!("[vk error] {msg}");
    } else if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING) {
        VALIDATION_WARNINGS.fetch_add(1, Ordering::Relaxed);
        eprintln!("[vk warn ] {msg}");
    }
    vk::FALSE
}

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------
struct Options {
    frames: Option<u64>,
    capture: Option<PathBuf>,
    present: vk::PresentModeKHR,
    validation: bool,
}

fn options() -> Options {
    let mut o = Options { frames: None, capture: None, present: vk::PresentModeKHR::FIFO, validation: true };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--frames" => o.frames = args.next().and_then(|v| v.parse().ok()),
            "--capture" => o.capture = args.next().map(PathBuf::from),
            "--present" => {
                o.present = match args.next().as_deref() {
                    Some("mailbox") => vk::PresentModeKHR::MAILBOX,
                    Some("immediate") => vk::PresentModeKHR::IMMEDIATE,
                    _ => vk::PresentModeKHR::FIFO,
                }
            }
            "--no-validation" => o.validation = false,
            other => eprintln!("unknown argument {other}"),
        }
    }
    o
}

// ---------------------------------------------------------------------------
// Shader compilation (self-built slangc, spec D12 / 07 §4.2)
// ---------------------------------------------------------------------------
fn compile_shader(src: &Path, out: &Path) -> Result<Vec<u32>, String> {
    let o = std::process::Command::new(env!("R0_SLANGC"))
        .arg(src)
        .args(["-target", "spirv", "-profile", "spirv_1_6", "-fvk-use-entrypoint-name", "-fvk-use-scalar-layout", "-o"])
        .arg(out)
        .output()
        .map_err(|e| format!("failed to start slangc: {e}"))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).into_owned());
    }
    let bytes = std::fs::read(out).map_err(|e| e.to_string())?;
    ash::util::read_spv(&mut std::io::Cursor::new(bytes)).map_err(|e| e.to_string())
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

// ---------------------------------------------------------------------------
// Vulkan context
// ---------------------------------------------------------------------------
struct Swapchain {
    handle: vk::SwapchainKHR,
    format: vk::Format,
    extent: vk::Extent2D,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    render_done: Vec<vk::Semaphore>, // one per image (present waits on it)
}

struct Frame {
    cmd: vk::CommandBuffer,
    image_ready: vk::Semaphore,
    fence: vk::Fence,
}

struct Gpu {
    _entry: ash::Entry,
    instance: ash::Instance,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    surface_fn: ash::khr::surface::Instance,
    surface: vk::SurfaceKHR,
    pdev: vk::PhysicalDevice,
    device: ash::Device,
    swapchain_fn: ash::khr::swapchain::Device,
    queue: vk::Queue,
    queue_family: u32,
    pool: vk::CommandPool,
    frames: Vec<Frame>,
    mem_props: vk::PhysicalDeviceMemoryProperties,
}

/// Feature report against 07-rendering §2. Returns (name, supported, required).
fn feature_report(instance: &ash::Instance, pdev: vk::PhysicalDevice) -> Vec<(&'static str, bool, bool)> {
    let mut f11 = vk::PhysicalDeviceVulkan11Features::default();
    let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
    let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
    let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
    let exts: Vec<String> = unsafe { instance.enumerate_device_extension_properties(pdev) }
        .unwrap_or_default()
        .iter()
        .map(|e| e.extension_name_as_c_str().map(|c| c.to_string_lossy().into_owned()).unwrap_or_default())
        .collect();
    let has_mesh_ext = exts.iter().any(|e| e == "VK_EXT_mesh_shader");
    let core = {
        let mut f2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13);
        if has_mesh_ext {
            f2 = f2.push_next(&mut mesh);
        }
        unsafe { instance.get_physical_device_features2(pdev, &mut f2) };
        f2.features
    };
    let b = |v: vk::Bool32| v == vk::TRUE;
    vec![
        ("bufferDeviceAddress", b(f12.buffer_device_address), true),
        ("scalarBlockLayout", b(f12.scalar_block_layout), true),
        ("descriptorIndexing", b(f12.descriptor_indexing), true),
        ("runtimeDescriptorArray", b(f12.runtime_descriptor_array), true),
        ("descriptorBindingPartiallyBound", b(f12.descriptor_binding_partially_bound), true),
        ("timelineSemaphore", b(f12.timeline_semaphore), true),
        ("drawIndirectCount", b(f12.draw_indirect_count), true),
        ("storageBuffer8BitAccess", b(f12.storage_buffer8_bit_access), true),
        ("storageBuffer16BitAccess", b(f11.storage_buffer16_bit_access), true),
        ("shaderDrawParameters", b(f11.shader_draw_parameters), true),
        ("dynamicRendering", b(f13.dynamic_rendering), true),
        ("synchronization2", b(f13.synchronization2), true),
        ("maintenance4", b(f13.maintenance4), true),
        ("shaderInt64", b(core.shader_int64), true),
        ("meshShader (EXT)", has_mesh_ext && b(mesh.mesh_shader) && b(mesh.task_shader), false),
        ("sparseBinding", b(core.sparse_binding), false),
        ("sparseResidencyBuffer", b(core.sparse_residency_buffer), false),
    ]
}

impl Gpu {
    fn new(window: &win32::Window, validation: bool) -> Gpu {
        unsafe {
            let entry = ash::Entry::linked();
            let app = vk::ApplicationInfo::default()
                .application_name(c"slang-eng r0")
                .engine_name(c"slang-eng")
                .api_version(vk::API_VERSION_1_3);

            let layer = c"VK_LAYER_KHRONOS_validation";
            let have_layer = entry
                .enumerate_instance_layer_properties()
                .unwrap_or_default()
                .iter()
                .any(|l| l.layer_name_as_c_str().map(|n| n == layer).unwrap_or(false));
            let validation = validation && have_layer;
            let layers = if validation { vec![layer.as_ptr()] } else { vec![] };
            let mut exts = vec![ash::khr::surface::NAME.as_ptr(), ash::khr::win32_surface::NAME.as_ptr()];
            if validation {
                exts.push(ash::ext::debug_utils::NAME.as_ptr());
            }
            let instance = entry
                .create_instance(&vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&exts), None)
                .expect("vkCreateInstance");

            let debug = validation.then(|| {
                let f = ash::ext::debug_utils::Instance::new(&entry, &instance);
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING)
                    .message_type(
                        vk::DebugUtilsMessageTypeFlagsEXT::GENERAL | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                    )
                    .pfn_user_callback(Some(debug_callback));
                let m = f.create_debug_utils_messenger(&info, None).expect("debug messenger");
                (f, m)
            });
            println!("validation layer: {}", if validation { "on" } else if have_layer { "off (requested)" } else { "not installed" });

            let win32_fn = ash::khr::win32_surface::Instance::new(&entry, &instance);
            let surface = win32_fn
                .create_win32_surface(&vk::Win32SurfaceCreateInfoKHR::default().hinstance(window.hinstance).hwnd(window.hwnd), None)
                .expect("create_win32_surface");
            let surface_fn = ash::khr::surface::Instance::new(&entry, &instance);

            // Prefer a discrete GPU with a graphics+present queue.
            let mut best = None;
            for pd in instance.enumerate_physical_devices().expect("enumerate devices") {
                let props = instance.get_physical_device_properties(pd);
                let qf = instance.get_physical_device_queue_family_properties(pd).iter().enumerate().position(|(i, q)| {
                    q.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                        && surface_fn.get_physical_device_surface_support(pd, i as u32, surface).unwrap_or(false)
                });
                if let Some(qf) = qf {
                    let score = if props.device_type == vk::PhysicalDeviceType::DISCRETE_GPU { 2 } else { 1 };
                    if best.as_ref().is_none_or(|(s, _, _, _)| score > *s) {
                        best = Some((score, pd, qf as u32, props));
                    }
                }
            }
            let (_, pdev, queue_family, props) = best.expect("no Vulkan device with graphics + present");
            let v = props.api_version;
            println!(
                "device: {} (Vulkan {}.{}.{}, driver {:#x})",
                props.device_name_as_c_str().unwrap_or(c"?").to_string_lossy(),
                vk::api_version_major(v),
                vk::api_version_minor(v),
                vk::api_version_patch(v),
                props.driver_version
            );

            println!("features (07-rendering §2):");
            let report = feature_report(&instance, pdev);
            for (name, ok, req) in &report {
                println!("  {} {:<34} {}", if *ok { "yes" } else { " no" }, name, if *req { "required" } else { "optional" });
            }
            let missing: Vec<_> = report.iter().filter(|(_, ok, req)| *req && !ok).map(|(n, _, _)| *n).collect();
            assert!(missing.is_empty(), "missing required features: {missing:?}");

            // Enable the required set now, so later spikes build on the same device setup.
            let mut f11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true).storage_buffer16_bit_access(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
                .buffer_device_address(true)
                .scalar_block_layout(true)
                .descriptor_indexing(true)
                .runtime_descriptor_array(true)
                .descriptor_binding_partially_bound(true)
                .timeline_semaphore(true)
                .draw_indirect_count(true)
                .storage_buffer8_bit_access(true);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).synchronization2(true).maintenance4(true);
            let mut f2 = vk::PhysicalDeviceFeatures2::default()
                .features(vk::PhysicalDeviceFeatures::default().shader_int64(true))
                .push_next(&mut f11)
                .push_next(&mut f12)
                .push_next(&mut f13);
            let prio = [1.0f32];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
            let dev_exts = [ash::khr::swapchain::NAME.as_ptr()];
            let device = instance
                .create_device(
                    pdev,
                    &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&dev_exts).push_next(&mut f2),
                    None,
                )
                .expect("vkCreateDevice");
            let queue = device.get_device_queue(queue_family, 0);
            let swapchain_fn = ash::khr::swapchain::Device::new(&instance, &device);

            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(queue_family).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .expect("command pool");
            let cmds = device
                .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(FRAMES_IN_FLIGHT as u32))
                .expect("command buffers");
            let frames = cmds
                .into_iter()
                .map(|cmd| Frame {
                    cmd,
                    image_ready: device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap(),
                    fence: device.create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None).unwrap(),
                })
                .collect();
            let mem_props = instance.get_physical_device_memory_properties(pdev);

            Gpu { _entry: entry, instance, debug, surface_fn, surface, pdev, device, swapchain_fn, queue, queue_family, pool, frames, mem_props }
        }
    }

    fn create_swapchain(&self, size: (u32, u32), present: vk::PresentModeKHR, old: vk::SwapchainKHR) -> Swapchain {
        unsafe {
            let caps = self.surface_fn.get_physical_device_surface_capabilities(self.pdev, self.surface).unwrap();
            let formats = self.surface_fn.get_physical_device_surface_formats(self.pdev, self.surface).unwrap();
            let format = formats
                .iter()
                .copied()
                .find(|f| f.format == vk::Format::B8G8R8A8_SRGB && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
                .unwrap_or(formats[0]);
            let modes = self.surface_fn.get_physical_device_surface_present_modes(self.pdev, self.surface).unwrap();
            let mode = if modes.contains(&present) { present } else { vk::PresentModeKHR::FIFO };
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
            let handle = self
                .swapchain_fn
                .create_swapchain(
                    &vk::SwapchainCreateInfoKHR::default()
                        .surface(self.surface)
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
                .expect("create_swapchain");
            let images = self.swapchain_fn.get_swapchain_images(handle).unwrap();
            let views = images
                .iter()
                .map(|&image| {
                    self.device
                        .create_image_view(
                            &vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(format.format).subresource_range(color_range()),
                            None,
                        )
                        .unwrap()
                })
                .collect();
            let render_done = images.iter().map(|_| self.device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None).unwrap()).collect();
            println!("swapchain: {}x{} {:?} {:?}, {} images", extent.width, extent.height, format.format, mode, images.len());
            Swapchain { handle, format: format.format, extent, images, views, render_done }
        }
    }

    fn destroy_swapchain(&self, sc: &Swapchain) {
        unsafe {
            for &v in &sc.views {
                self.device.destroy_image_view(v, None);
            }
            for &s in &sc.render_done {
                self.device.destroy_semaphore(s, None);
            }
            self.swapchain_fn.destroy_swapchain(sc.handle, None);
        }
    }

    fn memory_type(&self, bits: u32, flags: vk::MemoryPropertyFlags) -> u32 {
        (0..self.mem_props.memory_type_count)
            .find(|&i| bits & (1 << i) != 0 && self.mem_props.memory_types[i as usize].property_flags.contains(flags))
            .expect("no suitable memory type")
    }
}

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 }
}

// ---------------------------------------------------------------------------
// Pipeline
// ---------------------------------------------------------------------------
struct Pipeline {
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
}

fn create_pipeline(device: &ash::Device, spirv: &[u32], format: vk::Format, layout: vk::PipelineLayout) -> Result<vk::Pipeline, String> {
    unsafe {
        let module = device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(spirv), None).map_err(|e| format!("{e:?}"))?;
        let stages = [
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(module).name(c"vsMain"),
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(module).name(c"psMain"),
        ];
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let blend_att = [vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_att);
        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
        let formats = [format];
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .push_next(&mut rendering)
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout);
        let result = device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None);
        device.destroy_shader_module(module, None);
        result.map(|p| p[0]).map_err(|(_, e)| format!("{e:?}"))
    }
}

// ---------------------------------------------------------------------------
// Capture (last frame -> PNG)
// ---------------------------------------------------------------------------
struct Capture {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: u64,
}

fn create_capture(gpu: &Gpu, extent: vk::Extent2D) -> Capture {
    unsafe {
        let size = extent.width as u64 * extent.height as u64 * 4;
        let buffer = gpu
            .device
            .create_buffer(&vk::BufferCreateInfo::default().size(size).usage(vk::BufferUsageFlags::TRANSFER_DST), None)
            .unwrap();
        let req = gpu.device.get_buffer_memory_requirements(buffer);
        let memory = gpu
            .device
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT)),
                None,
            )
            .unwrap();
        gpu.device.bind_buffer_memory(buffer, memory, 0).unwrap();
        Capture { buffer, memory, size }
    }
}

// ---------------------------------------------------------------------------
// Frame recording
// ---------------------------------------------------------------------------
fn barrier(device: &ash::Device, cmd: vk::CommandBuffer, image: vk::Image, from: (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2), to: (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2)) {
    let b = [vk::ImageMemoryBarrier2::default()
        .old_layout(from.0)
        .src_stage_mask(from.1)
        .src_access_mask(from.2)
        .new_layout(to.0)
        .dst_stage_mask(to.1)
        .dst_access_mask(to.2)
        .image(image)
        .subresource_range(color_range())];
    unsafe { device.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
}

fn record(gpu: &Gpu, frame: &Frame, sc: &Swapchain, image_index: usize, pipe: &Pipeline, time: f32, capture: Option<&Capture>) {
    let d = &gpu.device;
    let image = sc.images[image_index];
    let color_out = vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
    unsafe {
        d.reset_command_buffer(frame.cmd, vk::CommandBufferResetFlags::empty()).unwrap();
        d.begin_command_buffer(frame.cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)).unwrap();

        barrier(d, frame.cmd, image, (vk::ImageLayout::UNDEFINED, color_out, vk::AccessFlags2::NONE), (vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, color_out, vk::AccessFlags2::COLOR_ATTACHMENT_WRITE));

        let att = [vk::RenderingAttachmentInfo::default()
            .image_view(sc.views[image_index])
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue { color: vk::ClearColorValue { float32: [0.02, 0.02, 0.03, 1.0] } })];
        let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: sc.extent };
        d.cmd_begin_rendering(frame.cmd, &vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&att));
        d.cmd_set_viewport(frame.cmd, 0, &[vk::Viewport { x: 0.0, y: 0.0, width: sc.extent.width as f32, height: sc.extent.height as f32, min_depth: 0.0, max_depth: 1.0 }]);
        d.cmd_set_scissor(frame.cmd, 0, &[area]);
        d.cmd_bind_pipeline(frame.cmd, vk::PipelineBindPoint::GRAPHICS, pipe.pipeline);
        let aspect = sc.extent.width as f32 / sc.extent.height.max(1) as f32;
        let pc = [time, aspect];
        let bytes = std::slice::from_raw_parts(pc.as_ptr() as *const u8, 8);
        d.cmd_push_constants(frame.cmd, pipe.layout, vk::ShaderStageFlags::VERTEX, 0, bytes);
        d.cmd_draw(frame.cmd, 3, 1, 0, 0);
        d.cmd_end_rendering(frame.cmd);

        let present = (vk::ImageLayout::PRESENT_SRC_KHR, vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE);
        let after_color = (vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, color_out, vk::AccessFlags2::COLOR_ATTACHMENT_WRITE);
        if let Some(cap) = capture {
            let xfer = (vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::PipelineStageFlags2::COPY, vk::AccessFlags2::TRANSFER_READ);
            barrier(d, frame.cmd, image, after_color, xfer);
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                .image_extent(vk::Extent3D { width: sc.extent.width, height: sc.extent.height, depth: 1 });
            d.cmd_copy_image_to_buffer(frame.cmd, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, cap.buffer, &[region]);
            barrier(d, frame.cmd, image, xfer, present);
        } else {
            barrier(d, frame.cmd, image, after_color, present);
        }
        d.end_command_buffer(frame.cmd).unwrap();
    }
}

// ---------------------------------------------------------------------------
// Main loop
// ---------------------------------------------------------------------------
fn main() {
    let opts = options();
    let shader = PathBuf::from(env!("R0_SHADER"));
    let spv_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target").join("triangle.spv");
    std::fs::create_dir_all(spv_path.parent().unwrap()).ok();

    let window = win32::Window::new("Slang-Eng R0 — edit shaders/triangle.slang", 1280, 720);
    let gpu = Gpu::new(&window, opts.validation);
    let mut sc = gpu.create_swapchain(window.client_size(), opts.present, vk::SwapchainKHR::null());

    let t0 = Instant::now();
    let spirv = compile_shader(&shader, &spv_path).unwrap_or_else(|e| panic!("initial shader compile failed:\n{e}"));
    println!("shader: {} ({} SPIR-V words, compiled in {:?})", shader.display(), spirv.len(), t0.elapsed());
    let layout = unsafe {
        let ranges = [vk::PushConstantRange { stage_flags: vk::ShaderStageFlags::VERTEX, offset: 0, size: 8 }];
        gpu.device.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&ranges), None).unwrap()
    };
    let mut pipe = Pipeline { layout, pipeline: create_pipeline(&gpu.device, &spirv, sc.format, layout).expect("pipeline") };
    let mut shader_mtime = mtime(&shader);
    let mut last_poll = Instant::now();
    let mut reloads = 0u32;

    let mut capture: Option<Capture> = None;
    let start = Instant::now();
    let mut frame_no: u64 = 0;
    let mut stat_t = Instant::now();
    let mut stat_frames = 0u32;
    let mut need_recreate = false;

    while window.pump() {
        if opts.frames.is_some_and(|n| frame_no >= n) {
            break;
        }
        // ---- hot reload (poll every 200 ms) -----------------------------------------------
        if last_poll.elapsed() > Duration::from_millis(200) {
            last_poll = Instant::now();
            let m = mtime(&shader);
            if m != shader_mtime {
                shader_mtime = m;
                let t = Instant::now();
                match compile_shader(&shader, &spv_path).and_then(|spv| create_pipeline(&gpu.device, &spv, sc.format, layout)) {
                    Ok(p) => {
                        // Swap at frame boundary: wait until no frame uses the old pipeline.
                        unsafe {
                            gpu.device.device_wait_idle().unwrap();
                            gpu.device.destroy_pipeline(pipe.pipeline, None);
                        }
                        pipe.pipeline = p;
                        reloads += 1;
                        println!("[reload] shader recompiled and pipeline swapped in {:?}", t.elapsed());
                    }
                    Err(e) => eprintln!("[reload] failed, keeping previous pipeline:\n{}", e.trim()),
                }
            }
        }

        // ---- swapchain maintenance ----------------------------------------------------------
        let resized = window.take_resized() && window.client_size() != (sc.extent.width, sc.extent.height);
        if resized || need_recreate {
            let size = window.client_size();
            if size.0 == 0 || size.1 == 0 {
                std::thread::sleep(Duration::from_millis(16));
                continue; // minimized
            }
            unsafe { gpu.device.device_wait_idle().unwrap() };
            let new = gpu.create_swapchain(size, opts.present, sc.handle);
            gpu.destroy_swapchain(&sc);
            sc = new;
            need_recreate = false;
        }

        // ---- frame --------------------------------------------------------------------------
        let frame = &gpu.frames[(frame_no as usize) % FRAMES_IN_FLIGHT];
        unsafe { gpu.device.wait_for_fences(&[frame.fence], true, u64::MAX).unwrap() };
        let image_index = match unsafe { gpu.swapchain_fn.acquire_next_image(sc.handle, u64::MAX, frame.image_ready, vk::Fence::null()) } {
            Ok((i, suboptimal)) => {
                need_recreate |= suboptimal;
                i as usize
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                need_recreate = true;
                continue;
            }
            Err(e) => panic!("acquire_next_image: {e:?}"),
        };
        unsafe { gpu.device.reset_fences(&[frame.fence]).unwrap() };

        let last = opts.frames.is_some_and(|n| frame_no + 1 == n);
        if last && opts.capture.is_some() {
            capture = Some(create_capture(&gpu, sc.extent));
        }
        record(&gpu, frame, &sc, image_index, &pipe, start.elapsed().as_secs_f32(), if last { capture.as_ref() } else { None });

        unsafe {
            let wait = [vk::SemaphoreSubmitInfo::default().semaphore(frame.image_ready).stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let signal = [vk::SemaphoreSubmitInfo::default().semaphore(sc.render_done[image_index]).stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(frame.cmd)];
            let submit = vk::SubmitInfo2::default().wait_semaphore_infos(&wait).command_buffer_infos(&cmds).signal_semaphore_infos(&signal);
            gpu.device.queue_submit2(gpu.queue, &[submit], frame.fence).expect("queue_submit2");

            let waits = [sc.render_done[image_index]];
            let swapchains = [sc.handle];
            let indices = [image_index as u32];
            match gpu.swapchain_fn.queue_present(gpu.queue, &vk::PresentInfoKHR::default().wait_semaphores(&waits).swapchains(&swapchains).image_indices(&indices)) {
                Ok(suboptimal) => need_recreate |= suboptimal,
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => need_recreate = true,
                Err(e) => panic!("queue_present: {e:?}"),
            }
        }

        frame_no += 1;
        stat_frames += 1;
        if stat_t.elapsed() >= Duration::from_secs(1) {
            let dt = stat_t.elapsed().as_secs_f64();
            println!("{:>6} frames  {:>7.1} fps  {:>6.3} ms/frame", frame_no, stat_frames as f64 / dt, dt * 1e3 / stat_frames as f64);
            stat_t = Instant::now();
            stat_frames = 0;
        }
    }

    // ---- shutdown ---------------------------------------------------------------------------
    unsafe { gpu.device.device_wait_idle().unwrap() };
    if let (Some(cap), Some(path)) = (&capture, &opts.capture) {
        unsafe {
            let ptr = gpu.device.map_memory(cap.memory, 0, cap.size, vk::MemoryMapFlags::empty()).unwrap() as *const u8;
            let bgra = std::slice::from_raw_parts(ptr, cap.size as usize);
            let swap_rb = matches!(sc.format, vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM);
            let rgba: Vec<u8> = bgra.chunks_exact(4).flat_map(|p| if swap_rb { [p[2], p[1], p[0], 255] } else { [p[0], p[1], p[2], 255] }).collect();
            png::write_rgba(path, sc.extent.width, sc.extent.height, &rgba).expect("write png");
            gpu.device.unmap_memory(cap.memory);
            println!("captured last frame to {}", path.display());
        }
    }
    unsafe {
        if let Some(cap) = capture.take() {
            gpu.device.destroy_buffer(cap.buffer, None);
            gpu.device.free_memory(cap.memory, None);
        }
        gpu.device.destroy_pipeline(pipe.pipeline, None);
        gpu.device.destroy_pipeline_layout(pipe.layout, None);
        gpu.destroy_swapchain(&sc);
        for f in &gpu.frames {
            gpu.device.destroy_semaphore(f.image_ready, None);
            gpu.device.destroy_fence(f.fence, None);
        }
        gpu.device.destroy_command_pool(gpu.pool, None);
        gpu.device.destroy_device(None);
        gpu.surface_fn.destroy_surface(gpu.surface, None);
        if let Some((f, m)) = &gpu.debug {
            f.destroy_debug_utils_messenger(*m, None);
        }
        gpu.instance.destroy_instance(None);
    }
    let (e, w) = (VALIDATION_ERRORS.load(Ordering::Relaxed), VALIDATION_WARNINGS.load(Ordering::Relaxed));
    println!("frames: {frame_no}, reloads: {reloads}, validation: {e} errors, {w} warnings (queue family {})", gpu.queue_family);
    std::process::exit(if e == 0 { 0 } else { 1 });
}
