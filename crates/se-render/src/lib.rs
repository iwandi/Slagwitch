//! Slang-Eng GPU-resident rendering (spec 07, M8a): Vulkan through ash, a dense fabric mirror at
//! identical arena offsets with change-driven uploads, GPU instance culling and a task/mesh-shader
//! meshlet draw path.
pub mod gpu;
pub mod mesh;
pub mod mirror;
pub mod png;
mod renderer;
pub mod shader;
pub mod win32;

pub use gpu::validation_counts;
pub use mesh::Mesh;
pub use mirror::{Mirror, UploadStats};
pub use renderer::{Camera, Culling, FrameReport, GpuStats, Probe, RenderConfig, Renderer, Target, view_projection};
