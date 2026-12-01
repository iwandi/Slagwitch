//! Mesh and material assets in the fabric (spec 07 §7, A0 asset blobs): the render module's
//! asset types (`render/schema/assets.ron`). A mesh is a `Mesh` record (one element) naming its
//! data blobs (vertices, meshlets, meshlet vertices and triangles, meshlet groups); its id is what
//! `Renderable.mesh` holds. The GPU reads all of it from the fabric mirror, so meshes stored while
//! running are drawn after the next mirror sync. Load-time work: allocates.
use crate::mesh::{Group, Mesh, Meshlet, Vertex};
use se_fabric::Fabric;
use se_slang::kernel::KernelLib;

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

/// `Texture.format`.
pub const TEXTURE_RGBA8: u32 = 0;
pub const TEXTURE_RGBA8_SRGB: u32 = 1;

/// `Texture` record (C layout, 16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextureRecord {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub pixels: u32,
}

/// `SdfAtlas` record (C layout, 48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SdfAtlasRecord {
    pub texture: u32,
    pub glyphs: u32,
    pub glyph_count: u32,
    pub kerning: u32,
    pub kerning_count: u32,
    pub em: f32,
    pub range: f32,
    pub ascender: f32,
    pub descender: f32,
    pub line_height: f32,
    pub size: [f32; 2],
}

/// `SdfGlyph` record (C layout, 40 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SdfGlyphRecord {
    pub key: u32,
    pub advance: f32,
    pub plane: [f32; 4],
    pub uv: [f32; 4],
}

/// `SdfKerning` record (C layout, 8 bytes): `pair` = first << 16 | second.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SdfKerningRecord {
    pub pair: u32,
    pub k: f32,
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
    pub texture: u32,
    pub texture_pixels: u32,
    pub sdf_atlas: u32,
    pub sdf_glyph: u32,
    pub sdf_kerning: u32,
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
            texture: t("Texture", size_of::<TextureRecord>())?,
            texture_pixels: t("TexturePixels", 4)?,
            sdf_atlas: t("SdfAtlas", size_of::<SdfAtlasRecord>())?,
            sdf_glyph: t("SdfGlyph", size_of::<SdfGlyphRecord>())?,
            sdf_kerning: t("SdfKerning", size_of::<SdfKerningRecord>())?,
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

/// Stores an RGBA8 texture (`width` x `height`, rows top to bottom); returns its id, which is
/// also its bindless index on the GPU.
pub fn store_texture(f: &mut Fabric, width: u32, height: u32, format: u32, rgba: &[u8]) -> Result<u32, String> {
    let t = AssetTypes::of(f)?;
    if rgba.len() != width as usize * height as usize * 4 || width == 0 || height == 0 {
        return Err(format!("texture of {width}x{height} needs {} bytes, got {}", width as usize * height as usize * 4, rgba.len()));
    }
    let pixels = add(f, t.texture_pixels, rgba)?;
    add(f, t.texture, bytes(&[TextureRecord { width, height, format, pixels }]))
}

/// The record of texture `id`.
pub fn texture_record(f: &Fabric, id: u32) -> Option<TextureRecord> {
    let t = AssetTypes::of(f).ok()?;
    let b = f.asset(t.texture, id)?;
    (b.len() == size_of::<TextureRecord>()).then(|| unsafe { (b.as_ptr() as *const TextureRecord).read_unaligned() })
}

/// Replaces the pixels of texture `id` (same size) between frames without a host write: the
/// renderer uploads the image again before its next frame (spec 11 §4).
pub fn update_texture(rt: &mut se_exec::runtime::Runtime, id: u32, rgba: &[u8]) -> Result<(), String> {
    let t = AssetTypes::of(rt.fabric())?;
    let rec = texture_record(rt.fabric(), id).ok_or_else(|| format!("no texture {id}"))?;
    if rgba.len() != rec.width as usize * rec.height as usize * 4 {
        return Err(format!("texture {id} is {}x{}", rec.width, rec.height));
    }
    rt.update_asset(t.texture_pixels, rec.pixels, rgba).map_err(|e| format!("{e:?}"))
}

/// Stores an SDF atlas: its RGBA8 texture, glyphs (sorted by key) and kerning (sorted by pair);
/// `rec` names the blobs it gets. Returns the atlas id (what `UiText.font` and `UiIcon.atlas` hold).
pub fn store_sdf_atlas(
    f: &mut Fabric,
    width: u32,
    height: u32,
    rgba: &[u8],
    glyphs: &[SdfGlyphRecord],
    kerning: &[SdfKerningRecord],
    mut rec: SdfAtlasRecord,
) -> Result<u32, String> {
    let t = AssetTypes::of(f)?;
    rec.texture = store_texture(f, width, height, TEXTURE_RGBA8, rgba)?;
    rec.glyphs = add(f, t.sdf_glyph, bytes(glyphs))?;
    rec.glyph_count = glyphs.len() as u32;
    rec.kerning = add(f, t.sdf_kerning, bytes(kerning))?;
    rec.kerning_count = kerning.len() as u32;
    rec.size = [width as f32, height as f32];
    add(f, t.sdf_atlas, bytes(&[rec]))
}

/// The data blobs of one mesh level and its record (LODs and material filled in by the caller);
/// the meshlets from the kernel `meshlet_build`.
fn store_level(f: &mut Fabric, k: &mut KernelLib, t: &AssetTypes, m: &Mesh) -> Result<MeshRecord, String> {
    if !m.indices.len().is_multiple_of(3) || m.indices.iter().any(|&i| i as usize >= m.vertices.len()) {
        return Err("mesh indices are not triangles over its vertices".into());
    }
    // the kernel's output chunks go into the fabric blobs directly (one copy each)
    let out = k.call("meshlet_build")?.input("vertices", &m.vertices)?.input("indices", &m.indices)?.run()?;
    let parts = |f: &mut Fabric, ty: u32, name: &str| -> Result<u32, String> {
        f.add_asset_parts(ty, &out.chunks(name)?).map_err(|e| format!("storing a mesh asset: {e:?}"))
    };
    Ok(MeshRecord {
        sphere: out.get::<[f32; 4]>("sphere")?.first().copied().ok_or("meshlet_build wrote no sphere")?,
        vertices: add(f, t.vertex, bytes(&m.vertices))?,
        meshlets: parts(f, t.meshlet, "meshlets")?,
        meshlet_vertices: parts(f, t.meshlet_vertex, "meshlet_vertices")?,
        meshlet_triangles: parts(f, t.meshlet_triangle, "meshlet_triangles")?,
        groups: parts(f, t.group, "groups")?,
        group_count: out.len("groups")? as u32,
        meshlet_count: out.len("meshlets")? as u32,
        lod_first: 0,
        lod_count: 0,
        material: NONE,
    })
}

/// Stores `meshes` (with their LOD chains) and returns their ids, consecutive in order: the
/// first call on a fabric gives them ids 0.. like the M8a mesh table. Each mesh gets material
/// `materials[i]` if given (else none). `k`: the render module's kernels (meshlets).
pub fn store_meshes(f: &mut Fabric, k: &mut KernelLib, meshes: &[Mesh], materials: &[u32]) -> Result<Vec<u32>, String> {
    let t = AssetTypes::of(f)?;
    // the records of the meshes first, so their ids are consecutive; LOD levels follow
    let ids: Vec<u32> = (0..meshes.len()).map(|_| add(f, t.mesh, bytes(&[MeshRecord::default()]))).collect::<Result<_, _>>()?;
    for (i, m) in meshes.iter().enumerate() {
        let mut rec = store_level(f, k, &t, m)?;
        rec.material = materials.get(i).copied().unwrap_or(NONE);
        let mut lod_ids = Vec::new();
        for l in &m.lods {
            let mut lr = store_level(f, k, &t, l)?;
            lr.material = rec.material;
            lod_ids.push(add(f, t.mesh, bytes(&[lr]))?);
        }
        if let Some(&first) = lod_ids.first() {
            rec.lod_first = first;
            rec.lod_count = lod_ids.len() as u32;
        }
        f.set_asset(t.mesh, ids[i], bytes(&[rec])).map_err(|e| format!("{e:?}"))?;
    }
    Ok(ids)
}

/// Replaces mesh `id` (and its LOD chain) with `m`: new data blobs, the same id. The old blobs
/// stay, unused.
pub fn replace_mesh(f: &mut Fabric, k: &mut KernelLib, id: u32, m: &Mesh, material: u32) -> Result<(), String> {
    let t = AssetTypes::of(f)?;
    if id >= f.asset_count(t.mesh) {
        return Err(format!("no mesh {id}"));
    }
    let mut rec = store_level(f, k, &t, m)?;
    rec.material = material;
    let mut lod_ids = Vec::new();
    for l in &m.lods {
        let mut lr = store_level(f, k, &t, l)?;
        lr.material = material;
        lod_ids.push(add(f, t.mesh, bytes(&[lr]))?);
    }
    if let Some(&first) = lod_ids.first() {
        rec.lod_first = first;
        rec.lod_count = lod_ids.len() as u32;
    }
    f.set_asset(t.mesh, id, bytes(&[rec])).map_err(|e| format!("{e:?}"))
}

/// Stores one mesh; returns its id.
pub fn store_mesh(f: &mut Fabric, k: &mut KernelLib, m: &Mesh, material: u32) -> Result<u32, String> {
    Ok(store_meshes(f, k, std::slice::from_ref(m), &[material])?[0])
}
