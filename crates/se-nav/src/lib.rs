//! Slang-Eng navigation (spec 13): navmeshes built from grid maps (`maps/*.ron`), stored as
//! asset blobs of the nav module; agents plan with A* and string pulling in the nav module's
//! Slang jobs (`nav_plan`, `nav_steer`, `nav_crowd`).
//!
//! The algorithms are Slang (spec 15 C1): the build is the kernel `nav_build`, host path queries
//! the kernel `nav_find_path` (the jobs' own A* and string pulling, `nav/jobs/nav_lib.slang`).
//! This crate turns a map into the kernel's cost grid, stores the kernel's outputs as assets and
//! spawns the polygons' crowd entities.
use se_fabric::Fabric;
use se_schema::nav::MapCfg;
use se_slang::kernel::KernelLib;
use std::path::{Path, PathBuf};

/// No polygon (a blocked cell).
pub const NONE: u32 = u32::MAX;

/// The nav module directory (`Engine(modules: [...])`).
pub fn module_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("nav")
}

/// The nav module's job files (`nav_plan`, `nav_steer`, `nav_crowd`).
pub fn module_jobs() -> Vec<PathBuf> {
    vec![module_dir().join("jobs/nav.slang")]
}

/// The nav module's kernel files (`nav_build`, `nav_find_path`).
pub fn module_kernels() -> Vec<PathBuf> {
    vec![module_dir().join("jobs/nav_kernels.slang")]
}

/// `NavMesh` record (C layout, 36 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MeshRecord {
    pub polys: u32,
    pub links: u32,
    pub cells: u32,
    pub poly_count: u32,
    pub w: u32,
    pub h: u32,
    pub cell: f32,
    pub origin: [f32; 2],
}

/// `NavPoly` record (C layout, 40 bytes: the u64 is 8-aligned): x0, z0, x1, z1 (world), cost,
/// links `first .. first + count`, the crowd entity's handle.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PolyRecord {
    pub rect: [f32; 4],
    pub cost: f32,
    pub first: u32,
    pub count: u32,
    pub pad: u32,
    pub crowd: u64,
}

/// `NavLink` record (C layout, 20 bytes): the target polygon and the shared edge (portal).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkRecord {
    pub to: u32,
    pub a: [f32; 2],
    pub b: [f32; 2],
}

/// `nav_build`'s grid uniform.
#[repr(C)]
#[derive(Clone, Copy)]
struct NavGrid {
    w: u32,
    h: u32,
    cell: f32,
}

/// `nav_find_path`'s query uniform.
#[repr(C)]
#[derive(Clone, Copy)]
struct NavQuery {
    start: [f32; 2],
    goal: [f32; 2],
    radius: f32,
}

/// A built navmesh: the `nav_build` outputs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NavMesh {
    /// Blob ids are 0 until [`install`] stores the blobs.
    pub header: MeshRecord,
    pub polys: Vec<PolyRecord>,
    pub links: Vec<LinkRecord>,
    /// The polygon of every cell, row-major (`NONE`: blocked).
    pub cells: Vec<u32>,
    /// Every polygon's area (its crowd entity's `NavCrowd.area`).
    pub areas: Vec<f32>,
}

fn bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, size_of_val(v)) }
}

impl NavMesh {
    /// Builds the navmesh of `map` with the kernel `nav_build` (the nav module's kernels).
    pub fn build(k: &mut KernelLib, map: &MapCfg) -> Result<NavMesh, String> {
        let (w, h) = (map.width(), map.height());
        let cost: Vec<f32> = (0..w * h).map(|i| map.cost(map.at(i % w, i / w)).unwrap_or(-1.0)).collect();
        let grid = NavGrid { w: w as u32, h: h as u32, cell: map.cell };
        let out = match k.call("nav_build")?.uniform("g", &grid)?.input("cost", &cost)?.capacity("cells", w * h)?.run() {
            Ok(o) => o,
            Err(e) if e.ends_with("error 1") => {
                return Err("the navmesh has more polygons than the planner takes (1024, nav_lib NAV_MAX_POLYS)".into());
            }
            Err(e) => return Err(e),
        };
        let header = out.get::<MeshRecord>("mesh")?.first().copied().ok_or("nav_build wrote no mesh")?;
        Ok(NavMesh { header, polys: out.get("polys")?, links: out.get("links")?, cells: out.get("cells")?, areas: out.get("areas")? })
    }

    /// A path query with the kernel `nav_find_path` (the jobs' A* and string pulling):
    /// `loads[poly]` is the crowd load (empty: none). The corners after `start`, ending at `goal`;
    /// None: no path.
    pub fn find_path(
        &self,
        k: &mut KernelLib,
        start: [f32; 2],
        goal: [f32; 2],
        radius: f32,
        loads: &[f32],
    ) -> Result<Option<Vec<[f32; 2]>>, String> {
        let q = NavQuery { start, goal, radius };
        let out = k
            .call("nav_find_path")?
            .uniform("q", &q)?
            .uniform("m", &self.header)?
            .input("polys", &self.polys)?
            .input("links", &self.links)?
            .input("cells", &self.cells)?
            .input("loads", loads)?
            .run()?;
        let c: Vec<[f32; 2]> = out.get("corners")?;
        Ok((!c.is_empty()).then_some(c))
    }
}

/// An installed navmesh: its `NavMesh` id (what `NavAgent.mesh` holds) and the instance id of
/// every polygon's crowd entity.
#[derive(Clone, Debug)]
pub struct Installed {
    pub mesh: u32,
    pub crowd: Vec<u32>,
}

/// Spawns the mesh's crowd entities (one `NavCrowd` per polygon, spec 15 F2) and stores the mesh
/// as nav module assets. Before the runtime runs (or through `Runtime::fabric_mut`).
pub fn install(f: &mut Fabric, mesh: &NavMesh) -> Result<Installed, String> {
    let s = f.schema();
    let asset = |n: &str| {
        s.find_component(n).filter(|&c| s.is_asset(c)).ok_or_else(|| format!("no asset type {n}: add the nav module (se-nav/nav)"))
    };
    let (tm, tp, tl, tc) = (asset("NavMesh")?, asset("NavPoly")?, asset("NavLink")?, asset("NavCell")?);
    let pat = s.find_pattern("nav_crowd").ok_or("no pattern nav_crowd: add the nav module")?;
    let area_f = f.field("NavCrowd.area").ok_or("no NavCrowd.area")?;
    let mut ids = Vec::new();
    f.spawn(pat, mesh.polys.len() as u32, |r| ids.extend(r)).map_err(|e| format!("{e:?}"))?;
    let mut polys = mesh.polys.clone();
    for ((p, &id), &area) in polys.iter_mut().zip(&ids).zip(&mesh.areas) {
        f.write(id, area_f, area);
        p.crowd = f.handle(id).0;
    }
    let add = |f: &mut Fabric, t: u32, b: &[u8]| f.add_asset(t, b).map_err(|e| format!("{e:?}"));
    let mut header = mesh.header;
    header.polys = add(f, tp, bytes(&polys))?;
    header.links = add(f, tl, bytes(&mesh.links))?;
    header.cells = add(f, tc, bytes(&mesh.cells))?;
    Ok(Installed { mesh: add(f, tm, bytes(&[header]))?, crowd: ids })
}

/// Builds the navmesh of `map` and installs it ([`NavMesh::build`], [`install`]).
pub fn build_and_install(k: &mut KernelLib, f: &mut Fabric, map: &MapCfg) -> Result<(NavMesh, Installed), String> {
    let mesh = NavMesh::build(k, map)?;
    let inst = install(f, &mesh)?;
    Ok((mesh, inst))
}
