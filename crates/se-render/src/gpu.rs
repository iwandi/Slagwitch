//! Vulkan instance and device (spec 07 §2, §8): ash, validation layers on request, the required
//! 1.3 feature set plus `VK_EXT_mesh_shader`, and a few large allocations (no general allocator).
use crate::win32;
use ash::vk;
use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

static VALIDATION_ERRORS: AtomicU32 = AtomicU32::new(0);
static VALIDATION_WARNINGS: AtomicU32 = AtomicU32::new(0);

/// Validation-layer errors and warnings reported so far in this process.
pub fn validation_counts() -> (u32, u32) {
    (VALIDATION_ERRORS.load(Ordering::Relaxed), VALIDATION_WARNINGS.load(Ordering::Relaxed))
}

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

/// Where buffer memory lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mem {
    /// Device-local, not mapped.
    Device,
    /// Mapped, written by the CPU, read by the GPU: device-local host-visible (resizable BAR)
    /// when the heap allows, host memory otherwise.
    Upload,
    /// Mapped host memory the GPU writes and the CPU reads.
    Readback,
}

pub struct Buffer {
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub size: u64,
    /// Mapped pointer (null for `Mem::Device`).
    pub ptr: *mut u8,
    /// Memory is device-local (for `Mem::Upload`: resizable BAR).
    pub device_local: bool,
}

pub struct Image {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub extent: vk::Extent2D,
}

pub struct Gpu {
    _entry: ash::Entry,
    pub instance: ash::Instance,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    pub surface_fn: ash::khr::surface::Instance,
    pub surface: vk::SurfaceKHR,
    pub pdev: vk::PhysicalDevice,
    pub device: ash::Device,
    pub swapchain_fn: Option<ash::khr::swapchain::Device>,
    pub mesh_fn: ash::ext::mesh_shader::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub pool: vk::CommandPool,
    pub mem_props: vk::PhysicalDeviceMemoryProperties,
    pub name: String,
    pub validation: bool,
    pub timestamp_period: f32,
}

impl Gpu {
    /// Creates the device; with a window also its surface (graphics + present queue).
    pub fn new(window: Option<&win32::Window>, validation: bool) -> Result<Gpu, String> {
        unsafe {
            let entry = ash::Entry::linked();
            let app =
                vk::ApplicationInfo::default().application_name(c"slang-eng").engine_name(c"slang-eng").api_version(vk::API_VERSION_1_3);
            let layer = c"VK_LAYER_KHRONOS_validation";
            let have_layer = entry
                .enumerate_instance_layer_properties()
                .unwrap_or_default()
                .iter()
                .any(|l| l.layer_name_as_c_str().map(|n| n == layer).unwrap_or(false));
            let validation = validation && have_layer;
            let layers = if validation { vec![layer.as_ptr()] } else { vec![] };
            let mut exts = Vec::new();
            if window.is_some() {
                exts.extend([ash::khr::surface::NAME.as_ptr(), ash::khr::win32_surface::NAME.as_ptr()]);
            }
            if validation {
                exts.push(ash::ext::debug_utils::NAME.as_ptr());
            }
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&exts),
                    None,
                )
                .map_err(|e| format!("vkCreateInstance: {e:?}"))?;
            let debug = validation.then(|| {
                let f = ash::ext::debug_utils::Instance::new(&entry, &instance);
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING)
                    .message_type(
                        vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                            | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                            | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                    )
                    .pfn_user_callback(Some(debug_callback));
                let m = f.create_debug_utils_messenger(&info, None).expect("debug messenger");
                (f, m)
            });
            let surface_fn = ash::khr::surface::Instance::new(&entry, &instance);
            let surface = match window {
                Some(w) => ash::khr::win32_surface::Instance::new(&entry, &instance)
                    .create_win32_surface(&vk::Win32SurfaceCreateInfoKHR::default().hinstance(w.hinstance).hwnd(w.hwnd), None)
                    .map_err(|e| format!("create_win32_surface: {e:?}"))?,
                None => vk::SurfaceKHR::null(),
            };

            // a device with mesh shaders and a graphics (+ present) queue; discrete preferred
            let mut best = None;
            for pd in instance.enumerate_physical_devices().map_err(|e| format!("{e:?}"))? {
                let props = instance.get_physical_device_properties(pd);
                let has_mesh = instance
                    .enumerate_device_extension_properties(pd)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| e.extension_name_as_c_str().map(|c| c == ash::ext::mesh_shader::NAME).unwrap_or(false));
                if !has_mesh || props.api_version < vk::API_VERSION_1_3 {
                    continue;
                }
                let qf = instance.get_physical_device_queue_family_properties(pd).iter().enumerate().position(|(i, q)| {
                    q.queue_flags.contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                        && (surface == vk::SurfaceKHR::null()
                            || surface_fn.get_physical_device_surface_support(pd, i as u32, surface).unwrap_or(false))
                });
                if let Some(qf) = qf {
                    let score = if props.device_type == vk::PhysicalDeviceType::DISCRETE_GPU { 2 } else { 1 };
                    if best.as_ref().is_none_or(|(s, _, _, _)| score > *s) {
                        best = Some((score, pd, qf as u32, props));
                    }
                }
            }
            let Some((_, pdev, queue_family, props)) = best else {
                instance.destroy_instance(None);
                return Err("no Vulkan 1.3 device with VK_EXT_mesh_shader and a graphics queue".into());
            };
            let name = props.device_name_as_c_str().unwrap_or(c"?").to_string_lossy().into_owned();

            let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default();
            let mut f11 = vk::PhysicalDeviceVulkan11Features::default();
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
            let mut f2 =
                vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13).push_next(&mut mesh);
            instance.get_physical_device_features2(pdev, &mut f2);
            let core = f2.features;
            let need = [
                ("meshShader", mesh.mesh_shader),
                ("scalarBlockLayout", f12.scalar_block_layout),
                ("timelineSemaphore", f12.timeline_semaphore),
                ("storageBuffer8BitAccess", f12.storage_buffer8_bit_access),
                ("storageBuffer16BitAccess", f11.storage_buffer16_bit_access),
                ("shaderDrawParameters", f11.shader_draw_parameters),
                ("shaderDemoteToHelperInvocation", f13.shader_demote_to_helper_invocation),
                ("dynamicRendering", f13.dynamic_rendering),
                ("synchronization2", f13.synchronization2),
                ("maintenance4", f13.maintenance4),
                ("shaderInt64", core.shader_int64),
                // bindless textures (spec 07 §2, 11 §4)
                ("runtimeDescriptorArray", f12.runtime_descriptor_array),
                ("descriptorBindingPartiallyBound", f12.descriptor_binding_partially_bound),
                ("shaderSampledImageArrayNonUniformIndexing", f12.shader_sampled_image_array_non_uniform_indexing),
            ];
            let missing: Vec<&str> = need.iter().filter(|(_, v)| *v != vk::TRUE).map(|(n, _)| *n).collect();
            if !missing.is_empty() {
                instance.destroy_instance(None);
                return Err(format!("{name}: missing device features {missing:?}"));
            }

            let mut mesh = vk::PhysicalDeviceMeshShaderFeaturesEXT::default().mesh_shader(true);
            let mut f11 = vk::PhysicalDeviceVulkan11Features::default().storage_buffer16_bit_access(true).shader_draw_parameters(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default()
                .scalar_block_layout(true)
                .timeline_semaphore(true)
                .storage_buffer8_bit_access(true)
                .runtime_descriptor_array(true)
                .descriptor_binding_partially_bound(true)
                .shader_sampled_image_array_non_uniform_indexing(true)
                .buffer_device_address(f12.buffer_device_address == vk::TRUE);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true)
                .maintenance4(true)
                .shader_demote_to_helper_invocation(true);
            let mut f2 = vk::PhysicalDeviceFeatures2::default()
                .features(vk::PhysicalDeviceFeatures::default().shader_int64(true))
                .push_next(&mut f11)
                .push_next(&mut f12)
                .push_next(&mut f13)
                .push_next(&mut mesh);
            let prio = [1.0f32];
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(queue_family).queue_priorities(&prio)];
            let mut dev_exts = vec![ash::ext::mesh_shader::NAME.as_ptr()];
            if window.is_some() {
                dev_exts.push(ash::khr::swapchain::NAME.as_ptr());
            }
            let device = instance
                .create_device(
                    pdev,
                    &vk::DeviceCreateInfo::default().queue_create_infos(&queues).enabled_extension_names(&dev_exts).push_next(&mut f2),
                    None,
                )
                .map_err(|e| format!("vkCreateDevice: {e:?}"))?;
            let queue = device.get_device_queue(queue_family, 0);
            let swapchain_fn = window.map(|_| ash::khr::swapchain::Device::new(&instance, &device));
            let mesh_fn = ash::ext::mesh_shader::Device::new(&instance, &device);
            let pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(queue_family)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(|e| format!("{e:?}"))?;
            let mem_props = instance.get_physical_device_memory_properties(pdev);
            Ok(Gpu {
                _entry: entry,
                instance,
                debug,
                surface_fn,
                surface,
                pdev,
                device,
                swapchain_fn,
                mesh_fn,
                queue,
                queue_family,
                pool,
                mem_props,
                name,
                validation,
                timestamp_period: props.limits.timestamp_period,
            })
        }
    }

    fn memory_type(&self, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
        (0..self.mem_props.memory_type_count)
            .find(|&i| bits & (1 << i) != 0 && self.mem_props.memory_types[i as usize].property_flags.contains(want))
    }

    pub fn buffer(&self, size: u64, usage: vk::BufferUsageFlags, mem: Mem) -> Result<Buffer, String> {
        use vk::MemoryPropertyFlags as M;
        let size = size.max(16);
        unsafe {
            let buffer =
                self.device.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage), None).map_err(|e| format!("{e:?}"))?;
            let req = self.device.get_buffer_memory_requirements(buffer);
            let wants: &[M] = match mem {
                Mem::Device => &[M::DEVICE_LOCAL],
                Mem::Upload => &[M::DEVICE_LOCAL | M::HOST_VISIBLE | M::HOST_COHERENT, M::HOST_VISIBLE | M::HOST_COHERENT],
                Mem::Readback => &[M::HOST_VISIBLE | M::HOST_COHERENT | M::HOST_CACHED, M::HOST_VISIBLE | M::HOST_COHERENT],
            };
            let mut last = String::from("no memory type");
            for &want in wants {
                let Some(ty) = self.memory_type(req.memory_type_bits, want) else { continue };
                match self.device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None)
                {
                    Ok(memory) => {
                        self.device.bind_buffer_memory(buffer, memory, 0).map_err(|e| format!("{e:?}"))?;
                        let ptr = if mem == Mem::Device {
                            std::ptr::null_mut()
                        } else {
                            self.device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()).map_err(|e| format!("{e:?}"))?
                                as *mut u8
                        };
                        let device_local = self.mem_props.memory_types[ty as usize].property_flags.contains(M::DEVICE_LOCAL);
                        return Ok(Buffer { buffer, memory, size, ptr, device_local });
                    }
                    Err(e) => last = format!("{e:?}"),
                }
            }
            self.device.destroy_buffer(buffer, None);
            Err(format!("buffer of {size} bytes ({mem:?}): {last}"))
        }
    }

    pub fn destroy_buffer(&self, b: &Buffer) {
        unsafe {
            self.device.destroy_buffer(b.buffer, None);
            self.device.free_memory(b.memory, None);
        }
    }

    pub fn image(
        &self,
        extent: vk::Extent2D,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        aspect: vk::ImageAspectFlags,
    ) -> Result<Image, String> {
        unsafe {
            let image = self
                .device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D { width: extent.width, height: extent.height, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage),
                    None,
                )
                .map_err(|e| format!("{e:?}"))?;
            let req = self.device.get_image_memory_requirements(image);
            let ty = self.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL).ok_or("no device memory for image")?;
            let memory = self
                .device
                .allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty), None)
                .map_err(|e| format!("{e:?}"))?;
            self.device.bind_image_memory(image, memory, 0).map_err(|e| format!("{e:?}"))?;
            let view = self
                .device
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(range(aspect)),
                    None,
                )
                .map_err(|e| format!("{e:?}"))?;
            Ok(Image { image, memory, view, format, extent })
        }
    }

    /// A sampled 2D image holding `rgba` (rows top to bottom), uploaded through a staging buffer
    /// and left in SHADER_READ_ONLY_OPTIMAL. Waits for the copy.
    pub fn sampled_image(&self, extent: vk::Extent2D, format: vk::Format, rgba: &[u8]) -> Result<Image, String> {
        let img =
            self.image(extent, format, vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST, vk::ImageAspectFlags::COLOR)?;
        self.upload_image(&img, rgba)?;
        Ok(img)
    }

    /// Replaces the pixels of a sampled image (same size), waiting for the copy. The GPU must not
    /// be reading the image.
    pub fn upload_image(&self, img: &Image, rgba: &[u8]) -> Result<(), String> {
        use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
        let staging = self.buffer(rgba.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC, Mem::Upload)?;
        unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), staging.ptr, rgba.len()) };
        let color = vk::ImageAspectFlags::COLOR;
        let r = self.one_shot(|cmd| unsafe {
            barrier(
                &self.device,
                cmd,
                img.image,
                color,
                (L::UNDEFINED, S::NONE, A::NONE),
                (L::TRANSFER_DST_OPTIMAL, S::COPY, A::TRANSFER_WRITE),
            );
            let region = vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers { aspect_mask: color, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                .image_extent(vk::Extent3D { width: img.extent.width, height: img.extent.height, depth: 1 });
            self.device.cmd_copy_buffer_to_image(cmd, staging.buffer, img.image, L::TRANSFER_DST_OPTIMAL, &[region]);
            barrier(
                &self.device,
                cmd,
                img.image,
                color,
                (L::TRANSFER_DST_OPTIMAL, S::COPY, A::TRANSFER_WRITE),
                (L::SHADER_READ_ONLY_OPTIMAL, S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ),
            );
        });
        self.destroy_buffer(&staging);
        r
    }

    pub fn destroy_image(&self, i: &Image) {
        unsafe {
            self.device.destroy_image_view(i.view, None);
            self.device.destroy_image(i.image, None);
            self.device.free_memory(i.memory, None);
        }
    }

    /// Records and submits `f` once, waiting for it to finish (setup copies).
    pub fn one_shot(&self, f: impl FnOnce(vk::CommandBuffer)) -> Result<(), String> {
        unsafe {
            let cmd = self
                .device
                .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(self.pool).command_buffer_count(1))
                .map_err(|e| format!("{e:?}"))?[0];
            self.device
                .begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .unwrap();
            f(cmd);
            self.device.end_command_buffer(cmd).unwrap();
            let cmds = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
            self.device
                .queue_submit2(self.queue, &[vk::SubmitInfo2::default().command_buffer_infos(&cmds)], vk::Fence::null())
                .map_err(|e| format!("{e:?}"))?;
            self.device.queue_wait_idle(self.queue).map_err(|e| format!("{e:?}"))?;
            self.device.free_command_buffers(self.pool, &[cmd]);
        }
        Ok(())
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.device_wait_idle();
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            if self.surface != vk::SurfaceKHR::null() {
                self.surface_fn.destroy_surface(self.surface, None);
            }
            if let Some((f, m)) = &self.debug {
                f.destroy_debug_utils_messenger(*m, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

pub fn range(aspect: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: 1 }
}

/// Image layout transition with synchronization2 masks.
pub fn barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    from: (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2),
    to: (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2),
) {
    let b = [vk::ImageMemoryBarrier2::default()
        .old_layout(from.0)
        .src_stage_mask(from.1)
        .src_access_mask(from.2)
        .new_layout(to.0)
        .dst_stage_mask(to.1)
        .dst_access_mask(to.2)
        .image(image)
        .subresource_range(range(aspect))];
    unsafe { d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
}

/// Global memory barrier.
pub fn memory_barrier(
    d: &ash::Device,
    cmd: vk::CommandBuffer,
    src: (vk::PipelineStageFlags2, vk::AccessFlags2),
    dst: (vk::PipelineStageFlags2, vk::AccessFlags2),
) {
    let b = [vk::MemoryBarrier2::default().src_stage_mask(src.0).src_access_mask(src.1).dst_stage_mask(dst.0).dst_access_mask(dst.1)];
    unsafe { d.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&b)) };
}
