//! Mesh and material assets in the fabric (spec 07 §7, A0 asset blobs): the render module's
//! asset types (`render/schema/assets.ron`). A mesh is a `Mesh` record (one element) naming its
//! data blobs (vertices, meshlets, meshlet vertices and triangles, meshlet groups); its id is what
//! `Renderable.mesh` holds. The GPU reads all of it from the fabric mirror, so meshes stored while
//! running are drawn after the next mirror sync. Load-time work: allocates.
use crate::mesh::{Group, Mesh, Meshlet, Vertex};
use se_fabric::Fabric;

/// No asset (a mesh without material, a material without texture).
pub const NONE: u32 = u32::MAX;

/// `Mesh` record (C layout, 56 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshRecord {
    pub sphere: [f32; 4],
    pub vertices: u32,
    pub meshlets: u32,
    pub meshlet_vertices: u32,
    pub meshlet_triangles: u32,
    pub groups: u32,
    pub group_count: u32,
    pub meshlet_count: u32,
    pub lod_first: u32,
    pub lod_count: u32,
    pub material: u32,
}

/// `Material` record (C layout, 48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialRecord {
    pub base_color: [f32; 4],
    pub emissive: [f32; 3],
    pub metallic: f32,
    pub roughness: f32,
    pub base_color_texture: u32,
    pub normal_texture: u32,
    pub flags: u32,
}

impl Default for MaterialRecord {
    fn default() -> Self {
        MaterialRecord {
            base_color: [1.0; 4],
            emissive: [0.0; 3],
            metallic: 0.0,
            roughness: 1.0,
            base_color_texture: NONE,
            normal_texture: NONE,
            flags: 0,
        }
    }
}

/// `Material.flags`.
pub const MATERIAL_DOUBLE_SIDED: u32 = 1;
pub const MATERIAL_ALPHA_BLEND: u32 = 2;
pub const MATERIAL_ALPHA_MASK: u32 = 4;

/// The render module's asset type ids in one fabric's schema.
#[derive(Clone, Copy, Debug)]
pub struct AssetTypes {
    pub mesh: u32,
    pub vertex: u32,
    pub meshlet: u32,
    pub meshlet_vertex: u32,
    pub meshlet_triangle: u32,
    pub group: u32,
    pub material: u32,
    pub texture_source: u32,
}

impl AssetTypes {
    /// Looks the types up and checks their layouts against the Rust records.
    pub fn of(f: &Fabric) -> Result<AssetTypes, String> {
        let s = f.schema();
        let t = |name: &str, size: usize| -> Result<u32, String> {
            let c = s
                .find_component(name)
                .filter(|&c| s.is_asset(c))
                .ok_or_else(|| format!("no asset type {name}: add the render module (se-render/render) to the project's engine.ron"))?;
            if s.c_stride(c) != size {
                return Err(format!("asset type {name} is {} bytes, the renderer expects {size}", s.c_stride(c)));
            }
            Ok(c)
        };
        Ok(AssetTypes {
            mesh: t("Mesh", size_of::<MeshRecord>())?,
            vertex: t("MeshVertex", size_of::<Vertex>())?,
            meshlet: t("Meshlet", size_of::<Meshlet>())?,
            meshlet_vertex: t("MeshletVertex", 4)?,
            meshlet_triangle: t("MeshletTriangle", 4)?,
            group: t("MeshGroup", size_of::<Group>())?,
            material: t("Material", size_of::<MaterialRecord>())?,
            texture_source: t("TextureSource", 1)?,
        })
    }
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) }
}

fn add(f: &mut Fabric, ty: u32, b: &[u8]) -> Result<u32, String> {
    f.add_asset(ty, b).map_err(|e| format!("storing a mesh asset: {e:?}"))
}

/// Number of meshes in the fabric (valid `Renderable.mesh` values are below it).
pub fn mesh_count(f: &Fabric) -> u32 {
    AssetTypes::of(f).map_or(0, |t| f.asset_count(t.mesh))
}

/// The record of mesh `id`.
pub fn mesh_record(f: &Fabric, id: u32) -> Option<MeshRecord> {
    let t = AssetTypes::of(f).ok()?;
    let b = f.asset(t.mesh, id)?;
    (b.len() == size_of::<MeshRecord>()).then(|| unsafe { (b.as_ptr() as *const MeshRecord).read_unaligned() })
}

/// Stores a material; returns its id.
pub fn store_material(f: &mut Fabric, m: &MaterialRecord) -> Result<u32, String> {
    let t = AssetTypes::of(f)?;
    add(f, t.material, bytes(std::slice::from_ref(m)))
}

/// Stores where a texture comes from (a path, or `*k` for an embedded image); returns its id.
pub fn store_texture_source(f: &mut Fabric, source: &str) -> Result<u32, String> {
    let t = AssetTypes::of(f)?;
    add(f, t.texture_source, source.as_bytes())
}

/// The data blobs of one mesh level and its record (LODs and material filled in by the caller).
fn store_level(f: &mut Fabric, t: &AssetTypes, m: &Mesh) -> Result<MeshRecord, String> {
    if !m.indices.len().is_multiple_of(3) || m.indices.iter().any(|&i| i as usize >= m.vertices.len()) {
        return Err("mesh indices are not triangles over its vertices".into());
    }
    let ml = m.meshlets();
    Ok(MeshRecord {
        sphere: ml.sphere,
        vertices: add(f, t.vertex, bytes(&m.vertices))?,
        meshlets: add(f, t.meshlet, bytes(&ml.meshlets))?,
        meshlet_vertices: add(f, t.meshlet_vertex, bytes(&ml.vertices))?,
        meshlet_triangles: add(f, t.meshlet_triangle, bytes(&ml.triangles))?,
        groups: add(f, t.group, bytes(&ml.groups))?,
        group_count: ml.groups.len() as u32,
        meshlet_count: ml.meshlets.len() as u32,
        lod_first: 0,
        lod_count: 0,
        material: NONE,
    })
}

/// Stores `meshes` (with their LOD chains) and returns their ids, consecutive in order: the
/// first call on a fabric gives them ids 0.. like the M8a mesh table. Each mesh gets material
/// `materials[i]` if given (else none).
pub fn store_meshes(f: &mut Fabric, meshes: &[Mesh], materials: &[u32]) -> Result<Vec<u32>, String> {
    let t = AssetTypes::of(f)?;
    // the records of the meshes first, so their ids are consecutive; LOD levels follow
    let ids: Vec<u32> = (0..meshes.len()).map(|_| add(f, t.mesh, bytes(&[MeshRecord::default()]))).collect::<Result<_, _>>()?;
    for (k, m) in meshes.iter().enumerate() {
        let mut rec = store_level(f, &t, m)?;
        rec.material = materials.get(k).copied().unwrap_or(NONE);
        let mut lod_ids = Vec::new();
        for l in &m.lods {
            let mut lr = store_level(f, &t, l)?;
            lr.material = rec.material;
            lod_ids.push(add(f, t.mesh, bytes(&[lr]))?);
        }
        if let Some(&first) = lod_ids.first() {
            rec.lod_first = first;
            rec.lod_count = lod_ids.len() as u32;
        }
        f.set_asset(t.mesh, ids[k], bytes(&[rec])).map_err(|e| format!("{e:?}"))?;
    }
    Ok(ids)
}

/// Stores one mesh; returns its id.
pub fn store_mesh(f: &mut Fabric, m: &Mesh, material: u32) -> Result<u32, String> {
    Ok(store_meshes(f, std::slice::from_ref(m), &[material])?[0])
}
