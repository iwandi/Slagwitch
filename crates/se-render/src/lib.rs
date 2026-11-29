//! Slang-Eng GPU-resident rendering (spec 07, M8a): Vulkan through ash, a dense fabric mirror at
//! identical arena offsets with change-driven uploads, GPU instance culling and a task/mesh-shader
//! meshlet draw path; meshes and materials are fabric assets (spec 07 §7).
pub mod assets;
pub mod gpu;
pub mod mesh;
pub mod mirror;
pub mod png;
mod renderer;
pub mod shader;
pub mod win32;

pub use assets::{AssetTypes, MaterialRecord, MeshRecord, store_material, store_mesh, store_meshes, store_texture_source};
pub use gpu::validation_counts;
pub use mesh::{Mesh, Vertex};
pub use mirror::{Mirror, UploadStats};
pub use renderer::{Camera, Culling, FrameReport, GpuStats, Probe, RenderConfig, Renderer, Target, view_projection};
