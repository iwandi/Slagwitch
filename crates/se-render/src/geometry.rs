//! Generated meshes (spec 11 §3): the generators of `meshes/*.ron` (boxes, rounded boxes,
//! spheres, capsules, planes, extruded outlines with holes, lathes, ribbons, 3D text) and storing
//! them as named mesh assets that templates use (`"asset:mesh.<name>"`). Meshes can be
//! regenerated while running. The geometry is the render module's Slang kernels
//! (`render/kernels/mesh.slang`, spec 15 C3); this file maps config onto kernel calls. Load-time
//! work: allocates.
use crate::assets::{NONE, mesh_record, store_mesh};
use crate::mesh::{DERIVED_RINGS, Mesh, mesh_of, sphere_lods};
use se_schema::ui::{MeshGen, Outline, TextAlign};
use se_slang::kernel::KernelLib;

type V2 = [f32; 2];

/// Closed polylines of a line of text (em units, y up, the pen starting at 0) and its advance.
pub type TextOutline = (Vec<Vec<[f32; 2]>>, f32);

/// Glyph outlines for `Text3D`: `text` in font `font`, curves flattened to `tolerance` em.
pub trait OutlineSource {
    fn text_outline(&self, font: &str, text: &str, tolerance: f32) -> Result<TextOutline, String>;
}

/// `mesh_outline`'s shape uniform.
#[repr(C)]
#[derive(Clone, Copy)]
struct OutlineGen {
    kind: u32,
    n: u32,
    a: [f32; 4],
}

/// `mesh_extrude`'s uniform.
#[repr(C)]
#[derive(Clone, Copy)]
struct ExtrudeGen {
    height: f32,
    flat: u32,
    axes: u32,
    align: u32,
    advance: f32,
    scale: f32,
}

const EXTRUDE_XZ: u32 = 0;
const EXTRUDE_XY: u32 = 1;

/// Polygons as the kernels take them: the points of all and the end of each.
fn flatten(polys: &[Vec<V2>]) -> (Vec<V2>, Vec<u32>) {
    let mut pts = Vec::new();
    let mut ends = Vec::new();
    for p in polys {
        pts.extend_from_slice(p);
        ends.push(pts.len() as u32);
    }
    (pts, ends)
}

/// The points of an outline (counter-clockwise, y up): the kernel `mesh_outline` for shapes.
pub fn outline_points(k: &mut KernelLib, o: &Outline) -> Result<Vec<V2>, String> {
    let g = match *o {
        Outline::Points(ref p) => return Ok(p.iter().map(|&(x, y)| [x, y]).collect()),
        Outline::Star { points, outer, inner, twist } => OutlineGen { kind: 0, n: points, a: [outer, inner, twist, 0.0] },
        Outline::Polygon { sides, radius } => OutlineGen { kind: 1, n: sides, a: [radius, 0.0, 0.0, 0.0] },
        Outline::Circle { radius, segments } => OutlineGen { kind: 2, n: segments, a: [radius, 0.0, 0.0, 0.0] },
        Outline::RoundedRect { size, radius, segments } => OutlineGen { kind: 3, n: segments, a: [size.0, size.1, radius, 0.0] },
    };
    k.call("mesh_outline")?.uniform("g", &g)?.run()?.get("points")
}

/// Triangulates closed polygons with the kernel `mesh_triangulate`: outlines and holes by
/// nesting (even depth: outline, odd: hole), whatever their winding. Returns the points and
/// counter-clockwise triangles over them.
pub fn triangulate(k: &mut KernelLib, polys: &[Vec<V2>]) -> Result<(Vec<V2>, Vec<[u32; 3]>), String> {
    let (pts, ends) = flatten(polys);
    let out = k.call("mesh_triangulate")?.input("polys", &pts)?.input("ends", &ends)?.run()?;
    Ok((out.get("points")?, out.get("triangles")?))
}

fn extrude(k: &mut KernelLib, polys: &[Vec<V2>], g: ExtrudeGen) -> Result<Mesh, String> {
    let (pts, ends) = flatten(polys);
    mesh_of(&k.call("mesh_extrude")?.uniform("g", &g)?.input("polys", &pts)?.input("ends", &ends)?.run()?)
}

/// Generates one mesh; `outlines` supplies glyph outlines for `Text3D`.
pub fn generate(k: &mut KernelLib, g: &MeshGen, outlines: Option<&dyn OutlineSource>) -> Result<Mesh, String> {
    let plain = |height: f32, flat: bool, axes: u32| ExtrudeGen { height, flat: flat as u32, axes, align: 0, advance: 0.0, scale: 0.0 };
    Ok(match g {
        MeshGen::Box { size } => mesh_of(&k.call("mesh_box")?.uniform("size", &[size.0, size.1, size.2])?.run()?)?,
        MeshGen::RoundedBox { size, radius, segments } => {
            let call = k.call("mesh_rounded_box")?.uniform("size", &[size.0, size.1, size.2])?.uniform("radius", radius)?;
            mesh_of(&call.uniform("segments", segments)?.run()?)?
        }
        MeshGen::Sphere { radius, segments, rings, lods } => {
            sphere_lods(k, *radius, *segments, rings.unwrap_or(DERIVED_RINGS), (*lods).max(1))?
        }
        MeshGen::Capsule { radius, height, segments } => {
            // rings 0: from the segments (at least 6)
            Mesh::capsule(k, *radius, height * 0.5, *segments, 0)?
        }
        MeshGen::Plane { size } => mesh_of(&k.call("mesh_plane")?.uniform("n", &1u32)?.uniform("size", &[size.0, size.1])?.run()?)?,
        MeshGen::Extrude { points, shape, holes, height, flat } => {
            let outer = match (points, shape) {
                (Some(p), None) => p.iter().map(|&(x, y)| [x, y]).collect(),
                (None, Some(s)) => outline_points(k, s)?,
                _ => return Err("Extrude needs either points or shape".into()),
            };
            let mut polys = vec![outer];
            for h in holes {
                polys.push(outline_points(k, h)?);
            }
            extrude(k, &polys, plain(*height, *flat, EXTRUDE_XZ))?
        }
        MeshGen::Lathe { profile, segments } => {
            let profile: Vec<V2> = profile.iter().map(|&(r, y)| [r, y]).collect();
            mesh_of(&k.call("mesh_lathe")?.uniform("segments", segments)?.input("profile", &profile)?.run()?)?
        }
        MeshGen::Ribbon { points, width, height, closed } => {
            let points: Vec<V2> = points.iter().map(|&(x, y)| [x, y]).collect();
            let call = k.call("mesh_ribbon")?.uniform("width", width)?.uniform("closed", &(*closed as u32))?;
            let out = call.input("points", &points)?.run()?;
            let (pts, ends): (Vec<V2>, Vec<u32>) = (out.get("polys")?, out.get("ends")?);
            let mut polys = Vec::new();
            let mut first = 0;
            for e in ends {
                polys.push(pts[first..e as usize].to_vec());
                first = e as usize;
            }
            extrude(k, &polys, plain(*height, true, EXTRUDE_XZ))?
        }
        MeshGen::Text3D { font, text, size, depth, align } => {
            let src = outlines.ok_or("Text3D needs fonts (se_ui::Ui as the outline source)")?;
            let (polys, advance) = src.text_outline(font, text, 0.01)?;
            let align = match align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            };
            // standing in the XY plane, depth along Z (front face toward +Z)
            extrude(k, &polys, ExtrudeGen { height: *depth, flat: 1, axes: EXTRUDE_XY, align, advance, scale: *size })?
        }
    })
}

/// Generates and stores meshes as `mesh.<name>` assets; returns (asset name, mesh id) pairs for
/// `se_game::Game::name_asset`.
pub fn build_meshes(
    f: &mut se_fabric::Fabric,
    k: &mut KernelLib,
    meshes: &[(String, MeshGen)],
    outlines: Option<&dyn OutlineSource>,
) -> Result<Vec<(String, u32)>, String> {
    let mut out = Vec::new();
    for (name, g) in meshes {
        let m = generate(k, g, outlines).map_err(|e| format!("mesh \"{name}\": {e}"))?;
        if m.indices.is_empty() {
            return Err(format!("mesh \"{name}\" has no triangles"));
        }
        out.push((format!("mesh.{name}"), store_mesh(f, k, &m, NONE)?));
    }
    Ok(out)
}

/// Replaces mesh `id` with a new generation (any size): instances that use it draw the new
/// mesh from the next frame. A host edit (the mirror syncs fully); the old blobs stay unused.
pub fn regenerate(
    rt: &mut se_exec::runtime::Runtime,
    k: &mut KernelLib,
    id: u32,
    g: &MeshGen,
    outlines: Option<&dyn OutlineSource>,
) -> Result<(), String> {
    let m = generate(k, g, outlines)?;
    let f = rt.fabric_mut();
    let material = mesh_record(f, id).ok_or_else(|| format!("no mesh {id}"))?.material;
    crate::assets::replace_mesh(f, k, id, &m, material)
}
