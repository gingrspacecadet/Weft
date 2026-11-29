//! Vulkan 1.1 backend with descriptor indexing, which phones have too: render passes, bindless
//! sampled images, a descriptor set for each draw's buffers. Draws many at once and with a count
//! a shader wrote where the GPU can, one by one and compacted where it can't.

mod compat;

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::mem::ManuallyDrop;

use ash::{ext, khr, vk};
use gpu_allocator::MemoryLocation;
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc};
use weft_render::*;

const FRAMES: usize = 2;
/// Set 0 has the textures, 1 each draw's buffers, this one the samplers.
const SAMPLER_SET: u32 = 2;
/// Timestamp queries per frame: start, after uploads, marks, end.
const MAX_MARKS: u32 = 16;
const DEPTH_FORMAT: vk::Format = vk::Format::D32_SFLOAT;

#[repr(C, align(16))]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct TextureInfo {
    layer: u32,
    pool: u32,
    scale: [f32; 2],
    max_lod: u32,
    extent: u32,
    padding: [u32; 2],
}

impl TextureInfo {
    fn blank() -> Self {
        Self { layer: 0, pool: 0, scale: [1.0 / 32.0; 2], max_lod: 0, extent: 32, padding: [0; 2] }
    }
}

struct Buffer {
    raw: vk::Buffer,
    alloc: Allocation,
    size: u64,
}

struct Texture {
    image: vk::Image,
    view: vk::ImageView,
    /// None when the image belongs to a compatibility texture-array pool.
    alloc: Option<Allocation>,
    desc: TextureDesc,
    layout: vk::ImageLayout,
    /// Logical texture ID, or `u32::MAX` for depth.
    index: u32,
    /// Pool and array layer in compatibility mode; None for standalone/modern images.
    pool: Option<usize>,
    layer: u32,
    format: vk::Format,
    render: Option<RenderTarget>,
}

struct RenderTarget {
    image: vk::Image,
    view: vk::ImageView,
    alloc: Allocation,
    layout: vk::ImageLayout,
}

struct TexturePool {
    image: vk::Image,
    view: vk::ImageView,
    alloc: Allocation,
    bucket: u32,
    mips: u32,
    free_layers: Vec<u32>,
}

struct Pipeline {
    raw: vk::Pipeline,
    layout: vk::PipelineLayout,
    set_layout: vk::DescriptorSetLayout,
    bind_point: vk::PipelineBindPoint,
    buffers: Vec<(u32, vk::DescriptorType)>,
}

enum Deferred {
    Buffer(vk::Buffer, Allocation),
    Texture(vk::Image, vk::ImageView, Allocation, u32),
    TextureLayer(usize, u32, vk::ImageView, u32, Option<RenderTarget>),
    Pipeline(vk::Pipeline, vk::PipelineLayout, vk::DescriptorSetLayout),
}

/// Upload memory of one frame slot: a list of chunks filled in order. When a chunk is full the
/// next one is used (made if needed) instead of growing and copying: reading back mapped upload
/// memory is very slow (write-combined), a 100 MB copy took half a second.
struct Staging {
    chunks: Vec<(vk::Buffer, Allocation, u64)>,
    current: usize,
    used: u64,
}

struct Frame {
    pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    acquired: vk::Semaphore,
    fence: vk::Fence,
    staging: Staging,
    deferred: Vec<Deferred>,
    /// Sets for the buffers of draws, all freed at once when the slot comes round; a new pool
    /// when the last is full.
    set_pools: Vec<vk::DescriptorPool>,
    set_pool: usize,
    framebuffers: Vec<vk::Framebuffer>,
    /// Compacted draw records, where draws with a count don't work: (buffer, size).
    compacted: Option<(BufferId, u64)>,
    waited: bool,
    /// Timestamps written by the frame now in flight in this slot.
    marks: u32,
}

/// What makes render passes differ: the color format and how each attachment starts.
type PassKey = (Option<(vk::Format, vk::AttachmentLoadOp)>, Option<vk::AttachmentLoadOp>);

enum Upload {
    Buffer { src: (u32, u64), dst: u32, offset: u64, size: u64 },
    Texture { src: (u32, u64), dst: u32, mip: u32 },
    TextureInfo { src: (u32, u64), index: u32 },
    InitTexture(u32),
}

struct Swapchain {
    raw: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    views: Vec<vk::ImageView>,
    rendered: Vec<vk::Semaphore>,
    layouts: Vec<vk::ImageLayout>,
    format: vk::Format,
    extent: vk::Extent2D,
    mode: vk::PresentModeKHR,
    transform: vk::SurfaceTransformFlagsKHR,
}

pub struct VulkanBackend {
    _entry: ash::Entry,
    instance: ash::Instance,
    debug: Option<(ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    surface_fn: khr::surface::Instance,
    surface: vk::SurfaceKHR,
    pdev: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    swapchain_fn: khr::swapchain::Device,
    /// Draws with a count a shader wrote; without them, `compaction` zeroes the records past it.
    draw_count_fn: Option<khr::draw_indirect_count::Device>,
    compaction: Option<PipelineId>,
    /// Several indirect draws in one call.
    multi_draw: bool,
    passes: HashMap<PassKey, vk::RenderPass>,
    /// Compiled pipelines, kept in `cache_file` between runs; `cache_dirty` once one was added.
    pipeline_cache: vk::PipelineCache,
    cache_file: Option<std::path::PathBuf>,
    cache_dirty: bool,
    /// `precompile`'s threads, how many are still at it, and whether one finished since the
    /// cache was last written.
    compile_threads: Vec<std::thread::JoinHandle<()>>,
    compiling: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    compiled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    allocator: ManuallyDrop<Allocator>,
    /// False on modern devices; true when fixed texture-array pools replace bindless descriptors.
    compat: bool,
    queue_family: u32,
    compat_surface_format: vk::Format,
    max_image_array_layers: u32,
    texture_pools: Vec<Option<TexturePool>>,
    texture_info_buffer: vk::Buffer,
    texture_info_alloc: Option<Allocation>,
    blank_image: vk::Image,
    blank_alloc: Option<Allocation>,
    swapchain: Option<Swapchain>,
    frames: Vec<Frame>,
    slot: usize,
    image_index: Option<u32>,
    want_size: (u32, u32),
    vsync: bool,
    dirty_swapchain: bool,
    /// Drawn upright on a turned phone: Android calls every frame suboptimal then, which is no
    /// reason to make the swapchain again (resizes still come as out of date and `resize`).
    turned: bool,
    buffers: Slab<Buffer>,
    textures: Slab<Texture>,
    pipelines: Slab<Pipeline>,
    uploads: Vec<Upload>,
    global_layout: vk::DescriptorSetLayout,
    global_pool: vk::DescriptorPool,
    global_set: vk::DescriptorSet,
    sampler_layout: vk::DescriptorSetLayout,
    sampler_pool: vk::DescriptorPool,
    sampler_set: vk::DescriptorSet,
    samplers: [vk::Sampler; 4],
    free_tex: Vec<u32>,
    next_tex: u32,
    /// What a freed texture's slot shows until it is taken again: whoever still has its number
    /// samples nothing rather than freed memory (a lost device on Intel, garbage elsewhere).
    blank_view: vk::ImageView,
    blank_info: TextureInfo,
    capture_requested: bool,
    capture: Option<(vk::Buffer, Allocation, u32, u32, vk::Format)>,
    device_name: String,
    queries: vk::QueryPool,
    ts_period: f32,
    gpu_times: Vec<f32>,
}

// Raw Vulkan handles are plain integers/pointers that may be used from any thread as long as access
// is externally synchronized, which `&mut self` guarantees.
unsafe impl Send for VulkanBackend {}

unsafe extern "system" fn debug_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _ty: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _user: *mut c_void,
) -> vk::Bool32 {
    let msg = unsafe { (*data).message_as_c_str() }
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) {
        log::error!(target: "vulkan", "{msg}");
    } else if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING) {
        log::warn!(target: "vulkan", "{msg}");
    } else {
        log::debug!(target: "vulkan", "{msg}");
    }
    vk::FALSE
}

fn err<E: std::fmt::Debug>(what: &str) -> impl FnOnce(E) -> Error + '_ {
    move |e| Error(format!("{what}: {e:?}"))
}

/// The system's Vulkan loader. macOS has none of its own: a release carries MoltenVK beside the
/// game, which stands in for the loader and goes first, since a loader found without a driver
/// fails only later. Built from source, the loader is also looked for by path, as Homebrew's
/// prefix is not searched.
unsafe fn load_vulkan() -> Result<ash::Entry, Error> {
    if cfg!(target_os = "macos") {
        let beside = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("libMoltenVK.dylib")));
        if let Some(path) = beside.filter(|p| p.is_file()) {
            match unsafe { ash::Entry::load_from(&path) } {
                Ok(entry) => return Ok(entry),
                Err(e) => log::warn!("{}: {e:?}", path.display()),
            }
        }
    }
    let first = match unsafe { ash::Entry::load() } {
        Ok(entry) => return Ok(entry),
        Err(e) => e,
    };
    if cfg!(target_os = "macos") {
        for dir in ["", "/opt/homebrew/lib/", "/usr/local/lib/"] {
            for lib in ["libvulkan.1.dylib", "libvulkan.dylib", "libMoltenVK.dylib"] {
                if let Ok(entry) = unsafe { ash::Entry::load_from(format!("{dir}{lib}")) } {
                    return Ok(entry);
                }
            }
        }
        return Err(Error(format!("loading Vulkan: {first:?}. On macOS it comes from MoltenVK: brew install molten-vk vulkan-loader")));
    }
    Err(Error(format!("loading Vulkan: {first:?}")))
}

impl VulkanBackend {
    pub fn new(desc: &BackendDesc) -> Result<VulkanBackend, Error> {
        unsafe { Self::create(desc) }
    }

    unsafe fn create(desc: &BackendDesc) -> Result<VulkanBackend, Error> {
        unsafe {
            let entry = load_vulkan()?;
            let display = desc
                .window
                .display_handle()
                .map_err(err("display handle"))?
                .as_raw();
            let window = desc
                .window
                .window_handle()
                .map_err(err("window handle"))?
                .as_raw();

            let mut exts: Vec<*const c_char> = ash_window::enumerate_required_extensions(display)
                .map_err(err("surface extensions"))?
                .to_vec();
            let mut layers: Vec<*const c_char> = Vec::new();
            let validation = c"VK_LAYER_KHRONOS_validation";
            let debug = desc.debug
                && entry
                    .enumerate_instance_layer_properties()
                    .unwrap_or_default()
                    .iter()
                    .any(|l| l.layer_name_as_c_str() == Ok(validation));
            if debug {
                layers.push(validation.as_ptr());
                exts.push(ext::debug_utils::NAME.as_ptr());
            } else if desc.debug {
                log::warn!("validation layer requested but not installed");
            }

            // MoltenVK is a portability driver: the loader hides those unless asked to list them.
            let portability = cfg!(target_os = "macos")
                && entry
                    .enumerate_instance_extension_properties(None)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| e.extension_name_as_c_str() == Ok(khr::portability_enumeration::NAME));
            if portability {
                exts.push(khr::portability_enumeration::NAME.as_ptr());
            }
            let app = vk::ApplicationInfo::default()
                .application_name(c"Weft")
                .engine_name(c"Weft")
                .api_version(vk::API_VERSION_1_1);
            let instance = entry
                .create_instance(
                    &vk::InstanceCreateInfo::default()
                        .flags(if portability {
                            vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR
                        } else {
                            vk::InstanceCreateFlags::empty()
                        })
                        .application_info(&app)
                        .enabled_extension_names(&exts)
                        .enabled_layer_names(&layers),
                    None,
                )
                .map_err(err("vkCreateInstance"))?;

            let debug = if debug {
                let f = ext::debug_utils::Instance::new(&entry, &instance);
                let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                    .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR | vk::DebugUtilsMessageSeverityFlagsEXT::WARNING)
                    .message_type(
                        vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                            | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                            | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
                    )
                    .pfn_user_callback(Some(debug_callback));
                let m = f
                    .create_debug_utils_messenger(&info, None)
                    .map_err(err("debug messenger"))?;
                Some((f, m))
            } else {
                None
            };

            let surface_fn = khr::surface::Instance::new(&entry, &instance);
            let surface = ash_window::create_surface(&entry, &instance, display, window, None).map_err(err("creating surface"))?;

            let mut best = None;
            for pdev in instance
                .enumerate_physical_devices()
                .map_err(err("enumerating GPUs"))?
            {
                let props = instance.get_physical_device_properties(pdev);
                if props.api_version < vk::API_VERSION_1_1 {
                    continue;
                }
                let families = instance.get_physical_device_queue_family_properties(pdev);
                let Some(qf) = families.iter().enumerate().position(|(i, f)| {
                    f.queue_flags
                        .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                        && surface_fn
                            .get_physical_device_surface_support(pdev, i as u32, surface)
                            .unwrap_or(false)
                }) else {
                    continue;
                };
                let score = match props.device_type {
                    vk::PhysicalDeviceType::DISCRETE_GPU => 3,
                    vk::PhysicalDeviceType::INTEGRATED_GPU => 2,
                    _ => 1,
                };
                if best.map_or(true, |(_, _, s)| score > s) {
                    best = Some((pdev, qf as u32, score));
                }
            }
            let (pdev, queue_family, _) = best.ok_or_else(|| Error("no Vulkan 1.1 GPU with presentation".into()))?;
            let props = instance.get_physical_device_properties(pdev);
            let device_name = props
                .device_name_as_c_str()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            log::info!("GPU: {device_name}");
            let available: Vec<_> = instance
                .enumerate_device_extension_properties(pdev)
                .unwrap_or_default()
                .iter()
                .filter_map(|e| e.extension_name_as_c_str().ok().map(|n| n.to_owned()))
                .collect();
            let has_ext = |name: &std::ffi::CStr| available.iter().any(|e| e.as_c_str() == name);
            let required = [khr::swapchain::NAME];
            let missing: Vec<_> = required
                .iter()
                .filter(|&&e| !has_ext(e))
                .map(|e| e.to_string_lossy())
                .collect();
            if !missing.is_empty() {
                return Err(Error(format!("{device_name} lacks what the game needs: {}", missing.join(", "))));
            }
            let indexing_api = has_ext(ext::descriptor_indexing::NAME);
            let images = if indexing_api {
                let mut indexing = vk::PhysicalDeviceDescriptorIndexingProperties::default();
                let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut indexing);
                instance.get_physical_device_properties2(pdev, &mut props2);
                indexing.max_per_stage_descriptor_update_after_bind_sampled_images
                    .min(indexing.max_descriptor_set_update_after_bind_sampled_images)
            } else {
                0
            };

            let mut has16 = vk::PhysicalDevice16BitStorageFeatures::default();
            let mut has_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();
            let mut has_scalar = vk::PhysicalDeviceScalarBlockLayoutFeatures::default();
            let mut has = vk::PhysicalDeviceFeatures2::default().push_next(&mut has16);
            if indexing_api {
                has = has.push_next(&mut has_indexing);
            }
            if has_ext(ext::scalar_block_layout::NAME) {
                has = has.push_next(&mut has_scalar);
            }
            instance.get_physical_device_features2(pdev, &mut has);
            let base = has.features;
            // Descriptor indexing is an optimisation, not a renderer requirement. Haswell's
            // Vulkan 1.1 driver has image arrays but not the non-uniform descriptor features.
            let bindless = indexing_api
                && images >= MAX_TEXTURES
                && has_indexing.runtime_descriptor_array != vk::FALSE
                && has_indexing.descriptor_binding_partially_bound != vk::FALSE
                && has_indexing.descriptor_binding_sampled_image_update_after_bind != vk::FALSE
                && has_indexing.shader_sampled_image_array_non_uniform_indexing != vk::FALSE
                && has_scalar.scalar_block_layout != vk::FALSE;
            let compat = !bindless;
            if compat {
                if props.limits.max_per_stage_descriptor_sampled_images < compat::POOL_COUNT as u32
                    || props.limits.max_descriptor_set_sampled_images < compat::POOL_COUNT as u32
                    || props.limits.max_image_array_layers < 1
                {
                    return Err(Error(format!("{device_name} lacks the descriptor or array-layer limits required by compatibility mode")));
                }
                log::info!("{device_name}: descriptor indexing unavailable; using Vulkan texture-array compatibility mode");
            }
            let missing: Vec<&str> = [
                ("drawIndirectFirstInstance", base.draw_indirect_first_instance),
            ]
            .into_iter()
            .filter(|f| f.1 == vk::FALSE)
            .map(|f| f.0)
            .collect();
            if !missing.is_empty() {
                return Err(Error(format!("{device_name} lacks what the game needs: {}", missing.join(", "))));
            }
            let multi_draw = base.multi_draw_indirect != vk::FALSE && props.limits.max_draw_indirect_count > 1;
            // Some drivers have the extension and still draw one at a time.
            let draw_count = multi_draw && has_ext(khr::draw_indirect_count::NAME);
            log::info!("multi-draw: {multi_draw}, draw counts: {draw_count}");

            let features = vk::PhysicalDeviceFeatures::default()
                .multi_draw_indirect(multi_draw)
                .draw_indirect_first_instance(true)
                .sampler_anisotropy(base.sampler_anisotropy != vk::FALSE)
                .shader_int16(base.shader_int16 != vk::FALSE);
            let mut f16 = vk::PhysicalDevice16BitStorageFeatures::default()
                .storage_buffer16_bit_access(has16.storage_buffer16_bit_access != vk::FALSE);
            // Texture slots are written while the frame before may still be drawing, which only
            // this makes legal; where it is missing, it was so before too.
            let unused_while_pending = has_indexing.descriptor_binding_update_unused_while_pending != vk::FALSE;
            let mut f_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default()
                .runtime_descriptor_array(true)
                .descriptor_binding_partially_bound(true)
                .descriptor_binding_sampled_image_update_after_bind(true)
                .descriptor_binding_update_unused_while_pending(unused_while_pending)
                .shader_sampled_image_array_non_uniform_indexing(true);
            let mut f_scalar = vk::PhysicalDeviceScalarBlockLayoutFeatures::default().scalar_block_layout(true);
            let mut f2 = vk::PhysicalDeviceFeatures2::default()
                .features(features)
                .push_next(&mut f16);
            if bindless {
                f2 = f2.push_next(&mut f_indexing).push_next(&mut f_scalar);
            }
            let mut dev_exts: Vec<_> = required.iter().map(|e| e.as_ptr()).collect();
            if bindless {
                dev_exts.push(ext::descriptor_indexing::NAME.as_ptr());
                dev_exts.push(ext::scalar_block_layout::NAME.as_ptr());
            }
            if draw_count {
                dev_exts.push(khr::draw_indirect_count::NAME.as_ptr());
            }
            // A driver that has this extension requires it to be enabled.
            if has_ext(khr::portability_subset::NAME) {
                dev_exts.push(khr::portability_subset::NAME.as_ptr());
            }
            let prio = [1.0];
            let qinfo = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(queue_family)
                .queue_priorities(&prio)];
            let device = instance
                .create_device(
                    pdev,
                    &vk::DeviceCreateInfo::default()
                        .queue_create_infos(&qinfo)
                        .enabled_extension_names(&dev_exts)
                        .push_next(&mut f2),
                    None,
                )
                .map_err(err("vkCreateDevice"))?;
            let queue = device.get_device_queue(queue_family, 0);

            let mut allocator = Allocator::new(&AllocatorCreateDesc {
                instance: instance.clone(),
                device: device.clone(),
                physical_device: pdev,
                debug_settings: Default::default(),
                buffer_device_address: false,
                allocation_sizes: Default::default(),
            })
            .map_err(err("GPU allocator"))?;

            let swapchain_fn = khr::swapchain::Device::new(&instance, &device);
            let draw_count_fn = draw_count.then(|| khr::draw_indirect_count::Device::new(&instance, &device));
            // The driver checks the data is its own and starts empty otherwise.
            let cache_file = desc.cache.map(|d| d.join("vulkan_pipelines.bin"));
            let cached = cache_file
                .as_ref()
                .and_then(|f| std::fs::read(f).ok())
                .unwrap_or_default();
            let pipeline_cache = device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&cached), None)
                .or_else(|_| device.create_pipeline_cache(&Default::default(), None))
                .map_err(err("pipeline cache"))?;

            let mut frames = Vec::new();
            for _ in 0..FRAMES {
                let pool = device
                    .create_command_pool(
                        &vk::CommandPoolCreateInfo::default()
                            .queue_family_index(queue_family)
                            .flags(vk::CommandPoolCreateFlags::TRANSIENT),
                        None,
                    )
                    .map_err(err("command pool"))?;
                let cmd = device
                    .allocate_command_buffers(
                        &vk::CommandBufferAllocateInfo::default()
                            .command_pool(pool)
                            .command_buffer_count(1),
                    )
                    .map_err(err("command buffer"))?[0];
                frames.push(Frame {
                    pool,
                    cmd,
                    acquired: device
                        .create_semaphore(&Default::default(), None)
                        .map_err(err("semaphore"))?,
                    fence: device
                        .create_fence(&vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED), None)
                        .map_err(err("fence"))?,
                    staging: Staging { chunks: Vec::new(), current: 0, used: 0 },
                    deferred: Vec::new(),
                    set_pools: Vec::new(),
                    set_pool: 0,
                    framebuffers: Vec::new(),
                    compacted: None,
                    waited: false,
                    marks: 0,
                });
            }

            let sampler_anisotropy = base.sampler_anisotropy != vk::FALSE;
            let sampler = |filter: vk::Filter, mode: vk::SamplerAddressMode, mips: bool| {
                // The filtered sampler gets anisotropy: block faces at grazing angles stay sharp.
                let aniso = sampler_anisotropy && filter == vk::Filter::LINEAR && mips;
                device.create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(filter)
                        .min_filter(filter)
                        .mipmap_mode(if mips { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST })
                        .address_mode_u(mode)
                        .address_mode_v(mode)
                        .address_mode_w(mode)
                        .anisotropy_enable(aniso)
                        .max_anisotropy(if aniso { 8.0 } else { 1.0 })
                        .max_lod(if mips { vk::LOD_CLAMP_NONE } else { 0.0 }),
                    None,
                )
            };
            let samplers = [
                sampler(vk::Filter::NEAREST, vk::SamplerAddressMode::CLAMP_TO_EDGE, false).map_err(err("sampler"))?,
                sampler(vk::Filter::LINEAR, vk::SamplerAddressMode::CLAMP_TO_EDGE, false).map_err(err("sampler"))?,
                sampler(vk::Filter::NEAREST, vk::SamplerAddressMode::CLAMP_TO_EDGE, true).map_err(err("sampler"))?,
                sampler(vk::Filter::LINEAR, vk::SamplerAddressMode::CLAMP_TO_EDGE, true).map_err(err("sampler"))?,
            ];

            let (global_layout, global_pool, global_set, blank_image, blank_view, blank_alloc, texture_info_buffer, texture_info_alloc) = if compat {
                // One valid 2D-array view fills every unused pool binding until that pool is made.
                let empty_image = device.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(vk::Format::R8G8B8A8_SRGB)
                        .extent(vk::Extent3D { width: 1, height: 1, depth: 1 })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST),
                    None,
                ).map_err(err("compatibility dummy image"))?;
                let req = device.get_image_memory_requirements(empty_image);
                let empty_alloc = allocator.allocate(&AllocationCreateDesc {
                    name: "compatibility dummy image",
                    requirements: req,
                    location: MemoryLocation::GpuOnly,
                    linear: false,
                    allocation_scheme: AllocationScheme::GpuAllocatorManaged,
                }).map_err(err("compatibility dummy image allocation"))?;
                device.bind_image_memory(empty_image, empty_alloc.memory(), empty_alloc.offset()).map_err(err("compatibility dummy image memory"))?;
                let empty_view = device.create_image_view(&vk::ImageViewCreateInfo::default()
                    .image(empty_image)
                    .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
                    .format(vk::Format::R8G8B8A8_SRGB)
                    .subresource_range(color_range(1)), None).map_err(err("compatibility dummy view"))?;
                let cmd_pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default()
                    .queue_family_index(queue_family).flags(vk::CommandPoolCreateFlags::TRANSIENT), None)
                    .map_err(err("compatibility dummy command pool"))?;
                let cmd = device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))
                    .map_err(err("compatibility dummy command buffer"))?[0];
                device.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                    .map_err(err("begin compatibility dummy clear"))?;
                let to_transfer = [vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(empty_image).subresource_range(color_range(1))];
                device.cmd_pipeline_barrier(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(), &[], &[], &to_transfer);
                device.cmd_clear_color_image(cmd, empty_image, vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &vk::ClearColorValue { float32: [0.0; 4] }, &[color_range(1)]);
                let to_sample = [vk::ImageMemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(empty_image).subresource_range(color_range(1))];
                device.cmd_pipeline_barrier(cmd, vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(), &[], &[], &to_sample);
                device.end_command_buffer(cmd).map_err(err("end compatibility dummy clear"))?;
                let cmds = [cmd];
                let submit = [vk::SubmitInfo::default().command_buffers(&cmds)];
                device.queue_submit(queue, &submit, vk::Fence::null()).map_err(err("submit compatibility dummy clear"))?;
                device.queue_wait_idle(queue).map_err(err("wait compatibility dummy clear"))?;
                device.destroy_command_pool(cmd_pool, None);
                let (info_buffer, info_alloc) = raw_buffer(
                    &device, &mut allocator, compat::INFO_COUNT as u64 * compat::INFO_BYTES as u64,
                    vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuOnly, "texture metadata",
                );
                let mut bindings: Vec<_> = (0..compat::POOL_COUNT as u32).map(|i| {
                    vk::DescriptorSetLayoutBinding::default().binding(i)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::ALL)
                }).collect();
                bindings.push(vk::DescriptorSetLayoutBinding::default()
                    .binding(compat::INFO_BINDING).descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1).stage_flags(vk::ShaderStageFlags::ALL));
                let layout = device.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                    .map_err(err("compatibility global set layout"))?;
                let sizes = [
                    vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: compat::POOL_COUNT as u32 },
                    vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 1 },
                ];
                let pool = device.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().pool_sizes(&sizes).max_sets(1), None)
                    .map_err(err("compatibility descriptor pool"))?;
                let layouts = [layout];
                let set = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts))
                    .map_err(err("compatibility global set"))?[0];
                let images = vec![vk::DescriptorImageInfo::default().image_view(empty_view).image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL); compat::POOL_COUNT];
                let mut writes: Vec<_> = images.iter().enumerate().map(|(i, info)| vk::WriteDescriptorSet::default()
                    .dst_set(set).dst_binding(i as u32).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(std::slice::from_ref(info))).collect();
                let buffer_info = [vk::DescriptorBufferInfo { buffer: info_buffer, offset: 0, range: (compat::INFO_COUNT as u64 * compat::INFO_BYTES as u64) }];
                writes.push(vk::WriteDescriptorSet::default().dst_set(set).dst_binding(compat::INFO_BINDING)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER).buffer_info(&buffer_info));
                device.update_descriptor_sets(&writes, &[]);
                (layout, pool, set, empty_image, empty_view, Some(empty_alloc), info_buffer, Some(info_alloc))
            } else {
                let mut flags = vk::DescriptorBindingFlags::PARTIALLY_BOUND | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND;
                if unused_while_pending { flags |= vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING; }
                let binding_flags = [flags];
                let bindings = [vk::DescriptorSetLayoutBinding::default().binding(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(MAX_TEXTURES)
                    .stage_flags(vk::ShaderStageFlags::ALL)];
                let mut flag_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
                let layout = device.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default()
                    .bindings(&bindings).flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
                    .push_next(&mut flag_info), None).map_err(err("global set layout"))?;
                let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLED_IMAGE, descriptor_count: MAX_TEXTURES }];
                let pool = device.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().pool_sizes(&sizes).max_sets(1)
                    .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND), None).map_err(err("descriptor pool"))?;
                let layouts = [layout];
                let set = device.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&layouts))
                    .map_err(err("global set"))?[0];
                (layout, pool, set, vk::Image::null(), vk::ImageView::null(), None, vk::Buffer::null(), None)
            };

            // The samplers, a set of their own (`SAMPLER_SET`): in the textures' set, Mali's driver
            // samples nothing through them. Fixed in the layout, as they never change.
            let sampler_bindings: Vec<_> = samplers
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(i as u32)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .stage_flags(vk::ShaderStageFlags::ALL)
                        .immutable_samplers(std::slice::from_ref(s))
                })
                .collect();
            let sampler_layout = device
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&sampler_bindings), None)
                .map_err(err("sampler set layout"))?;
            let sizes = [vk::DescriptorPoolSize { ty: vk::DescriptorType::SAMPLER, descriptor_count: samplers.len() as u32 }];
            let sampler_pool = device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .pool_sizes(&sizes)
                        .max_sets(1),
                    None,
                )
                .map_err(err("sampler pool"))?;
            let layouts = [sampler_layout];
            let sampler_set = device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(sampler_pool)
                        .set_layouts(&layouts),
                )
                .map_err(err("sampler set"))?[0];

            let queries = device
                .create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(MAX_MARKS * FRAMES as u32),
                    None,
                )
                .map_err(err("query pool"))?;
            let mut backend = VulkanBackend {
                _entry: entry,
                instance,
                debug,
                surface_fn,
                surface,
                pdev,
                device,
                queue,
                swapchain_fn,
                draw_count_fn,
                compaction: None,
                multi_draw,
                passes: HashMap::new(),
                pipeline_cache,
                cache_file,
                cache_dirty: false,
                compile_threads: Vec::new(),
                compiling: Default::default(),
                compiled: Default::default(),
                allocator: ManuallyDrop::new(allocator),
                compat,
                queue_family,
                compat_surface_format: vk::Format::R8G8B8A8_SRGB,
                max_image_array_layers: props.limits.max_image_array_layers,
                texture_pools: std::iter::repeat_with(|| None).take(compat::POOL_COUNT).collect(),
                texture_info_buffer,
                texture_info_alloc,
                blank_image,
                blank_alloc,
                swapchain: None,
                frames,
                slot: 0,
                image_index: None,
                want_size: (desc.width, desc.height),
                vsync: desc.vsync,
                dirty_swapchain: true,
                turned: false,
                buffers: Slab::default(),
                textures: Slab::default(),
                pipelines: Slab::default(),
                uploads: Vec::new(),
                global_layout,
                global_pool,
                global_set,
                sampler_layout,
                sampler_pool,
                sampler_set,
                samplers,
                free_tex: Vec::new(),
                next_tex: 0,
                blank_view,
                blank_info: TextureInfo::blank(),
                capture_requested: false,
                capture: None,
                device_name: device_name.clone(),
                queries,
                ts_period: props.limits.timestamp_period,
                gpu_times: Vec::new(),
            };
            backend.recreate_swapchain()?;
            if backend.compat {
                let surface_format = backend.swapchain.as_ref()
                    .ok_or_else(|| Error("compatibility renderer could not create a swapchain".into()))?.format;
                if !matches!(surface_format, vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB) {
                    return Err(Error(format!("{device_name} exposes no sRGB swapchain format for compatibility rendering")));
                }
                let format = backend.instance.get_physical_device_format_properties(backend.pdev, surface_format);
                let required = vk::FormatFeatureFlags::SAMPLED_IMAGE
                    | vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::TRANSFER_SRC
                    | vk::FormatFeatureFlags::TRANSFER_DST;
                if !format.optimal_tiling_features.contains(required) {
                    return Err(Error(format!("{device_name} cannot sample and render to the selected swapchain format {surface_format:?}")));
                }
                backend.compat_surface_format = surface_format;
            }
            let blank = backend.create_texture(
                &TextureDesc { width: 1, height: 1, mips: 1, format: Format::Rgba8Srgb, render_target: false },
                "freed slot",
            );
            backend.write_texture(blank, 0, &[0; 4]);
            if backend.compat {
                backend.update_texture_info(MAX_TEXTURES, backend.blank_info);
            }
            if !backend.compat {
                backend.blank_view = backend.textures.get(blank.0).view;
            }
            if backend.draw_count_fn.is_none() {
                let shader = Shader::from_wgsl("draw compaction", DRAW_COMPACTION).map_err(|e| Error(e.0))?;
                backend.compaction =
                    Some(backend.create_compute(&ComputeDesc { label: "draw compaction", shader: &shader, entry: "main" })?);
            }
            Ok(backend)
        }
    }

    unsafe fn recreate_swapchain(&mut self) -> Result<(), Error> {
        unsafe {
            let caps = self
                .surface_fn
                .get_physical_device_surface_capabilities(self.pdev, self.surface)
                .map_err(err("surface caps"))?;
            let extent = if caps.current_extent.width != u32::MAX {
                caps.current_extent
            } else {
                vk::Extent2D {
                    width: self
                        .want_size
                        .0
                        .clamp(caps.min_image_extent.width, caps.max_image_extent.width),
                    height: self
                        .want_size
                        .1
                        .clamp(caps.min_image_extent.height, caps.max_image_extent.height),
                }
            };
            // Drawn upright (`transform` below), the picture is the window's way round, whichever
            // way a phone held sideways gives its size.
            let upright = caps
                .supported_transforms
                .contains(vk::SurfaceTransformFlagsKHR::IDENTITY);
            let quarter = caps
                .current_transform
                .intersects(vk::SurfaceTransformFlagsKHR::ROTATE_90 | vk::SurfaceTransformFlagsKHR::ROTATE_270);
            let (w, h) = self.want_size;
            let extent = if upright && quarter && w > 0 && h > 0 && (w > h) != (extent.width > extent.height) {
                vk::Extent2D { width: extent.height, height: extent.width }
            } else {
                extent
            };
            if extent.width == 0 || extent.height == 0 {
                return Ok(());
            }
            self.device.device_wait_idle().ok();

            let formats = self
                .surface_fn
                .get_physical_device_surface_formats(self.pdev, self.surface)
                .map_err(err("surface formats"))?;
            let format = formats
                .iter()
                .find(|f| f.format == vk::Format::B8G8R8A8_SRGB && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
                .or_else(|| {
                    formats
                        .iter()
                        .find(|f| f.format == vk::Format::R8G8B8A8_SRGB)
                })
                .unwrap_or(&formats[0]);
            let modes = self
                .surface_fn
                .get_physical_device_surface_present_modes(self.pdev, self.surface)
                .map_err(err("present modes"))?;
            // Off is as many frames as come: mailbox caps them at the refresh rate on some drivers.
            use vk::PresentModeKHR as P;
            let want = if self.vsync { [P::FIFO; 2] } else { [P::IMMEDIATE, P::MAILBOX] };
            let mode = want
                .into_iter()
                .find(|m| modes.contains(m))
                .unwrap_or(P::FIFO);
            // Drawn upright: a phone held sideways has the compositor turn it, rather than the
            // picture coming out turned (`current_transform` there is a quarter turn).
            let transform = if upright { vk::SurfaceTransformFlagsKHR::IDENTITY } else { caps.current_transform };
            // Android's surfaces may offer only `INHERIT`.
            let alpha = [vk::CompositeAlphaFlagsKHR::OPAQUE, vk::CompositeAlphaFlagsKHR::INHERIT]
                .into_iter()
                .find(|&a| caps.supported_composite_alpha.contains(a))
                .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE);
            let mut count = caps.min_image_count + 1;
            if caps.max_image_count > 0 {
                count = count.min(caps.max_image_count);
            }
            // A resize to the size it already has: remaking it for nothing crashed Intel Arc's driver at start.
            if let Some(sc) = &self.swapchain
                && sc.extent == extent
                && sc.format == format.format
                && sc.mode == mode
                && sc.transform == transform
            {
                self.dirty_swapchain = false;
                return Ok(());
            }
            self.turned = transform != caps.current_transform;
            // Destroyed before the new one instead of handed over as `old_swapchain`: nothing is in flight after the wait above.
            if let Some(old) = self.swapchain.take() {
                self.destroy_swapchain(old);
            }
            let raw = self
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
                        .pre_transform(transform)
                        .composite_alpha(alpha)
                        .present_mode(mode)
                        .clipped(true),
                    None,
                )
                .map_err(err("vkCreateSwapchainKHR"))?;
            let images = self
                .swapchain_fn
                .get_swapchain_images(raw)
                .map_err(err("swapchain images"))?;
            let mut views = Vec::new();
            let mut rendered = Vec::new();
            for &image in &images {
                views.push(
                    self.device
                        .create_image_view(
                            &vk::ImageViewCreateInfo::default()
                                .image(image)
                                .view_type(vk::ImageViewType::TYPE_2D)
                                .format(format.format)
                                .subresource_range(color_range(1)),
                            None,
                        )
                        .map_err(err("swapchain view"))?,
                );
                rendered.push(
                    self.device
                        .create_semaphore(&Default::default(), None)
                        .map_err(err("semaphore"))?,
                );
            }
            log::info!(
                "swapchain {}x{} {:?} {:?}, {:?} on a {:?} screen",
                extent.width,
                extent.height,
                format.format,
                mode,
                transform,
                caps.current_transform
            );
            self.swapchain = Some(Swapchain {
                raw,
                layouts: vec![vk::ImageLayout::UNDEFINED; images.len()],
                images,
                views,
                rendered,
                format: format.format,
                extent,
                mode,
                transform,
            });
            self.dirty_swapchain = false;
            Ok(())
        }
    }

    unsafe fn destroy_swapchain(&mut self, sc: Swapchain) {
        unsafe {
            for v in sc.views {
                self.device.destroy_image_view(v, None);
            }
            for s in sc.rendered {
                self.device.destroy_semaphore(s, None);
            }
            self.swapchain_fn.destroy_swapchain(sc.raw, None);
        }
    }

    fn vk_format(&self, f: Format) -> vk::Format {
        if self.compat {
            return match f {
                Format::Depth32 => DEPTH_FORMAT,
                Format::Surface => self.swapchain.as_ref().map_or(vk::Format::B8G8R8A8_SRGB, |s| s.format),
                _ => self.compat_surface_format,
            };
        }
        match f {
            Format::Rgba8Srgb => vk::Format::R8G8B8A8_SRGB,
            Format::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
            Format::R8Unorm => vk::Format::R8_UNORM,
            Format::Rgba16Float => vk::Format::R16G16B16A16_SFLOAT,
            Format::Depth32 => DEPTH_FORMAT,
            Format::Surface => self
                .swapchain
                .as_ref()
                .map_or(vk::Format::B8G8R8A8_SRGB, |s| s.format),
        }
    }

    /// The slot's previous submission must be finished before its staging memory or command
    /// buffer is reused. Called lazily so uploads before `begin_frame` are safe too.
    fn ensure_slot_ready(&mut self) {
        let frame = &mut self.frames[self.slot];
        if frame.waited {
            return;
        }
        unsafe {
            self.device
                .wait_for_fences(&[frame.fence], true, u64::MAX)
                .ok();
        }
        frame.waited = true;
        frame.staging.current = 0;
        frame.staging.used = 0;
        if frame.marks > 1 {
            let mut ts = vec![0u64; frame.marks as usize];
            let first = self.slot as u32 * MAX_MARKS;
            if unsafe {
                self.device
                    .get_query_pool_results(self.queries, first, &mut ts, vk::QueryResultFlags::TYPE_64)
            }
            .is_ok()
            {
                let period = self.ts_period as f64 / 1e6;
                self.gpu_times = ts
                    .windows(2)
                    .map(|w| (w[1].saturating_sub(w[0]) as f64 * period) as f32)
                    .collect();
            }
        }
        for &pool in &frame.set_pools {
            unsafe {
                self.device
                    .reset_descriptor_pool(pool, vk::DescriptorPoolResetFlags::empty())
            }
            .ok();
        }
        frame.set_pool = 0;
        for f in frame.framebuffers.drain(..) {
            unsafe { self.device.destroy_framebuffer(f, None) };
        }
        let deferred = std::mem::take(&mut frame.deferred);
        for d in deferred {
            self.destroy_now(d);
        }
    }

    /// Makes the fixed-size texture array for one size bucket. Pools are allocated lazily: an
    /// unused bucket costs no device memory. Descriptor updates happen only after the queue is
    /// idle because compatibility descriptors deliberately do not use update-after-bind.
    fn create_compat_pool(&mut self, pool_index: usize, bucket: u32) -> Result<(), Error> {
        if self.texture_pools[pool_index].is_some() {
            return Ok(());
        }
        unsafe { self.device.device_wait_idle().map_err(err("waiting before texture-pool creation"))?; }
        let capacity = compat::pool_capacity(bucket, self.max_image_array_layers);
        let mips = bucket.trailing_zeros() + 1;
        let image = unsafe {
            self.device.create_image(&vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(self.compat_surface_format)
                .extent(vk::Extent3D { width: bucket, height: bucket, depth: 1 })
                .mip_levels(mips)
                .array_layers(capacity)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC), None)
        }.map_err(err("compatibility texture array"))?;
        let requirements = unsafe { self.device.get_image_memory_requirements(image) };
        let alloc = self.allocator.allocate(&AllocationCreateDesc {
            name: "compatibility texture array",
            requirements,
            location: MemoryLocation::GpuOnly,
            linear: false,
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
        }).map_err(err("compatibility texture array allocation"))?;
        unsafe { self.device.bind_image_memory(image, alloc.memory(), alloc.offset()).map_err(err("compatibility texture array memory"))?; }
        let command_pool = unsafe { self.device.create_command_pool(&vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.queue_family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT), None) }
            .map_err(err("compatibility pool command pool"))?;
        let command = unsafe { self.device.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)) }
            .map_err(err("compatibility pool command buffer"))?[0];
        unsafe {
            self.device.begin_command_buffer(command, &vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .map_err(err("begin compatibility pool transition"))?;
            let barrier = [vk::ImageMemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image).subresource_range(color_range_layers(mips, capacity))];
            self.device.cmd_pipeline_barrier(command, vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::ALL_COMMANDS, vk::DependencyFlags::empty(), &[], &[], &barrier);
            self.device.end_command_buffer(command).map_err(err("end compatibility pool transition"))?;
            let commands = [command];
            let submits = [vk::SubmitInfo::default().command_buffers(&commands)];
            self.device.queue_submit(self.queue, &submits, vk::Fence::null()).map_err(err("submit compatibility pool transition"))?;
            self.device.queue_wait_idle(self.queue).map_err(err("wait compatibility pool transition"))?;
            self.device.destroy_command_pool(command_pool, None);
        }
        let view = unsafe { self.device.create_image_view(&vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
            .format(self.compat_surface_format)
            .subresource_range(color_range_layers(mips, capacity)), None) }
            .map_err(err("compatibility texture array view"))?;
        let info = [vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL)];
        let write = [vk::WriteDescriptorSet::default().dst_set(self.global_set)
            .dst_binding(pool_index as u32).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&info)];
        unsafe { self.device.update_descriptor_sets(&write, &[]); }
        let free_layers = (0..capacity).rev().collect();
        self.texture_pools[pool_index] = Some(TexturePool { image, view, alloc, bucket, mips, free_layers });
        log::debug!(target: "vulkan", "compatibility texture pool {bucket}x{bucket}: {capacity} layers, {mips} mips");
        Ok(())
    }

    /// Render into a private image, then copy it into the sampled array layer at EndPass.
    /// This avoids a sampled-image view aliasing the active color attachment.
    fn create_compat_render_target(&mut self, desc: &TextureDesc, label: &str) -> Result<RenderTarget, Error> {
        let image = unsafe { self.device.create_image(&vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(self.compat_surface_format)
            .extent(vk::Extent3D { width: desc.width, height: desc.height, depth: 1 })
            .mip_levels(1).array_layers(1).samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC), None) }
            .map_err(err("compatibility render target"))?;
        let requirements = unsafe { self.device.get_image_memory_requirements(image) };
        let alloc = self.allocator.allocate(&AllocationCreateDesc {
            name: label, requirements, location: MemoryLocation::GpuOnly, linear: false,
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
        }).map_err(err("compatibility render target allocation"))?;
        unsafe { self.device.bind_image_memory(image, alloc.memory(), alloc.offset()).map_err(err("compatibility render target memory"))?; }
        let view = unsafe { self.device.create_image_view(&vk::ImageViewCreateInfo::default()
            .image(image).view_type(vk::ImageViewType::TYPE_2D).format(self.compat_surface_format)
            .subresource_range(color_range(1)), None) }
            .map_err(err("compatibility render target view"))?;
        Ok(RenderTarget { image, view, alloc, layout: vk::ImageLayout::UNDEFINED })
    }

    /// Make the completed render target visible through the fixed texture-array descriptor.
    unsafe fn copy_compat_render_target(&mut self, cmd: vk::CommandBuffer, id: u32) {
        let t = self.textures.get(id);
        let pool = t.pool.expect("compatibility render target is not pooled");
        let layer = t.layer;
        let image = t.image;
        let range = color_layer_range(self.texture_pools[pool].as_ref().unwrap().mips, layer);
        let (width, height) = (t.desc.width, t.desc.height);
        let render = t.render.as_ref().expect("compatibility render target has no attachment image");
        let render_image = render.image;
        let render_layout = render.layout;
        unsafe {
            self.barrier_image(cmd, render_image, color_range(1), render_layout, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
            self.barrier_image(cmd, image, range, vk::ImageLayout::GENERAL, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            let region = [vk::ImageCopy::default()
                .src_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                .dst_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: layer, layer_count: 1 })
                .extent(vk::Extent3D { width, height, depth: 1 })];
            self.device.cmd_copy_image(cmd, render_image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &region);
            self.barrier_image(cmd, image, range, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::GENERAL);
            self.barrier_image(cmd, render_image, color_range(1), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        }
        let t = self.textures.get_mut(id);
        t.layout = vk::ImageLayout::GENERAL;
        t.render.as_mut().unwrap().layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
    }

    fn update_texture_info(&mut self, index: u32, info: TextureInfo) {
        let src = self.stage(bytemuck::bytes_of(&info));
        self.uploads.push(Upload::TextureInfo { src, index });
    }

    /// Writes the compiled pipelines out, if any were added: once a frame at most, as a phone's
    /// app may be ended without notice.
    fn save_pipeline_cache(&mut self) {
        let added = std::mem::take(&mut self.cache_dirty)
            | self
                .compiled
                .swap(false, std::sync::atomic::Ordering::Relaxed);
        let Some(file) = self.cache_file.as_ref().filter(|_| added) else { return };
        let Ok(data) = (unsafe { self.device.get_pipeline_cache_data(self.pipeline_cache) }) else { return };
        let part = file.with_extension("part");
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&part, &data))
            .and_then(|_| std::fs::rename(&part, file));
        if let Err(e) = written {
            log::warn!("{}: {e}", file.display());
        }
    }

    /// A set of `layout` from this frame's pools.
    unsafe fn buffer_set(&mut self, layout: vk::DescriptorSetLayout) -> vk::DescriptorSet {
        let layouts = [layout];
        loop {
            let frame = &mut self.frames[self.slot];
            if frame.set_pool == frame.set_pools.len() {
                let sizes = [
                    vk::DescriptorPoolSize { ty: vk::DescriptorType::STORAGE_BUFFER, descriptor_count: 8192 },
                    vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: 1024 },
                ];
                let pool = unsafe {
                    self.device.create_descriptor_pool(
                        &vk::DescriptorPoolCreateInfo::default()
                            .pool_sizes(&sizes)
                            .max_sets(2048),
                        None,
                    )
                }
                .expect("descriptor pool");
                frame.set_pools.push(pool);
            }
            let info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(frame.set_pools[frame.set_pool])
                .set_layouts(&layouts);
            match unsafe { self.device.allocate_descriptor_sets(&info) } {
                Ok(sets) => return sets[0],
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => frame.set_pool += 1,
                Err(e) => panic!("allocating a descriptor set: {e:?}"),
            }
        }
    }

    /// Binds the buffers `bound` to pipeline `p`'s set 1, those of its bindings that have one.
    unsafe fn bind_buffers(&mut self, cmd: vk::CommandBuffer, p: u32, bound: &[(u32, vk::DescriptorBufferInfo)]) {
        let pl = self.pipelines.get(p);
        if pl.buffers.is_empty() {
            return;
        }
        let (layout, set_layout, bind_point) = (pl.layout, pl.set_layout, pl.bind_point);
        let set = unsafe { self.buffer_set(set_layout) };
        let pl = self.pipelines.get(p);
        let infos: Vec<_> = pl
            .buffers
            .iter()
            .filter_map(|&(b, ty)| bound.iter().find(|x| x.0 == b).map(|x| (b, ty, [x.1])))
            .collect();
        let writes: Vec<_> = infos
            .iter()
            .map(|(b, ty, info)| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(*b)
                    .descriptor_type(*ty)
                    .buffer_info(info)
            })
            .collect();
        unsafe {
            self.device.update_descriptor_sets(&writes, &[]);
            self.device
                .cmd_bind_descriptor_sets(cmd, bind_point, layout, 1, &[set], &[]);
        }
    }

    /// A render pass of these attachments, which stay in their attachment layouts throughout:
    /// barriers around the pass move them.
    fn render_pass(&mut self, key: PassKey) -> vk::RenderPass {
        if let Some(&p) = self.passes.get(&key) {
            return p;
        }
        let mut attachments = Vec::new();
        let mut color_ref = Vec::new();
        if let Some((format, load)) = key.0 {
            color_ref.push(vk::AttachmentReference { attachment: 0, layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL });
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(format)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(load)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
            );
        }
        let depth_ref =
            vk::AttachmentReference { attachment: attachments.len() as u32, layout: vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL };
        if let Some(load) = key.1 {
            attachments.push(
                vk::AttachmentDescription::default()
                    .format(DEPTH_FORMAT)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .load_op(load)
                    .store_op(vk::AttachmentStoreOp::STORE)
                    .stencil_load_op(vk::AttachmentLoadOp::DONT_CARE)
                    .stencil_store_op(vk::AttachmentStoreOp::DONT_CARE)
                    .initial_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                    .final_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            );
        }
        let mut subpass = vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_ref);
        if key.1.is_some() {
            subpass = subpass.depth_stencil_attachment(&depth_ref);
        }
        let subpasses = [subpass];
        let pass = unsafe {
            self.device.create_render_pass(
                &vk::RenderPassCreateInfo::default()
                    .attachments(&attachments)
                    .subpasses(&subpasses),
                None,
            )
        }
        .expect("vkCreateRenderPass");
        self.passes.insert(key, pass);
        pass
    }

    /// Draws `count` indirect records from `offset`, in one call where the GPU can.
    unsafe fn draw_indirect(&self, cmd: vk::CommandBuffer, buffer: vk::Buffer, offset: u64, count: u32, indexed: bool) {
        let stride = if indexed { size_of::<DrawIndexedArgs>() } else { size_of::<DrawArgs>() } as u32;
        let (calls, per_call) = if self.multi_draw || count <= 1 { (1, count) } else { (count, 1) };
        for i in 0..calls {
            let at = offset + (i * stride) as u64;
            unsafe {
                if indexed {
                    self.device
                        .cmd_draw_indexed_indirect(cmd, buffer, at, per_call, stride);
                } else {
                    self.device
                        .cmd_draw_indirect(cmd, buffer, at, per_call, stride);
                }
            }
        }
    }

    /// Without draws with a count: copies the records of the count draws in the pass starting at
    /// `cmds[0]` into this frame's compacted buffer, zeroing those past their count. Where each
    /// one's copy starts, in order.
    unsafe fn compact_draws(&mut self, cmd: vk::CommandBuffer, cmds: &[Cmd]) -> Vec<u64> {
        let Some(compaction) = self.compaction else { return Vec::new() };
        let (draws, total) = count_draws(cmds);
        if draws.is_empty() {
            return Vec::new();
        }
        let scratch = match self.frames[self.slot].compacted {
            Some((b, size)) if size >= total => b,
            old => {
                if let Some((b, _)) = old {
                    self.destroy_buffer(b);
                }
                let size = total.max(16).next_power_of_two();
                let b = self.create_buffer(size, usage::STORAGE | usage::INDIRECT, "compacted draws");
                self.frames[self.slot].compacted = Some((b, size));
                b
            }
        };
        let pl = self.pipelines.get(compaction.0);
        let (raw, layout) = (pl.raw, pl.layout);
        unsafe {
            // What wrote the counts is done, and so is any draw still reading the copies.
            self.memory_barrier(cmd);
            self.device
                .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, raw);
            self.device
                .cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[self.global_set], &[]);
            for d in &draws {
                let info = |b: BufferId| vk::DescriptorBufferInfo { buffer: self.buffers.get(b.0).raw, offset: 0, range: vk::WHOLE_SIZE };
                let bound = [(0, info(d.buffer)), (1, info(d.count_buffer)), (2, info(scratch))];
                self.bind_buffers(cmd, compaction.0, &bound);
                let bytes: Vec<u8> = d.args.iter().flat_map(|a| a.to_ne_bytes()).collect();
                self.device
                    .cmd_push_constants(cmd, layout, vk::ShaderStageFlags::ALL, 0, &bytes);
                self.device.cmd_dispatch(cmd, d.max.div_ceil(64), 1, 1);
            }
            self.memory_barrier(cmd);
        }
        draws.iter().map(|d| d.at).collect()
    }

    /// Frees `d` once the GPU is done with it: after the next wait on this slot's fence. That wait
    /// must not be one still to come for the submission before (a destroy between `end_frame` and
    /// `begin_frame`, like an asset reload's): it would only cover the frame two back, and the one
    /// just submitted could still be drawing with `d` when it goes (a GPU fault, which hangs the
    /// whole screen on Apple GPUs). So the slot is made ready first, as uploads do.
    fn defer(&mut self, d: Deferred) {
        self.ensure_slot_ready();
        self.frames[self.slot].deferred.push(d);
    }

    fn destroy_now(&mut self, d: Deferred) {
        unsafe {
            match d {
                Deferred::Buffer(b, a) => {
                    self.device.destroy_buffer(b, None);
                    self.allocator.free(a).ok();
                }
                Deferred::Texture(image, view, a, index) => {
                    if index != u32::MAX {
                        let info = [vk::DescriptorImageInfo::default()
                            .image_view(self.blank_view)
                            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                        let write = vk::WriteDescriptorSet::default()
                            .dst_set(self.global_set)
                            .dst_binding(0)
                            .dst_array_element(index)
                            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                            .image_info(&info);
                        self.device.update_descriptor_sets(&[write], &[]);
                        self.free_tex.push(index);
                    }
                    self.device.destroy_image_view(view, None);
                    self.device.destroy_image(image, None);
                    self.allocator.free(a).ok();
                }
                Deferred::TextureLayer(pool, layer, view, index, render) => {
                    // No descriptor-update-after-bind in this path: wait until every in-flight
                    // frame has stopped sampling this layer before making it reusable.
                    self.device.device_wait_idle().ok();
                    self.device.destroy_image_view(view, None);
                    if let Some(render) = render {
                        self.device.destroy_image_view(render.view, None);
                        self.device.destroy_image(render.image, None);
                        self.allocator.free(render.alloc).ok();
                    }
                    if let Some(p) = self.texture_pools[pool].as_mut() {
                        p.free_layers.push(layer);
                    }
                    self.update_texture_info(index, self.blank_info);
                    self.free_tex.push(index);
                }
                Deferred::Pipeline(p, l, s) => {
                    self.device.destroy_pipeline(p, None);
                    self.device.destroy_pipeline_layout(l, None);
                    self.device.destroy_descriptor_set_layout(s, None);
                }
            }
        }
    }

    /// Copies `data` into this frame's upload memory: (chunk, offset).
    fn stage(&mut self, data: &[u8]) -> (u32, u64) {
        self.ensure_slot_ready();
        let size = data.len() as u64;
        let frame = &mut self.frames[self.slot];
        let st = &mut frame.staging;
        let mut offset = (st.used + 15) & !15;
        if st
            .chunks
            .get(st.current)
            .is_none_or(|c| offset + size > c.2)
        {
            // Move on to the next chunk that fits, making one if none does.
            if !st.chunks.is_empty() {
                st.current += 1;
            }
            while st.chunks.get(st.current).is_some_and(|c| size > c.2) {
                st.current += 1;
            }
            if st.current >= st.chunks.len() {
                let chunk = size.max(st.chunks.last().map_or(8 << 20, |c| c.2 * 2));
                let (buffer, alloc) = raw_buffer(
                    &self.device,
                    &mut self.allocator,
                    chunk,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                    MemoryLocation::CpuToGpu,
                    "staging",
                );
                st.chunks.push((buffer, alloc, chunk));
                st.current = st.chunks.len() - 1;
            }
            offset = 0;
        }
        let c = &mut st.chunks[st.current];
        c.1.mapped_slice_mut().unwrap()[offset as usize..(offset + size) as usize].copy_from_slice(data);
        st.used = offset + size;
        (st.current as u32, offset)
    }

    unsafe fn barrier_image(
        &self,
        cmd: vk::CommandBuffer,
        image: vk::Image,
        range: vk::ImageSubresourceRange,
        old: vk::ImageLayout,
        new: vk::ImageLayout,
    ) {
        let b = [vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
            .old_layout(old)
            .new_layout(new)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image)
            .subresource_range(range)];
        let all = vk::PipelineStageFlags::ALL_COMMANDS;
        unsafe {
            self.device
                .cmd_pipeline_barrier(cmd, all, all, vk::DependencyFlags::empty(), &[], &[], &b)
        };
    }

    unsafe fn memory_barrier(&self, cmd: vk::CommandBuffer) {
        let b = [vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::MEMORY_WRITE)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::HOST_READ)];
        unsafe {
            self.device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::ALL_COMMANDS,
                vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &b,
                &[],
                &[],
            )
        };
    }

    /// Orders copies: those recorded after it start once those before it are written.
    unsafe fn copy_barrier(&self, cmd: vk::CommandBuffer) {
        let b = [vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)];
        let copy = vk::PipelineStageFlags::TRANSFER;
        unsafe {
            self.device
                .cmd_pipeline_barrier(cmd, copy, copy, vk::DependencyFlags::empty(), &b, &[], &[])
        };
    }

    unsafe fn record_uploads(&mut self, cmd: vk::CommandBuffer) {
        if self.uploads.is_empty() {
            return;
        }
        unsafe {
            self.memory_barrier(cmd);
            let chunks: Vec<vk::Buffer> = self.frames[self.slot]
                .staging
                .chunks
                .iter()
                .map(|c| c.0)
                .collect();
            let uploads = std::mem::take(&mut self.uploads);
            // Byte ranges copied into each buffer since the last barrier. Copies are unordered
            // without one, so a later write to the same bytes could land first and be overwritten
            // by the older data; a copy that overlaps one of these waits for them. Keyed by
            // (buffer, start) to the end; the ranges never overlap, so only the one starting
            // last before a copy's end can overlap it.
            let mut written: std::collections::BTreeMap<(u32, u64), u64> = Default::default();
            for u in &uploads {
                match *u {
                    Upload::Buffer { src, dst, offset, size } => {
                        let Some(Some(b)) = self.buffers.items.get(dst as usize) else { continue };
                        let end = offset + size;
                        if written
                            .range(..(dst, end))
                            .next_back()
                            .is_some_and(|(&(d, _), &e)| d == dst && e > offset)
                        {
                            self.copy_barrier(cmd);
                            written.clear();
                        }
                        written.insert((dst, offset), end);
                        let region = [vk::BufferCopy { src_offset: src.1, dst_offset: offset, size }];
                        self.device
                            .cmd_copy_buffer(cmd, chunks[src.0 as usize], b.raw, &region);
                    }
                    Upload::TextureInfo { src, index } => {
                        let offset = index as u64 * compat::INFO_BYTES as u64;
                        let end = offset + compat::INFO_BYTES as u64;
                        if written.range(..(u32::MAX, end)).next_back().is_some_and(|(&(d, _), &e)| d == u32::MAX && e > offset) {
                            self.copy_barrier(cmd);
                            written.clear();
                        }
                        written.insert((u32::MAX, offset), end);
                        let region = [vk::BufferCopy { src_offset: src.1, dst_offset: offset, size: compat::INFO_BYTES as u64 }];
                        self.device.cmd_copy_buffer(cmd, chunks[src.0 as usize], self.texture_info_buffer, &region);
                    }
                    Upload::Texture { src, dst, mip } => {
                        let staging = chunks[src.0 as usize];
                        let src = src.1;
                        let Some(Some(t)) = self.textures.items.get(dst as usize) else { continue };
                        let range = t.pool.map_or_else(|| color_range(t.desc.mips), |_| color_layer_range(t.desc.mips, t.layer));
                        let (image, layout) = (t.image, t.layout);
                        let pool_texture = t.pool.is_some();
                        let copy_layout = if pool_texture { vk::ImageLayout::GENERAL } else { vk::ImageLayout::TRANSFER_DST_OPTIMAL };
                        let final_layout = if pool_texture { vk::ImageLayout::GENERAL } else { vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL };
                        self.barrier_image(cmd, image, range, layout, copy_layout);
                        let (width, height, layer) = if let Some(pool) = t.pool {
                            let bucket = self.texture_pools[pool].as_ref().unwrap().bucket;
                            ((bucket >> mip).max(1), (bucket >> mip).max(1), t.layer)
                        } else {
                            ((t.desc.width >> mip).max(1), (t.desc.height >> mip).max(1), 0)
                        };
                        let region = [vk::BufferImageCopy::default()
                            .buffer_offset(src)
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: mip,
                                base_array_layer: layer,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width,
                                height,
                                depth: 1,
                            })];
                        self.device
                            .cmd_copy_buffer_to_image(cmd, staging, image, copy_layout, &region);
                        self.barrier_image(cmd, image, range, copy_layout, final_layout);
                        self.textures.get_mut(dst).layout = final_layout;
                    }
                    Upload::InitTexture(id) => {
                        let Some(Some(t)) = self.textures.items.get(id as usize) else { continue };
                        if t.layout != vk::ImageLayout::UNDEFINED {
                            continue;
                        }
                        let depth = t.index == u32::MAX;
                        let (range, new) = if depth {
                            (depth_range(), vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
                        } else {
                            (t.pool.map_or_else(|| color_range(t.desc.mips), |pool| color_layer_range(self.texture_pools[pool].as_ref().unwrap().mips, t.layer)), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        };
                        let image = t.image;
                        self.barrier_image(cmd, image, range, vk::ImageLayout::UNDEFINED, new);
                        self.textures.get_mut(id).layout = new;
                    }
                }
            }
            self.memory_barrier(cmd);
        }
    }
}

fn color_range(mips: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: mips,
        base_array_layer: 0,
        layer_count: 1,
    }
}

fn color_range_layers(mips: u32, layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: mips,
        base_array_layer: 0,
        layer_count: layers,
    }
}

fn color_layer_range(mips: u32, layer: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: mips,
        base_array_layer: layer,
        layer_count: 1,
    }
}

fn depth_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::DEPTH,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

fn raw_buffer(
    device: &ash::Device,
    allocator: &mut Allocator,
    size: u64,
    usage: vk::BufferUsageFlags,
    location: MemoryLocation,
    name: &str,
) -> (vk::Buffer, Allocation) {
    unsafe {
        let buffer = device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size.max(16))
                    .usage(usage),
                None,
            )
            .expect("vkCreateBuffer");
        let requirements = device.get_buffer_memory_requirements(buffer);
        let alloc = allocator
            .allocate(&AllocationCreateDesc {
                name,
                requirements,
                location,
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .unwrap_or_else(|e| panic!("allocating {size} bytes for {name}: {e}"));
        device
            .bind_buffer_memory(buffer, alloc.memory(), alloc.offset())
            .expect("bind buffer memory");
        (buffer, alloc)
    }
}

/// Marks `NonUniform` each sampled image made of a texture that is: naga 30 marks only the texture,
/// and the rule wants the operand the sampling reads. NVIDIA doesn't mind; Mali samples zeros.
fn non_uniform_samples(words: &mut Vec<u32>) {
    const DECORATE: u32 = 71;
    const SAMPLED_IMAGE: u32 = 86;
    const NON_UNIFORM: u32 = 5300;
    // After the five words of the header: (word count << 16 | opcode) and the operands.
    let mut marked = Vec::new();
    let mut add = Vec::new();
    let mut first_decoration = None;
    let mut at = 5;
    while at < words.len() {
        let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xffff);
        if count == 0 {
            return;
        }
        let operands = &words[at + 1..(at + count).min(words.len())];
        match op {
            DECORATE => {
                first_decoration.get_or_insert(at);
                if operands.get(1) == Some(&NON_UNIFORM) {
                    marked.push(operands[0]);
                }
            }
            // Result type, result, image, sampler.
            SAMPLED_IMAGE if operands.len() == 4 && marked.contains(&operands[2]) => add.push(operands[1]),
            _ => {}
        }
        at += count;
    }
    let Some(first) = first_decoration else { return };
    let new: Vec<u32> = add
        .iter()
        .flat_map(|&id| [3 << 16 | DECORATE, id, NON_UNIFORM])
        .collect();
    words.splice(first..first, new);
}

/// Removes `ArrayStride` from arrays used only in Workgroup storage. Naga's SPIR-V
/// output may carry an explicit stride on these arrays, but Vulkan forbids explicit
/// layout decorations on Workgroup variables. Buffer-interface arrays keep their stride.
fn strip_workgroup_array_strides(words: &mut Vec<u32>) {
    const OP_DECORATE: u32 = 71;
    const OP_TYPE_ARRAY: u32 = 28;
    const OP_TYPE_RUNTIME_ARRAY: u32 = 29;
    const OP_TYPE_STRUCT: u32 = 30;
    const OP_TYPE_POINTER: u32 = 32;
    const DECORATION_ARRAY_STRIDE: u32 = 6;
    const STORAGE_WORKGROUP: u32 = 4;
    const STORAGE_UNIFORM: u32 = 2;
    const STORAGE_PUSH_CONSTANT: u32 = 9;
    const STORAGE_BUFFER: u32 = 12;

    fn collect_arrays(
        ty: u32,
        arrays: &[(u32, u32)],
        structs: &[(u32, Vec<u32>)],
        found: &mut Vec<u32>,
        seen: &mut Vec<u32>,
    ) {
        if seen.contains(&ty) {
            return;
        }
        seen.push(ty);
        if let Some((_, element)) = arrays.iter().find(|(id, _)| *id == ty) {
            found.push(ty);
            collect_arrays(*element, arrays, structs, found, seen);
        } else if let Some((_, members)) = structs.iter().find(|(id, _)| *id == ty) {
            for &member in members {
                collect_arrays(member, arrays, structs, found, seen);
            }
        }
    }

    let mut arrays = Vec::new();
    let mut structs = Vec::new();
    let mut pointers = Vec::new();
    let mut at = 5;
    while at < words.len() {
        let count = (words[at] >> 16) as usize;
        if count == 0 || at + count > words.len() {
            return;
        }
        let op = words[at] & 0xffff;
        let operands = &words[at + 1..at + count];
        match op {
            OP_TYPE_ARRAY | OP_TYPE_RUNTIME_ARRAY if operands.len() >= 2 => {
                arrays.push((operands[0], operands[1]));
            }
            OP_TYPE_STRUCT if !operands.is_empty() => {
                structs.push((operands[0], operands[1..].to_vec()));
            }
            OP_TYPE_POINTER if operands.len() == 3 => {
                pointers.push((operands[1], operands[2]));
            }
            _ => {}
        }
        at += count;
    }

    let mut workgroup_arrays = Vec::new();
    let mut interface_arrays = Vec::new();
    for (storage, pointee) in pointers {
        if storage == STORAGE_WORKGROUP {
            let mut seen = Vec::new();
            collect_arrays(pointee, &arrays, &structs, &mut workgroup_arrays, &mut seen);
        } else if matches!(storage, STORAGE_UNIFORM | STORAGE_PUSH_CONSTANT | STORAGE_BUFFER) {
            let mut seen = Vec::new();
            collect_arrays(pointee, &arrays, &structs, &mut interface_arrays, &mut seen);
        }
    }
    workgroup_arrays.retain(|id| !interface_arrays.contains(id));
    if workgroup_arrays.is_empty() {
        return;
    }

    let mut output = Vec::with_capacity(words.len());
    output.extend_from_slice(&words[..5]);
    at = 5;
    while at < words.len() {
        let count = (words[at] >> 16) as usize;
        let op = words[at] & 0xffff;
        let remove = op == OP_DECORATE
            && count == 4
            && words[at + 2] == DECORATION_ARRAY_STRIDE
            && workgroup_arrays.contains(&words[at + 1]);
        if !remove {
            output.extend_from_slice(&words[at..at + count]);
        }
        at += count;
    }
    *words = output;
}

fn compare_op(c: Compare) -> vk::CompareOp {
    match c {
        Compare::Always => vk::CompareOp::ALWAYS,
        Compare::Greater => vk::CompareOp::GREATER,
        Compare::GreaterEqual => vk::CompareOp::GREATER_OR_EQUAL,
        Compare::Less => vk::CompareOp::LESS,
        Compare::LessEqual => vk::CompareOp::LESS_OR_EQUAL,
    }
}

impl VulkanBackend {
    fn spirv(&self, shader: &Shader, stage: naga::ShaderStage, entry: &str) -> Result<vk::ShaderModule, Error> {
        let mut options = naga::back::spv::Options::default();
        options.lang_version = (1, 3);
        // In compatibility mode the pool bindings occupy 0..8 and samplers move to 16..20.
        let sampler_base = if self.compat { compat::SAMPLER_BINDING_BASE } else { 1 };
        for binding in 0..4 {
            options.binding_map.insert(
                naga::ResourceBinding { group: 0, binding: sampler_base + binding },
                naga::back::spv::BindingInfo { descriptor_set: SAMPLER_SET, binding, binding_array_size: None },
            );
        }
        options.force_loop_bounding = false;
        let compat_module = if self.compat {
            let source = compat::shader_source(shader.source()).map_err(Error)?;
            let module = naga::front::wgsl::parse_str(&source)
                .map_err(|e| Error(format!("compatibility WGSL for {entry}: {}", e.emit_to_string(&source))))?;
            let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .map_err(|e| Error(format!("compatibility shader {entry}: {}", e.emit_to_string(&source))))?;
            Some((module, info))
        } else {
            None
        };
        let (module, info) = compat_module.as_ref().map_or((&shader.module, &shader.info), |(m, i)| (m, i));
        let mut words = naga::back::spv::write_vec(
            module,
            info,
            &options,
            Some(&naga::back::spv::PipelineOptions { shader_stage: stage, entry_point: entry.to_string() }),
        )
        .map_err(|e| Error(format!("SPIR-V for {entry}: {e}")))?;
        if !self.compat { non_uniform_samples(&mut words); }
        strip_workgroup_array_strides(&mut words);
        if let Some(dir) = std::env::var_os("WEFT_SPIRV_DUMP") {
            let dir = std::path::PathBuf::from(dir);
            let path = dir.join(format!("{entry}.spv"));
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, bytes)) {
                log::warn!(target: "vulkan", "could not dump SPIR-V for {entry} to {}: {e}", path.display());
            } else {
                log::info!(target: "vulkan", "dumped SPIR-V for {entry} to {}", path.display());
            }
        }
        unsafe {
            self.device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                .map_err(err("shader module"))
        }
    }

    fn layout_for(&self, shader: &Shader) -> Result<(vk::PipelineLayout, vk::DescriptorSetLayout, Vec<(u32, vk::DescriptorType)>), Error> {
        let buffers: Vec<(u32, vk::DescriptorType)> = shader
            .buffers
            .iter()
            .map(|&(b, kind)| {
                let ty = match kind {
                    BufferKind::Uniform => vk::DescriptorType::UNIFORM_BUFFER,
                    _ => vk::DescriptorType::STORAGE_BUFFER,
                };
                (b, ty)
            })
            .collect();
        let bindings: Vec<_> = buffers
            .iter()
            .map(|&(b, ty)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(b)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::ALL)
            })
            .collect();
        unsafe {
            let set_layout = self
                .device
                .create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None)
                .map_err(err("buffer set layout"))?;
            let sets = [self.global_layout, set_layout, self.sampler_layout];
            let ranges = [vk::PushConstantRange { stage_flags: vk::ShaderStageFlags::ALL, offset: 0, size: shader.push_constant_size }];
            let mut info = vk::PipelineLayoutCreateInfo::default().set_layouts(&sets);
            if shader.push_constant_size > 0 {
                info = info.push_constant_ranges(&ranges);
            }
            let layout = self
                .device
                .create_pipeline_layout(&info, None)
                .map_err(err("pipeline layout"))?;
            Ok((layout, set_layout, buffers))
        }
    }
}

impl Backend for VulkanBackend {
    fn name(&self) -> &str {
        "vulkan"
    }

    fn device_name(&self) -> &str {
        &self.device_name
    }

    fn frames_in_flight(&self) -> usize {
        FRAMES
    }

    fn surface_size(&self) -> (u32, u32) {
        self.swapchain
            .as_ref()
            .map_or(self.want_size, |s| (s.extent.width, s.extent.height))
    }

    fn resize(&mut self, width: u32, height: u32) {
        if self.want_size != (width, height) {
            self.want_size = (width, height);
            self.dirty_swapchain = true;
        }
    }

    fn set_vsync(&mut self, vsync: bool) {
        if self.vsync != vsync {
            self.vsync = vsync;
            self.dirty_swapchain = true;
        }
    }

    fn set_surface(&mut self, window: Option<&dyn Window>) {
        unsafe {
            self.device.device_wait_idle().ok();
            if let Some(sc) = self.swapchain.take() {
                self.destroy_swapchain(sc);
            }
            if self.surface != vk::SurfaceKHR::null() {
                self.surface_fn.destroy_surface(self.surface, None);
                self.surface = vk::SurfaceKHR::null();
            }
            let Some(window) = window else { return };
            let handles = window
                .display_handle()
                .and_then(|d| Ok((d.as_raw(), window.window_handle()?.as_raw())));
            match handles
                .map_err(err("window handles"))
                .and_then(|(display, window)| {
                    ash_window::create_surface(&self._entry, &self.instance, display, window, None).map_err(err("creating surface"))
                }) {
                Ok(surface) => {
                    self.surface = surface;
                    // Now, so what is made before the next frame gets the surface's format.
                    if let Err(e) = self.recreate_swapchain() {
                        log::error!("{e}");
                        self.dirty_swapchain = true;
                    }
                }
                Err(e) => log::error!("{e}"),
            }
        }
    }

    fn create_buffer(&mut self, size: u64, usage: u32, label: &str) -> BufferId {
        let mut flags = vk::BufferUsageFlags::TRANSFER_DST | vk::BufferUsageFlags::TRANSFER_SRC;
        if usage & usage::STORAGE != 0 {
            flags |= vk::BufferUsageFlags::STORAGE_BUFFER;
        }
        if usage & usage::INDEX != 0 {
            flags |= vk::BufferUsageFlags::INDEX_BUFFER;
        }
        if usage & usage::INDIRECT != 0 {
            flags |= vk::BufferUsageFlags::INDIRECT_BUFFER;
        }
        if usage & usage::UNIFORM != 0 {
            flags |= vk::BufferUsageFlags::UNIFORM_BUFFER;
        }
        let location = if usage & usage::READBACK != 0 {
            MemoryLocation::GpuToCpu
        } else if usage & usage::HOST != 0 {
            MemoryLocation::CpuToGpu
        } else {
            MemoryLocation::GpuOnly
        };
        let (raw, alloc) = raw_buffer(&self.device, &mut self.allocator, size, flags, location, label);
        BufferId(self.buffers.insert(Buffer { raw, alloc, size }))
    }

    fn mapped(&mut self, buffer: BufferId) -> &mut [u8] {
        let b = self.buffers.get_mut(buffer.0);
        let size = b.size as usize;
        &mut b
            .alloc
            .mapped_slice_mut()
            .expect("buffer is not host visible")[..size]
    }

    fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        debug_assert!(offset + data.len() as u64 <= self.buffers.get(buffer.0).size);
        let src = self.stage(data);
        self.uploads
            .push(Upload::Buffer { src, dst: buffer.0, offset, size: data.len() as u64 });
    }

    fn destroy_buffer(&mut self, buffer: BufferId) {
        if let Some(b) = self.buffers.remove(buffer.0) {
            // Writes still queued for it go with it: its slot is free at once, and a buffer made
            // before the uploads run (a reload makes many) would take them, past its end.
            self.uploads
                .retain(|u| !matches!(u, Upload::Buffer { dst, .. } if *dst == buffer.0));
            self.defer(Deferred::Buffer(b.raw, b.alloc));
        }
    }

    fn create_texture(&mut self, desc: &TextureDesc, label: &str) -> TextureId {
        let format = self.vk_format(desc.format);
        let depth = desc.format == Format::Depth32;
        if self.compat && !depth {
            assert!(desc.format != Format::Rgba16Float, "Rgba16Float textures are not supported by the Vulkan compatibility renderer yet");
            assert!(desc.width <= 4096 && desc.height <= 4096, "compatibility textures are limited to 4096x4096 (got {}x{})", desc.width, desc.height);
            let (pool_index, bucket) = compat::pool_for(desc);
            assert!(desc.width > 0 && desc.height > 0, "compatibility textures must have nonzero dimensions");
            assert!(desc.mips > 0 && desc.mips <= bucket.trailing_zeros() + 1, "texture mip count exceeds its compatibility pool");
            self.create_compat_pool(pool_index, bucket).unwrap_or_else(|e| panic!("creating texture pool for {label}: {e}"));
            let (image, layer, format) = {
                let pool = self.texture_pools[pool_index].as_mut().unwrap();
                let layer = pool.free_layers.pop().unwrap_or_else(|| panic!(
                    "compatibility texture pool {bucket}x{bucket} is full ({} layers); reduce active textures on this GPU",
                    pool.free_layers.len()
                ));
                (pool.image, layer, self.compat_surface_format)
            };
            let view = unsafe { self.device.create_image_view(&vk::ImageViewCreateInfo::default()
                .image(image)
                .view_type(vk::ImageViewType::TYPE_2D)
                .format(format)
                .subresource_range(color_layer_range(1, layer)), None) }
                .unwrap_or_else(|e| panic!("creating compatibility texture view {label}: {e:?}"));
            let index = self.free_tex.pop().unwrap_or_else(|| {
                self.next_tex += 1;
                self.next_tex - 1
            });
            assert!(index < MAX_TEXTURES, "more than {MAX_TEXTURES} compatibility textures");
            let render = if desc.render_target {
                Some(self.create_compat_render_target(desc, label).unwrap_or_else(|e| panic!("creating compatibility render target {label}: {e}")))
            } else { None };
            let id = self.textures.insert(Texture {
                image, view, alloc: None, desc: desc.clone(), layout: vk::ImageLayout::GENERAL,
                index, pool: Some(pool_index), layer, format, render,
            });
            let info = TextureInfo {
                layer,
                pool: pool_index as u32,
                scale: [desc.width as f32 / bucket as f32, desc.height as f32 / bucket as f32],
                max_lod: if desc.render_target { 0 } else { desc.mips.saturating_sub(1) },
                extent: bucket,
                padding: [0; 2],
            };
            self.update_texture_info(index, info);
            self.uploads.push(Upload::InitTexture(id));
            return TextureId(id);
        }
        let usage = if depth {
            vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC
        } else {
            let mut u = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
            if desc.render_target {
                u |= vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
            }
            u
        };
        unsafe {
            let image = self
                .device
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D { width: desc.width, height: desc.height, depth: 1 })
                        .mip_levels(desc.mips)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage),
                    None,
                )
                .expect("vkCreateImage");
            let requirements = self.device.get_image_memory_requirements(image);
            let alloc = self
                .allocator
                .allocate(&AllocationCreateDesc {
                    name: label,
                    requirements,
                    location: MemoryLocation::GpuOnly,
                    linear: false,
                    allocation_scheme: AllocationScheme::GpuAllocatorManaged,
                })
                .unwrap_or_else(|e| panic!("allocating texture {label}: {e}"));
            self.device
                .bind_image_memory(image, alloc.memory(), alloc.offset())
                .expect("bind image memory");
            let range = if depth { depth_range() } else { color_range(desc.mips) };
            let view = self
                .device
                .create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(range),
                    None,
                )
                .expect("vkCreateImageView");

            let index = if depth {
                u32::MAX
            } else {
                let index = self.free_tex.pop().unwrap_or_else(|| {
                    self.next_tex += 1;
                    self.next_tex - 1
                });
                assert!(index < MAX_TEXTURES, "more than {MAX_TEXTURES} textures");
                let info = [vk::DescriptorImageInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(self.global_set)
                    .dst_binding(0)
                    .dst_array_element(index)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&info);
                self.device.update_descriptor_sets(&[write], &[]);
                index
            };
            let id = self
                .textures
                .insert(Texture { image, view, alloc: Some(alloc), desc: desc.clone(), layout: vk::ImageLayout::UNDEFINED, index, pool: None, layer: 0, format, render: None, });
            self.uploads.push(Upload::InitTexture(id));
            TextureId(id)
        }
    }

    fn write_texture(&mut self, texture: TextureId, mip: u32, data: &[u8]) {
        let padded;
        let data = if self.compat {
            let t = self.textures.get(texture.0);
            let (pool, desc) = (t.pool.expect("compatibility texture has no pool"), t.desc.clone());
            let bucket = self.texture_pools[pool].as_ref().unwrap().bucket;
            let bgra = self.compat_surface_format == vk::Format::B8G8R8A8_SRGB;
            let srgb = matches!(self.compat_surface_format, vk::Format::R8G8B8A8_SRGB | vk::Format::B8G8R8A8_SRGB);
            padded = compat::pad_texture(&desc, bucket, mip, data, bgra, srgb);
            padded.as_slice()
        } else {
            data
        };
        let src = self.stage(data);
        self.uploads
            .push(Upload::Texture { src, dst: texture.0, mip });
    }

    fn texture_index(&self, texture: TextureId) -> u32 {
        self.textures.get(texture.0).index
    }

    fn destroy_texture(&mut self, texture: TextureId) {
        if let Some(t) = self.textures.remove(texture.0) {
            // As for buffers: uploads still queued for it must not reach a texture that takes its
            // slot.
            self.uploads.retain(|u| match u {
                Upload::Texture { dst, .. } => *dst != texture.0,
                Upload::InitTexture(id) => *id != texture.0,
                Upload::TextureInfo { index, .. } => *index != t.index,
                Upload::Buffer { .. } => true,
            });
            if let Some(pool) = t.pool {
                self.defer(Deferred::TextureLayer(pool, t.layer, t.view, t.index, t.render));
            } else {
                self.defer(Deferred::Texture(t.image, t.view, t.alloc.expect("standalone texture allocation"), t.index));
            }
        }
    }

    fn create_pipeline(&mut self, desc: &PipelineDesc) -> Result<PipelineId, Error> {
        let vs = self.spirv(desc.shader, naga::ShaderStage::Vertex, desc.vertex)?;
        let fs = match desc.fragment {
            Some(f) => Some(self.spirv(desc.shader, naga::ShaderStage::Fragment, f)?),
            None => None,
        };
        let (layout, set_layout, buffers) = self.layout_for(desc.shader)?;
        let vs_name = CString::new(desc.vertex).unwrap();
        let fs_name = CString::new(desc.fragment.unwrap_or("main")).unwrap();
        let mut stages = vec![
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vs)
                .name(&vs_name),
        ];
        if let Some(fs) = fs {
            stages.push(
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(fs)
                    .name(&fs_name),
            );
        }
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(match desc.topology {
            Topology::Triangles => vk::PrimitiveTopology::TRIANGLE_LIST,
            Topology::Lines => vk::PrimitiveTopology::LINE_LIST,
        });
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(if desc.cull_back { vk::CullModeFlags::BACK } else { vk::CullModeFlags::NONE })
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let depth = match desc.depth {
            Some(d) => vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(true)
                .depth_write_enable(d.write)
                .depth_compare_op(compare_op(d.compare)),
            None => vk::PipelineDepthStencilStateCreateInfo::default(),
        };
        let blend_attachment = {
            let a = vk::PipelineColorBlendAttachmentState::default().color_write_mask(vk::ColorComponentFlags::RGBA);
            match desc.blend {
                Blend::None => a,
                Blend::Alpha => a
                    .blend_enable(true)
                    .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                    .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                    .color_blend_op(vk::BlendOp::ADD)
                    .src_alpha_blend_factor(vk::BlendFactor::ONE)
                    .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                    .alpha_blend_op(vk::BlendOp::ADD),
                Blend::Premultiplied => a
                    .blend_enable(true)
                    .src_color_blend_factor(vk::BlendFactor::ONE)
                    .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                    .color_blend_op(vk::BlendOp::ADD)
                    .src_alpha_blend_factor(vk::BlendFactor::ONE)
                    .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                    .alpha_blend_op(vk::BlendOp::ADD),
                Blend::Additive => a
                    .blend_enable(true)
                    .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                    .dst_color_blend_factor(vk::BlendFactor::ONE)
                    .color_blend_op(vk::BlendOp::ADD)
                    .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                    .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                    .alpha_blend_op(vk::BlendOp::ADD),
            }
        };
        let attachments = [blend_attachment];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(if desc.color.is_some() { &attachments } else { &[] });
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        // Any pass of the same formats will do for drawing with it.
        let load = vk::AttachmentLoadOp::LOAD;
        let pass = self.render_pass((desc.color.map(|f| (self.vk_format(f), load)), desc.depth.map(|_| load)));
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .render_pass(pass);
        let result = unsafe {
            self.device
                .create_graphics_pipelines(self.pipeline_cache, &[info], None)
        };
        unsafe {
            self.device.destroy_shader_module(vs, None);
            if let Some(fs) = fs {
                self.device.destroy_shader_module(fs, None);
            }
        }
        let raw = result.map_err(|(_, e)| Error(format!("pipeline {}: {e:?}", desc.label)))?[0];
        self.cache_dirty = true;
        Ok(PipelineId(
            self.pipelines
                .insert(Pipeline { raw, layout, set_layout, bind_point: vk::PipelineBindPoint::GRAPHICS, buffers }),
        ))
    }

    fn create_compute(&mut self, desc: &ComputeDesc) -> Result<PipelineId, Error> {
        let cs = self.spirv(desc.shader, naga::ShaderStage::Compute, desc.entry)?;
        let (layout, set_layout, buffers) = self.layout_for(desc.shader)?;
        let name = CString::new(desc.entry).unwrap();
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(cs)
            .name(&name);
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(layout);
        let result = unsafe {
            self.device
                .create_compute_pipelines(self.pipeline_cache, &[info], None)
        };
        unsafe { self.device.destroy_shader_module(cs, None) };
        let raw = result.map_err(|(_, e)| Error(format!("compute pipeline {}: {e:?}", desc.label)))?[0];
        self.cache_dirty = true;
        Ok(PipelineId(
            self.pipelines
                .insert(Pipeline { raw, layout, set_layout, bind_point: vk::PipelineBindPoint::COMPUTE, buffers }),
        ))
    }

    fn precompile(&mut self, desc: &ComputeDesc) {
        use std::sync::atomic::Ordering;
        let Ok(cs) = self.spirv(desc.shader, naga::ShaderStage::Compute, desc.entry) else { return };
        let Ok((layout, set_layout, _)) = self.layout_for(desc.shader) else {
            unsafe { self.device.destroy_shader_module(cs, None) };
            return;
        };
        let (device, cache, entry, label) =
            (self.device.clone(), self.pipeline_cache, CString::new(desc.entry).unwrap(), desc.label.to_string());
        let (left, done) = (self.compiling.clone(), self.compiled.clone());
        left.fetch_add(1, Ordering::SeqCst);
        // The pipeline itself goes: what stays is the driver's compiled code in the cache, which a
        // layout made alike finds again.
        self.compile_threads
            .push(
                std::thread::Builder::new()
                    .name(format!("vk-precompile-{label}"))
                    .spawn(move || unsafe {
                        let started = std::time::Instant::now();
                        let stage = vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(cs)
                            .name(&entry);
                        let info = vk::ComputePipelineCreateInfo::default()
                            .stage(stage)
                            .layout(layout);
                        log::info!("precompiling compute pipeline '{label}'");
                        match device.create_compute_pipelines(cache, &[info], None) {
                            Ok(p) => device.destroy_pipeline(p[0], None),
                            Err((_, e)) => log::warn!("compiling {label} ahead: {e:?}"),
                        }
                        device.destroy_shader_module(cs, None);
                        device.destroy_pipeline_layout(layout, None);
                        device.destroy_descriptor_set_layout(set_layout, None);
                        log::info!("compiled {label} in {:.1} s", started.elapsed().as_secs_f32());
                        done.store(true, Ordering::Relaxed);
                        left.fetch_sub(1, Ordering::SeqCst);
                    })
                    .expect("spawning Vulkan pipeline precompiler"),
            );
    }

    fn compiling(&self) -> bool {
        self.compiling.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    fn destroy_pipeline(&mut self, pipeline: PipelineId) {
        if let Some(p) = self.pipelines.remove(pipeline.0) {
            self.defer(Deferred::Pipeline(p.raw, p.layout, p.set_layout));
        }
    }

    fn begin_frame(&mut self) -> Option<FrameInfo> {
        self.ensure_slot_ready();
        if self.surface == vk::SurfaceKHR::null() {
            return None;
        }
        if self.dirty_swapchain || self.swapchain.is_none() {
            if let Err(e) = unsafe { self.recreate_swapchain() } {
                log::error!("{e}");
                return None;
            }
        }
        let sc = self.swapchain.as_ref()?;
        let acquired = self.frames[self.slot].acquired;
        let result = unsafe {
            self.swapchain_fn
                .acquire_next_image(sc.raw, u64::MAX, acquired, vk::Fence::null())
        };
        match result {
            Ok((index, suboptimal)) => {
                if suboptimal && !self.turned {
                    self.dirty_swapchain = true;
                }
                self.image_index = Some(index);
                Some(FrameInfo { width: sc.extent.width, height: sc.extent.height, slot: self.slot })
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.dirty_swapchain = true;
                None
            }
            Err(e) => {
                log::error!("vkAcquireNextImageKHR: {e:?}");
                None
            }
        }
    }

    fn end_frame(&mut self, list: &CommandList) {
        let Some(image_index) = self.image_index.take() else { return };
        let frame_cmd = self.frames[self.slot].cmd;
        let frame_pool = self.frames[self.slot].pool;
        unsafe {
            let d = &self.device;
            d.reset_command_pool(frame_pool, vk::CommandPoolResetFlags::empty())
                .ok();
            d.begin_command_buffer(frame_cmd, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT))
                .ok();
        }
        let cmd = frame_cmd;
        unsafe {
            let first_query = self.slot as u32 * MAX_MARKS;
            self.device
                .cmd_reset_query_pool(cmd, self.queries, first_query, MAX_MARKS);
            self.device
                .cmd_write_timestamp(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, self.queries, first_query);
            self.record_uploads(cmd);
            self.device
                .cmd_write_timestamp(cmd, vk::PipelineStageFlags::BOTTOM_OF_PIPE, self.queries, first_query + 1);
            let mut marks = 2;
            let sets = [self.global_set];
            let mut current: Option<u32> = None;
            // Buffers bound since, and whether the pipeline's set has them yet.
            let mut bound: Vec<(u32, vk::DescriptorBufferInfo)> = Vec::new();
            let mut stale = false;
            // The last immediates, as bytes of `list.data`.
            let mut pushed: Option<(u32, u32)> = None;
            let mut compacted: Vec<u64> = Vec::new();
            let mut in_pass_targets: Vec<u32> = Vec::new();
            let (sc_image, sc_view, sc_extent) = {
                let sc = self.swapchain.as_ref().unwrap();
                (sc.images[image_index as usize], sc.views[image_index as usize], sc.extent)
            };
            for (i, cmd_item) in list.cmds.iter().enumerate() {
                if stale
                    && matches!(
                        cmd_item,
                        Cmd::Draw { .. }
                            | Cmd::DrawIndirect { .. }
                            | Cmd::DrawIndexedIndirect { .. }
                            | Cmd::DrawIndexedIndirectCount { .. }
                            | Cmd::DrawIndirectCount { .. }
                            | Cmd::Dispatch { .. }
                    )
                    && let Some(p) = current
                {
                    self.bind_buffers(cmd, p, &bound);
                    stale = false;
                }
                match *cmd_item {
                    Cmd::BeginPass { color, depth } => {
                        compacted = self.compact_draws(cmd, &list.cmds[i + 1..]);
                        compacted.reverse();
                        // Its pipeline, buffers and immediates are not the list's: those come back.
                        if let (false, Some(p)) = (compacted.is_empty(), current) {
                            let pl = self.pipelines.get(p);
                            self.device.cmd_bind_pipeline(cmd, pl.bind_point, pl.raw);
                            self.device
                                .cmd_bind_descriptor_sets(cmd, pl.bind_point, pl.layout, 0, &sets, &[]);
                            self.device
                                .cmd_bind_descriptor_sets(cmd, pl.bind_point, pl.layout, SAMPLER_SET, &[self.sampler_set], &[]);
                            if let Some((start, len)) = pushed {
                                let bytes = &list.data[start as usize..(start + len) as usize];
                                self.device
                                    .cmd_push_constants(cmd, pl.layout, vk::ShaderStageFlags::ALL, 0, bytes);
                            }
                            stale = true;
                        }
                        let mut extent = sc_extent;
                        let mut color_att = None;
                        if let Some((target, clear)) = color {
                            let (image, view, old, range, format) = match target {
                                Target::Surface => {
                                    let sc = self.swapchain.as_mut().unwrap();
                                    let old = sc.layouts[image_index as usize];
                                    sc.layouts[image_index as usize] = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
                                    (sc_image, sc_view, old, color_range(1), sc.format)
                                }
                                Target::Texture(t) => {
                                    let tex = self.textures.get_mut(t.0);
                                    extent = vk::Extent2D { width: tex.desc.width, height: tex.desc.height };
                                    in_pass_targets.push(t.0);
                                    if self.compat {
                                        let render = tex.render.as_mut().expect("compatibility color target has no attachment image");
                                        let old = render.layout;
                                        render.layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
                                        (render.image, render.view, old, color_range(1), tex.format)
                                    } else {
                                        let old = tex.layout;
                                        tex.layout = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
                                        (tex.image, tex.view, old, color_range(1), tex.format)
                                    }
                                }
                            };
                            let old = if clear.is_some() { vk::ImageLayout::UNDEFINED } else { old };
                            // Also when the layout stays: a pass loading what the last one wrote.
                            self.barrier_image(cmd, image, range, old, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
                            let load = if clear.is_some() {
                                vk::AttachmentLoadOp::CLEAR
                            } else if old == vk::ImageLayout::UNDEFINED {
                                vk::AttachmentLoadOp::DONT_CARE
                            } else {
                                vk::AttachmentLoadOp::LOAD
                            };
                            color_att = Some((view, format, load, clear.unwrap_or_default()));
                        }
                        let depth_att = depth.map(|(t, clear)| {
                            let tex = self.textures.get(t.0);
                            extent = vk::Extent2D { width: tex.desc.width, height: tex.desc.height };
                            let load = if clear.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD };
                            (tex.view, load, clear.unwrap_or(0.0))
                        });
                        let pass = self.render_pass((color_att.map(|c| (c.1, c.2)), depth_att.map(|d| d.1)));
                        let views: Vec<_> = color_att
                            .map(|c| c.0)
                            .into_iter()
                            .chain(depth_att.map(|d| d.0))
                            .collect();
                        let framebuffer = self
                            .device
                            .create_framebuffer(
                                &vk::FramebufferCreateInfo::default()
                                    .render_pass(pass)
                                    .attachments(&views)
                                    .width(extent.width)
                                    .height(extent.height)
                                    .layers(1),
                                None,
                            )
                            .expect("vkCreateFramebuffer");
                        self.frames[self.slot].framebuffers.push(framebuffer);
                        let mut clears = Vec::new();
                        if let Some(c) = color_att {
                            clears.push(vk::ClearValue { color: vk::ClearColorValue { float32: c.3 } });
                        }
                        if let Some(d) = depth_att {
                            clears.push(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth: d.2, stencil: 0 } });
                        }
                        self.device.cmd_begin_render_pass(
                            cmd,
                            &vk::RenderPassBeginInfo::default()
                                .render_pass(pass)
                                .framebuffer(framebuffer)
                                .render_area(vk::Rect2D { offset: Default::default(), extent })
                                .clear_values(&clears),
                            vk::SubpassContents::INLINE,
                        );
                        self.device.cmd_set_viewport(
                            cmd,
                            0,
                            &[vk::Viewport {
                                x: 0.0,
                                y: 0.0,
                                width: extent.width as f32,
                                height: extent.height as f32,
                                min_depth: 0.0,
                                max_depth: 1.0,
                            }],
                        );
                        self.device
                            .cmd_set_scissor(cmd, 0, &[vk::Rect2D { offset: Default::default(), extent }]);
                    }
                    Cmd::EndPass => {
                        self.device.cmd_end_render_pass(cmd);
                        for t in in_pass_targets.drain(..) {
                            if self.compat {
                                self.copy_compat_render_target(cmd, t);
                            } else {
                                let image = self.textures.get(t).image;
                                self.barrier_image(cmd, image, color_range(1), vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
                                self.textures.get_mut(t).layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                            }
                        }
                    }
                    Cmd::SetPipeline(p) => {
                        let pl = self.pipelines.get(p.0);
                        self.device.cmd_bind_pipeline(cmd, pl.bind_point, pl.raw);
                        self.device
                            .cmd_bind_descriptor_sets(cmd, pl.bind_point, pl.layout, 0, &sets, &[]);
                        self.device
                            .cmd_bind_descriptor_sets(cmd, pl.bind_point, pl.layout, SAMPLER_SET, &[self.sampler_set], &[]);
                        current = Some(p.0);
                        stale = true;
                    }
                    Cmd::BindBuffer { binding, buffer, offset, size } => {
                        // A binding the shader never reads is not in its reflection (a shader
                        // pack's that skips a buffer): it is left out when the set is made.
                        let range = if size == u64::MAX { vk::WHOLE_SIZE } else { size };
                        let info = vk::DescriptorBufferInfo { buffer: self.buffers.get(buffer.0).raw, offset, range };
                        match bound.iter_mut().find(|b| b.0 == binding) {
                            Some(b) => b.1 = info,
                            None => bound.push((binding, info)),
                        }
                        stale = true;
                    }
                    Cmd::PushConstants { start, len } => {
                        pushed = Some((start, len));
                        let Some(p) = current else { continue };
                        let pl = self.pipelines.get(p);
                        let bytes = &list.data[start as usize..(start + len) as usize];
                        self.device
                            .cmd_push_constants(cmd, pl.layout, vk::ShaderStageFlags::ALL, 0, bytes);
                    }
                    Cmd::Scissor { x, y, w, h } => {
                        self.device.cmd_set_scissor(
                            cmd,
                            0,
                            &[vk::Rect2D { offset: vk::Offset2D { x, y }, extent: vk::Extent2D { width: w, height: h } }],
                        );
                    }
                    Cmd::Draw { vertices, instances, first_vertex, first_instance } => {
                        self.device
                            .cmd_draw(cmd, vertices, instances, first_vertex, first_instance);
                    }
                    Cmd::DrawIndirect { buffer, offset, count } => {
                        self.draw_indirect(cmd, self.buffers.get(buffer.0).raw, offset, count, false);
                    }
                    Cmd::IndexBuffer(buffer) => {
                        let b = self.buffers.get(buffer.0).raw;
                        self.device
                            .cmd_bind_index_buffer(cmd, b, 0, vk::IndexType::UINT32);
                    }
                    Cmd::DrawIndexedIndirect { buffer, offset, count } => {
                        self.draw_indirect(cmd, self.buffers.get(buffer.0).raw, offset, count, true);
                    }
                    Cmd::DrawIndexedIndirectCount { buffer, offset, count_buffer, count_offset, max }
                    | Cmd::DrawIndirectCount { buffer, offset, count_buffer, count_offset, max } => {
                        let indexed = matches!(cmd_item, Cmd::DrawIndexedIndirectCount { .. });
                        let b = self.buffers.get(buffer.0).raw;
                        let c = self.buffers.get(count_buffer.0).raw;
                        match &self.draw_count_fn {
                            Some(f) if indexed => {
                                f.cmd_draw_indexed_indirect_count(cmd, b, offset, c, count_offset, max, size_of::<DrawIndexedArgs>() as u32)
                            }
                            Some(f) => f.cmd_draw_indirect_count(cmd, b, offset, c, count_offset, max, size_of::<DrawArgs>() as u32),
                            None => {
                                let (b, _) = self.frames[self.slot].compacted.unwrap();
                                let at = compacted.pop().unwrap();
                                self.draw_indirect(cmd, self.buffers.get(b.0).raw, at, max, indexed);
                            }
                        }
                    }
                    Cmd::Dispatch { x, y, z } => self.device.cmd_dispatch(cmd, x, y, z),
                    Cmd::Barrier => self.memory_barrier(cmd),
                    Cmd::CopyDepthToBuffer { depth, buffer } => {
                        let t = self.textures.get(depth.0);
                        let (image, width, height) = (t.image, t.desc.width, t.desc.height);
                        let raw = self.buffers.get(buffer.0).raw;
                        self.barrier_image(
                            cmd,
                            image,
                            depth_range(),
                            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        );
                        let region = vk::BufferImageCopy::default()
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::DEPTH,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D { width, height, depth: 1 });
                        self.device
                            .cmd_copy_image_to_buffer(cmd, image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, raw, &[region]);
                        self.barrier_image(
                            cmd,
                            image,
                            depth_range(),
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                        );
                    }
                    Cmd::Mark => {
                        if marks < MAX_MARKS - 1 {
                            self.device
                                .cmd_write_timestamp(cmd, vk::PipelineStageFlags::BOTTOM_OF_PIPE, self.queries, first_query + marks);
                            marks += 1;
                        }
                    }
                }
            }

            let old = self.swapchain.as_ref().unwrap().layouts[image_index as usize];
            if self.capture_requested {
                self.capture_requested = false;
                let (w, h) = (sc_extent.width, sc_extent.height);
                let (buf, alloc) = raw_buffer(
                    &self.device,
                    &mut self.allocator,
                    (w * h * 4) as u64,
                    vk::BufferUsageFlags::TRANSFER_DST,
                    MemoryLocation::GpuToCpu,
                    "capture",
                );
                self.barrier_image(cmd, sc_image, color_range(1), old, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
                let region = [vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D { width: w, height: h, depth: 1 })];
                self.device
                    .cmd_copy_image_to_buffer(cmd, sc_image, vk::ImageLayout::TRANSFER_SRC_OPTIMAL, buf, &region);
                self.barrier_image(cmd, sc_image, color_range(1), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, vk::ImageLayout::PRESENT_SRC_KHR);
                let fmt = self.swapchain.as_ref().unwrap().format;
                self.capture = Some((buf, alloc, w, h, fmt));
            } else {
                self.barrier_image(cmd, sc_image, color_range(1), old, vk::ImageLayout::PRESENT_SRC_KHR);
            }
            self.swapchain.as_mut().unwrap().layouts[image_index as usize] = vk::ImageLayout::PRESENT_SRC_KHR;
            self.device
                .cmd_write_timestamp(cmd, vk::PipelineStageFlags::BOTTOM_OF_PIPE, self.queries, first_query + marks);
            self.frames[self.slot].marks = marks + 1;
            self.device.end_command_buffer(cmd).ok();

            let frame = &mut self.frames[self.slot];
            let rendered = self.swapchain.as_ref().unwrap().rendered[image_index as usize];
            let waits = [frame.acquired];
            let stages = [vk::PipelineStageFlags::ALL_COMMANDS];
            let signals = [rendered];
            let cmds = [cmd];
            let submit = vk::SubmitInfo::default()
                .wait_semaphores(&waits)
                .wait_dst_stage_mask(&stages)
                .command_buffers(&cmds)
                .signal_semaphores(&signals);
            self.device.reset_fences(&[frame.fence]).ok();
            if let Err(e) = self.device.queue_submit(self.queue, &[submit], frame.fence) {
                log::error!("vkQueueSubmit: {e:?}");
            }
            frame.waited = false;

            let swapchains = [self.swapchain.as_ref().unwrap().raw];
            let indices = [image_index];
            let wait = [rendered];
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&wait)
                .swapchains(&swapchains)
                .image_indices(&indices);
            match self.swapchain_fn.queue_present(self.queue, &present) {
                Ok(suboptimal) if !suboptimal || self.turned => {}
                Ok(_) | Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.dirty_swapchain = true,
                Err(e) => log::error!("vkQueuePresentKHR: {e:?}"),
            }
        }
        self.slot = (self.slot + 1) % FRAMES;
        self.save_pipeline_cache();
    }

    fn request_capture(&mut self) {
        self.capture_requested = true;
    }

    fn gpu_times(&self) -> &[f32] {
        &self.gpu_times
    }

    fn take_capture(&mut self) -> Option<Capture> {
        let (buf, alloc, w, h, fmt) = self.capture.take()?;
        unsafe { self.device.device_wait_idle().ok() };
        let mut rgba = alloc.mapped_slice().unwrap()[..(w * h * 4) as usize].to_vec();
        if matches!(fmt, vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM) {
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        self.defer(Deferred::Buffer(buf, alloc));
        Some(Capture { width: w, height: h, rgba })
    }

    fn wait_idle(&mut self) {
        unsafe { self.device.device_wait_idle().ok() };
    }
}

impl Drop for VulkanBackend {
    fn drop(&mut self) {
        for t in self.compile_threads.drain(..) {
            let _ = t.join();
        }
        unsafe {
            self.device.device_wait_idle().ok();
            for i in 0..self.frames.len() {
                let deferred = std::mem::take(&mut self.frames[i].deferred);
                for d in deferred {
                    self.destroy_now(d);
                }
                for (buffer, alloc, _) in std::mem::take(&mut self.frames[i].staging.chunks) {
                    self.device.destroy_buffer(buffer, None);
                    self.allocator.free(alloc).ok();
                }
                let f = &self.frames[i];
                for &p in &f.set_pools {
                    self.device.destroy_descriptor_pool(p, None);
                }
                for &fb in &f.framebuffers {
                    self.device.destroy_framebuffer(fb, None);
                }
                self.device.destroy_command_pool(f.pool, None);
                self.device.destroy_semaphore(f.acquired, None);
                self.device.destroy_fence(f.fence, None);
            }
            self.device.destroy_query_pool(self.queries, None);
            if let Some((buf, alloc, ..)) = self.capture.take() {
                self.device.destroy_buffer(buf, None);
                self.allocator.free(alloc).ok();
            }
            for i in 0..self.buffers.items.len() as u32 {
                if let Some(b) = self.buffers.remove(i) {
                    self.device.destroy_buffer(b.raw, None);
                    self.allocator.free(b.alloc).ok();
                }
            }
            for i in 0..self.textures.items.len() as u32 {
                if let Some(t) = self.textures.remove(i) {
                    self.device.destroy_image_view(t.view, None);
                    if t.pool.is_none() {
                        self.device.destroy_image(t.image, None);
                        if let Some(alloc) = t.alloc { self.allocator.free(alloc).ok(); }
                    }
                    if let Some(render) = t.render {
                        self.device.destroy_image_view(render.view, None);
                        self.device.destroy_image(render.image, None);
                        self.allocator.free(render.alloc).ok();
                    }
                }
            }
            for pool in self.texture_pools.iter_mut().filter_map(Option::take) {
                self.device.destroy_image_view(pool.view, None);
                self.device.destroy_image(pool.image, None);
                self.allocator.free(pool.alloc).ok();
            }
            if self.texture_info_buffer != vk::Buffer::null() {
                self.device.destroy_buffer(self.texture_info_buffer, None);
                if let Some(alloc) = self.texture_info_alloc.take() { self.allocator.free(alloc).ok(); }
            }
            if self.blank_image != vk::Image::null() {
                self.device.destroy_image_view(self.blank_view, None);
                self.device.destroy_image(self.blank_image, None);
                if let Some(alloc) = self.blank_alloc.take() { self.allocator.free(alloc).ok(); }
            }
            for i in 0..self.pipelines.items.len() as u32 {
                if let Some(p) = self.pipelines.remove(i) {
                    self.device.destroy_pipeline(p.raw, None);
                    self.device.destroy_pipeline_layout(p.layout, None);
                    self.device
                        .destroy_descriptor_set_layout(p.set_layout, None);
                }
            }
            for s in self.samplers {
                self.device.destroy_sampler(s, None);
            }
            for (_, p) in self.passes.drain() {
                self.device.destroy_render_pass(p, None);
            }
            self.save_pipeline_cache();
            self.device
                .destroy_pipeline_cache(self.pipeline_cache, None);
            self.device.destroy_descriptor_pool(self.global_pool, None);
            self.device.destroy_descriptor_pool(self.sampler_pool, None);
            self.device
                .destroy_descriptor_set_layout(self.sampler_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.global_layout, None);
            if let Some(sc) = self.swapchain.take() {
                self.destroy_swapchain(sc);
            }
            ManuallyDrop::drop(&mut self.allocator);
            self.device.destroy_device(None);
            self.surface_fn.destroy_surface(self.surface, None);
            if let Some((f, m)) = self.debug.take() {
                f.destroy_debug_utils_messenger(m, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

#[cfg(test)]
mod tests {
    /// Every sampled image of a texture picked per pixel ends up marked, whatever naga does.
    #[test]
    fn sampled_images_of_varying_textures_are_non_uniform() {
        let shader = weft_render::Shader::from_wgsl(
            "test",
            "@fragment fn fs(@location(0) @interpolate(flat) t: u32, @location(1) uv: vec2<f32>) -> @location(0) vec4<f32> {
                return textureSampleLevel(textures[t], nearest_clamp, uv, 0.0);
            }",
        )
        .unwrap();
        let options = naga::back::spv::PipelineOptions { shader_stage: naga::ShaderStage::Fragment, entry_point: "fs".into() };
        let mut words = naga::back::spv::write_vec(&shader.module, &shader.info, &Default::default(), Some(&options)).unwrap();
        super::non_uniform_samples(&mut words);
        let (mut marked, mut sampled) = (Vec::new(), Vec::new());
        let mut at = 5;
        while at < words.len() {
            let count = (words[at] >> 16) as usize;
            match words[at] & 0xffff {
                71 if words[at + 2] == 5300 => marked.push(words[at + 1]),
                86 => sampled.push(words[at + 2]),
                _ => {}
            }
            at += count;
        }
        assert!(!sampled.is_empty());
        assert!(sampled.iter().all(|s| marked.contains(s)), "sampled {sampled:?}, marked {marked:?}");
    }
}
