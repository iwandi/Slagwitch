//! Slang-Eng asset import (spec 07 §7): loads models through Assimp (glTF, FBX, OBJ, Collada, PLY,
//! STL) and stores them in the fabric as the render module's assets: meshes (with meshlets and
//! meshlet groups), materials, texture sources, and the model's node hierarchy. Stored models live
//! in arena blocks like every asset blob, so snapshots and reloads keep them, and the GPU mirror
//! carries the meshes to the renderer. Host service (D9), load-time work.
//!
//! ```ignore
//! let model = se_import::import(rt.fabric_mut(), &mut kernels, "crate.glb".as_ref())?;
//! let ids = se_import::spawn_model(rt.fabric_mut(), model.id, "prop", Placement::default())?;
//! ```
mod ffi;

use se_fabric::Fabric;
use se_render::assets::{AssetTypes, MATERIAL_ALPHA_BLEND, MATERIAL_ALPHA_MASK, MATERIAL_DOUBLE_SIDED, NONE};
use se_render::{MaterialRecord, Mesh, Vertex};
use se_slang::kernel::KernelLib;
use std::path::Path;

/// One mesh of a scene: triangles with normals, UVs (set 0) and tangents where the file has them.
#[derive(Clone, Debug)]
pub struct SceneMesh {
    pub name: String,
    pub mesh: Mesh,
    /// Index into `Scene::materials`.
    pub material: u32,
    /// Skinning bones in the file (not imported yet: skeletal animation is A2).
    pub bones: u32,
}

#[derive(Clone, Debug)]
pub struct SceneMaterial {
    pub name: String,
    pub record: MaterialRecord,
    /// Texture paths as the file names them (relative to it, or `*k` for embedded image k).
    pub base_color_texture: Option<String>,
    pub normal_texture: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SceneNode {
    pub name: String,
    /// Index of the parent node (parents come first).
    pub parent: Option<u32>,
    /// Transform relative to the parent, row-major (column vectors: translation in the last column).
    pub local: [f32; 16],
    /// Indices into `Scene::meshes`.
    pub meshes: Vec<u32>,
}

/// A loaded file.
#[derive(Clone, Debug)]
pub struct Scene {
    pub meshes: Vec<SceneMesh>,
    pub materials: Vec<SceneMaterial>,
    pub nodes: Vec<SceneNode>,
}

impl Scene {
    /// Loads a model file with Assimp (triangulated, smooth normals where missing, tangents,
    /// joined vertices in cache-friendly order; points and lines dropped).
    pub fn load(path: &Path) -> Result<Scene, String> {
        let h = ffi::Import::open(path)?;
        let meshes = (0..h.mesh_count())
            .map(|i| {
                let (info, pos, normal, uv, tangent, indices) = h.mesh(i);
                let n = info.vertices as usize;
                let vertices = (0..n)
                    .map(|v| Vertex {
                        pos: [pos[3 * v], pos[3 * v + 1], pos[3 * v + 2]],
                        normal: [normal[3 * v], normal[3 * v + 1], normal[3 * v + 2]],
                        uv: [uv[2 * v], uv[2 * v + 1]],
                        tangent: [tangent[4 * v], tangent[4 * v + 1], tangent[4 * v + 2], tangent[4 * v + 3]],
                    })
                    .collect();
                SceneMesh {
                    name: ffi::cstr(&info.name),
                    mesh: Mesh { vertices, indices, lods: Vec::new() },
                    material: info.material,
                    bones: info.bones,
                }
            })
            .collect();
        let materials = (0..h.material_count())
            .map(|i| {
                let m = h.material(i);
                let tex = |b: &[u8]| Some(ffi::cstr(b)).filter(|s| !s.is_empty());
                let flags = if m.double_sided != 0 { MATERIAL_DOUBLE_SIDED } else { 0 }
                    | match m.alpha_mode {
                        1 => MATERIAL_ALPHA_BLEND,
                        2 => MATERIAL_ALPHA_MASK,
                        _ => 0,
                    };
                SceneMaterial {
                    name: ffi::cstr(&m.name),
                    record: MaterialRecord {
                        base_color: m.base_color,
                        emissive: m.emissive,
                        metallic: m.metallic,
                        roughness: m.roughness,
                        flags,
                        ..Default::default()
                    },
                    base_color_texture: tex(&m.base_color_texture),
                    normal_texture: tex(&m.normal_texture),
                }
            })
            .collect();
        let nodes = (0..h.node_count())
            .map(|i| {
                let (info, meshes) = h.node(i);
                SceneNode {
                    name: ffi::cstr(&info.name),
                    parent: (info.parent >= 0).then_some(info.parent as u32),
                    local: info.local,
                    meshes,
                }
            })
            .collect();
        Ok(Scene { meshes, materials, nodes })
    }

    /// World transform of node `i` (row-major).
    pub fn world(&self, i: u32) -> [f32; 16] {
        let n = &self.nodes[i as usize];
        match n.parent {
            Some(p) => mul(&self.world(p), &n.local),
            None => n.local,
        }
    }
}

/// A model stored in the fabric: the asset ids of its parts.
#[derive(Clone, Debug)]
pub struct Model {
    /// The `Model` asset (what `spawn_model` takes).
    pub id: u32,
    /// `Mesh` ids per scene mesh, `Material` ids per scene material.
    pub meshes: Vec<u32>,
    pub materials: Vec<u32>,
}

/// `ModelNode` record (C layout, 76 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct ModelNodeRecord {
    local: [f32; 16],
    parent: u32,
    first_mesh: u32,
    mesh_count: u32,
}

/// The model asset types (render module).
struct ModelTypes {
    model: u32,
    node: u32,
    mesh: u32,
}

impl ModelTypes {
    fn of(f: &Fabric) -> Result<ModelTypes, String> {
        let s = f.schema();
        let t = |name: &str, size: usize| -> Result<u32, String> {
            let c =
                s.find_component(name).filter(|&c| s.is_asset(c)).ok_or_else(|| format!("no asset type {name}: add the render module"))?;
            if s.c_stride(c) != size {
                return Err(format!("asset type {name} is {} bytes, se-import expects {size}", s.c_stride(c)));
            }
            Ok(c)
        };
        Ok(ModelTypes { model: t("Model", 8)?, node: t("ModelNode", size_of::<ModelNodeRecord>())?, mesh: t("ModelMesh", 4)? })
    }
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) }
}

/// Stores a loaded scene in the fabric: texture sources, materials, meshes (meshlets, groups) and
/// the model with its node hierarchy. `k`: the render module's kernels (meshlets).
pub fn store(f: &mut Fabric, k: &mut KernelLib, scene: &Scene) -> Result<Model, String> {
    AssetTypes::of(f)?; // the render module is there
    let mt = ModelTypes::of(f)?;
    let mut materials = Vec::new();
    for m in &scene.materials {
        let mut r = m.record;
        if let Some(t) = &m.base_color_texture {
            r.base_color_texture = se_render::store_texture_source(f, t)?;
        }
        if let Some(t) = &m.normal_texture {
            r.normal_texture = se_render::store_texture_source(f, t)?;
        }
        materials.push(se_render::store_material(f, &r)?);
    }
    let meshes: Vec<Mesh> = scene.meshes.iter().map(|m| m.mesh.clone()).collect();
    let mats: Vec<u32> = scene.meshes.iter().map(|m| materials.get(m.material as usize).copied().unwrap_or(NONE)).collect();
    let mesh_ids = se_render::store_meshes(f, k, &meshes, &mats)?;
    let mut nodes = Vec::new();
    let mut refs: Vec<u32> = Vec::new();
    for n in &scene.nodes {
        nodes.push(ModelNodeRecord {
            local: n.local,
            parent: n.parent.unwrap_or(NONE),
            first_mesh: refs.len() as u32,
            mesh_count: n.meshes.len() as u32,
        });
        refs.extend(n.meshes.iter().map(|&k| mesh_ids[k as usize]));
    }
    let err = |e| format!("storing the model: {e:?}");
    let node_blob = f.add_asset(mt.node, bytes(&nodes)).map_err(err)?;
    let mesh_blob = f.add_asset(mt.mesh, bytes(&refs)).map_err(err)?;
    let id = f.add_asset(mt.model, bytes(&[node_blob, mesh_blob])).map_err(err)?;
    Ok(Model { id, meshes: mesh_ids, materials })
}

/// `Scene::load` + `store`.
pub fn import(f: &mut Fabric, k: &mut KernelLib, path: &Path) -> Result<Model, String> {
    store(f, k, &Scene::load(path)?)
}

/// Where a spawned model goes: its root's transform.
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    pub pos: [f32; 3],
    pub rot: [f32; 4],
    pub scale: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Placement { pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], scale: 1.0 }
    }
}

/// Spawns one instance of `pattern` (with `Transform { pos, rot, scale }` and `Renderable { mesh }`)
/// per mesh of every node of stored model `model`, at the node's world transform under
/// `placement` (decomposed into translation, rotation and scale; shear is dropped). Returns the ids.
pub fn spawn_model(f: &mut Fabric, model: u32, pattern: &str, placement: Placement) -> Result<Vec<u32>, String> {
    let mt = ModelTypes::of(f)?;
    let rec = f.asset(mt.model, model).ok_or_else(|| format!("no model {model}"))?;
    let [node_blob, mesh_blob] = [u32::from_ne_bytes(rec[0..4].try_into().unwrap()), u32::from_ne_bytes(rec[4..8].try_into().unwrap())];
    let nb = f.asset(mt.node, node_blob).ok_or("model nodes missing")?;
    let nodes: Vec<ModelNodeRecord> = nb
        .as_chunks::<{ size_of::<ModelNodeRecord>() }>()
        .0
        .iter()
        .map(|c| unsafe { (c.as_ptr() as *const ModelNodeRecord).read_unaligned() })
        .collect();
    let refs: Vec<u32> =
        f.asset(mt.mesh, mesh_blob).ok_or("model meshes missing")?.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
    let root = trs_matrix(placement.pos, placement.rot, [placement.scale; 3]);
    let mut world: Vec<[f32; 16]> = Vec::with_capacity(nodes.len());
    for n in &nodes {
        let parent = if n.parent == NONE { root } else { world[n.parent as usize] };
        world.push(mul(&parent, &n.local));
    }
    let p = f.schema().find_pattern(pattern).ok_or_else(|| format!("no pattern {pattern}"))?;
    let count: u32 = nodes.iter().map(|n| n.mesh_count).sum();
    let mut ids = Vec::new();
    f.spawn(p, count, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
    let field = |f: &Fabric, n: &str| f.field(n).ok_or_else(|| format!("pattern {pattern} needs {n}"));
    let (fp, fr, fs, fm) =
        (field(f, "Transform.pos")?, field(f, "Transform.rot")?, field(f, "Transform.scale")?, field(f, "Renderable.mesh")?);
    let mut k = 0;
    for (n, w) in nodes.iter().zip(&world) {
        let (pos, rot, scale) = decompose(w);
        for &mesh in &refs[n.first_mesh as usize..(n.first_mesh + n.mesh_count) as usize] {
            let id = ids[k];
            f.write(id, fp, pos);
            f.write(id, fr, rot);
            f.write(id, fs, scale);
            f.write(id, fm, mesh);
            k += 1;
        }
    }
    Ok(ids)
}

// ---- row-major 4x4 transforms (column vectors) -------------------------------------------------
fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut o = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            o[r * 4 + c] = (0..4).map(|k| a[r * 4 + k] * b[k * 4 + c]).sum();
        }
    }
    o
}

/// The matrix of translation, rotation (quaternion x, y, z, w) and scale.
pub fn trs_matrix(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let [x, y, z, w] = q;
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ];
    let mut m = [0.0; 16];
    for i in 0..3 {
        for j in 0..3 {
            m[i * 4 + j] = r[i][j] * s[j];
        }
        m[i * 4 + 3] = t[i];
    }
    m[15] = 1.0;
    m
}

/// Translation, rotation and per-axis scale of an affine matrix (shear dropped).
pub fn decompose(m: &[f32; 16]) -> ([f32; 3], [f32; 4], [f32; 3]) {
    let t = [m[3], m[7], m[11]];
    let col = |j: usize| [m[j], m[4 + j], m[8 + j]];
    let len = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let mut s = [len(col(0)), len(col(1)), len(col(2))];
    let det = m[0] * (m[5] * m[10] - m[6] * m[9]) - m[1] * (m[4] * m[10] - m[6] * m[8]) + m[2] * (m[4] * m[9] - m[5] * m[8]);
    if det < 0.0 {
        s[0] = -s[0]; // a mirror: one negative scale
    }
    let r: Vec<[f32; 3]> = (0..3).map(|j| col(j).map(|x| if s[j] != 0.0 { x / s[j] } else { 0.0 })).collect();
    // rotation matrix (columns r[j]) to quaternion
    let (m00, m11, m22) = (r[0][0], r[1][1], r[2][2]);
    let (m01, m02, m10, m12, m20, m21) = (r[1][0], r[2][0], r[0][1], r[2][1], r[0][2], r[1][2]);
    let tr = m00 + m11 + m22;
    let q = if tr > 0.0 {
        let k = 0.5 / (tr + 1.0).sqrt();
        [(m21 - m12) * k, (m02 - m20) * k, (m10 - m01) * k, 0.25 / k]
    } else if m00 > m11 && m00 > m22 {
        let k = 2.0 * (1.0 + m00 - m11 - m22).sqrt();
        [0.25 * k, (m01 + m10) / k, (m02 + m20) / k, (m21 - m12) / k]
    } else if m11 > m22 {
        let k = 2.0 * (1.0 + m11 - m00 - m22).sqrt();
        [(m01 + m10) / k, 0.25 * k, (m12 + m21) / k, (m02 - m20) / k]
    } else {
        let k = 2.0 * (1.0 + m22 - m00 - m11).sqrt();
        [(m02 + m20) / k, (m12 + m21) / k, 0.25 * k, (m10 - m01) / k]
    };
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-12);
    (t, q.map(|x| x / l), s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_decompose_into_what_built_them() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let (t, q, s) = ([1.0, -2.0, 3.0], [0.0, h, 0.0, h], [2.0, 0.5, 3.0]);
        let (t2, q2, s2) = decompose(&trs_matrix(t, q, s));
        let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        assert!(near(&t2, &t) && near(&s2, &s) && (near(&q2, &q) || near(&q2.map(|x| -x), &q)), "{t2:?} {q2:?} {s2:?}");
    }
}
