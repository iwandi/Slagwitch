//! Meshes and meshlets (spec 07 §6.1, §7; Q17: own greedy builder for M8a). The primitives and
//! the meshlet builder are the render module's Slang kernels (`render/kernels/mesh.slang`, spec 15
//! C3); this file holds their data and calls them. Meshlets hold ≤ 64 vertices / ≤ 124 triangles,
//! with a bounding sphere and a normal cone in the meshoptimizer convention (`cone.w` = sin of
//! the widened half angle, 1 = no cone).
use se_slang::kernel::{KernelLib, Outputs};
use std::path::PathBuf;

pub const MAX_VERTICES: usize = 64;
pub const MAX_TRIANGLES: usize = 124;
/// Meshlets per group: the meshlet cull culls one group per draw (one bit per meshlet), so a
/// mesh of any size is drawn as one draw per visible group.
pub const GROUP_MESHLETS: usize = 32;

/// The render module's kernel files (mesh generators, meshlets).
pub fn kernel_files() -> Vec<PathBuf> {
    vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("render/kernels/mesh.slang")]
}

/// Vertex as stored in the fabric (`MeshVertex` asset, C layout, 48 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// xyz, w = bitangent sign (0 when the mesh has no tangents).
    pub tangent: [f32; 4],
}

impl Vertex {
    pub fn new(pos: [f32; 3], normal: [f32; 3]) -> Vertex {
        Vertex { pos, normal, ..Default::default() }
    }
}

/// Indexed triangle mesh, counter-clockwise front faces (right-handed, seen from outside).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    /// Coarser levels of detail, finest first (selected by the GPU cull from projected size).
    pub lods: Vec<Mesh>,
}

/// GPU layout of one meshlet (matches `Meshlet` in render.slang).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Meshlet {
    pub sphere: [f32; 4],
    pub cone: [f32; 4],
    pub vertex_offset: u32,
    pub triangle_offset: u32,
    pub vertex_count: u32,
    pub triangle_count: u32,
}

/// A group of up to `GROUP_MESHLETS` consecutive meshlets (`MeshGroup` asset, 24 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[repr(C)]
pub struct Group {
    pub sphere: [f32; 4],
    pub first: u32,
    pub count: u32,
}

/// A mesh's meshlets: local vertex lists (indices into the mesh's vertices), packed local
/// triangles (one u32 per triangle, 3 × u8) and the groups that draw them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meshlets {
    pub meshlets: Vec<Meshlet>,
    pub vertices: Vec<u32>,
    pub triangles: Vec<u32>,
    pub groups: Vec<Group>,
    pub sphere: [f32; 4],
}

/// The `vertices` / `indices` outputs of a mesh kernel.
pub(crate) fn mesh_of(out: &Outputs) -> Result<Mesh, String> {
    Ok(Mesh { vertices: out.get("vertices")?, indices: out.get("indices")?, lods: Vec::new() })
}

/// Rings of a sphere taken from its segments (`mesh_sphere`).
pub(crate) const DERIVED_RINGS: u32 = u32::MAX;

impl Mesh {
    /// Unit cube centered at the origin (24 vertices, flat normals).
    pub fn cube(k: &mut KernelLib) -> Result<Mesh, String> {
        mesh_of(&k.call("mesh_box")?.uniform("size", &[-1.0f32; 3])?.run()?)
    }

    /// A flat-shaded convex mesh from triangles over `points` (counter-clockwise seen from
    /// outside), e.g. a physics hull.
    pub fn convex(k: &mut KernelLib, points: &[[f32; 3]], triangles: &[[u32; 3]]) -> Result<Mesh, String> {
        mesh_of(&k.call("mesh_convex")?.input("points", points)?.input("triangles", triangles)?.run()?)
    }

    /// Unit-radius UV sphere (at least 6 segments and 4 rings).
    pub fn sphere(k: &mut KernelLib, segments: u32, rings: u32) -> Result<Mesh, String> {
        sphere_level(k, -1.0, segments, rings, 0)
    }

    /// Capsule along y: hemispheres of `radius` at `±half_height`, joined by a cylinder. `rings`
    /// counts the rings of the full sphere (even).
    pub fn capsule(k: &mut KernelLib, radius: f32, half_height: f32, segments: u32, rings: u32) -> Result<Mesh, String> {
        let call = k.call("mesh_capsule")?.uniform("radius", &radius)?.uniform("half_height", &half_height)?;
        mesh_of(&call.uniform("segments", &segments)?.uniform("rings", &rings)?.run()?)
    }

    /// UV sphere with `levels - 1` coarser levels (segments and rings halved per level, at
    /// least 6 × 4).
    pub fn sphere_lods(k: &mut KernelLib, segments: u32, rings: u32, levels: u32) -> Result<Mesh, String> {
        sphere_lods(k, -1.0, segments, rings, levels)
    }

    /// Square of side 1 in the XZ plane, facing +Y, `n` × `n` cells.
    pub fn plane(k: &mut KernelLib, n: u32) -> Result<Mesh, String> {
        mesh_of(&k.call("mesh_plane")?.uniform("n", &n)?.uniform("size", &[-1.0f32; 2])?.run()?)
    }

    /// Greedy meshlets in index order (≤ 64 vertices, ≤ 124 triangles each): the kernel
    /// `meshlet_build`.
    pub fn meshlets(&self, k: &mut KernelLib) -> Result<Meshlets, String> {
        let out = k.call("meshlet_build")?.input("vertices", &self.vertices)?.input("indices", &self.indices)?.run()?;
        Ok(Meshlets {
            meshlets: out.get("meshlets")?,
            vertices: out.get("meshlet_vertices")?,
            triangles: out.get("meshlet_triangles")?,
            groups: out.get("groups")?,
            sphere: out.get::<[f32; 4]>("sphere")?.first().copied().ok_or("meshlet_build wrote no sphere")?,
        })
    }
}

/// One level of a UV sphere (`radius` < 0: unscaled).
pub(crate) fn sphere_level(k: &mut KernelLib, radius: f32, segments: u32, rings: u32, level: u32) -> Result<Mesh, String> {
    let call = k.call("mesh_sphere")?.uniform("radius", &radius)?.uniform("segments", &segments)?;
    mesh_of(&call.uniform("rings", &rings)?.uniform("level", &level)?.run()?)
}

/// A UV sphere and `levels - 1` coarser levels (`radius` < 0: unscaled).
pub(crate) fn sphere_lods(k: &mut KernelLib, radius: f32, segments: u32, rings: u32, levels: u32) -> Result<Mesh, String> {
    let mut m = sphere_level(k, radius, segments, rings, 0)?;
    for l in 1..levels {
        m.lods.push(sphere_level(k, radius, segments, rings, l)?);
    }
    Ok(m)
}
