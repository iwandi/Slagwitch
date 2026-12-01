//! Spec 07 §7: models imported through Assimp into fabric assets. A glTF with a node hierarchy and
//! a textured material, an OBJ grid of 32k triangles (hundreds of meshlets, drawn as meshlet
//! groups); models survive snapshots and are spawned and rendered from the fabric.
use se_exec::Executor;
use se_exec::plan::SolveOptions;
use se_exec::runtime::{Runtime, RuntimeConfig};
use se_fabric::Fabric;
use se_import::{Placement, Scene, spawn_model};
use se_render::assets::{AssetTypes, MeshRecord, mesh_record};
use se_render::{Camera, Culling, RenderConfig, Renderer, Target};
use se_slang::{BuildOptions, build_jobs, host_cpu_features};
use std::path::{Path, PathBuf};

/// The se-render scene project: Transform, Renderable, pattern `prop`, the render module.
fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../se-render/tests/data/scene")
}

fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-import");
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn fabric() -> Fabric {
    let c = se_schema::load_and_compile(&data()).unwrap_or_else(|e| panic!("{}", se_schema::report(&e)));
    Fabric::create(c.arena, &c.schema).unwrap()
}

/// The render module's kernels (meshlets).
fn kernels(f: &Fabric, test: &str) -> se_slang::kernel::KernelLib {
    let opts = se_slang::kernel::KernelOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-import/kernels").join(test),
        files: se_render::kernel_files(),
        cpu_features: se_slang::host_cpu_features(),
    };
    se_slang::kernel::build_kernels(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"))
}

fn b64(b: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            s.push(if k <= c.len() { T[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// A glTF 2.0 file: a unit cube (positions, UVs, 16-bit indices) with a red, partly metallic
/// material whose base color texture is `brick.png`; node "base" at (0, 2, 0) with a child "lid"
/// at (1, 0, 0) (90° about y, scale 2) that draws the cube, and a root "side" at (-3, 0, 0).
fn write_gltf() -> PathBuf {
    let p: [[f32; 3]; 8] = std::array::from_fn(|i| [(i & 1) as f32 - 0.5, (i >> 1 & 1) as f32 - 0.5, (i >> 2 & 1) as f32 - 0.5]);
    let uv: [[f32; 2]; 8] = std::array::from_fn(|i| [(i & 1) as f32, (i >> 1 & 1) as f32]);
    let idx: [u16; 36] = [0, 2, 1, 1, 2, 3, 4, 5, 6, 5, 7, 6, 0, 1, 4, 1, 5, 4, 2, 6, 3, 3, 6, 7, 0, 4, 2, 2, 4, 6, 1, 3, 5, 3, 7, 5];
    let mut buf: Vec<u8> = p.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
    buf.extend(uv.iter().flatten().flat_map(|x| x.to_le_bytes()));
    buf.extend(idx.iter().flat_map(|x| x.to_le_bytes()));
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let json = format!(
        r#"{{
  "asset": {{"version": "2.0"}},
  "scene": 0,
  "scenes": [{{"nodes": [0, 2]}}],
  "nodes": [
    {{"name": "base", "translation": [0, 2, 0], "children": [1]}},
    {{"name": "lid", "translation": [1, 0, 0], "rotation": [0, {h}, 0, {h}], "scale": [2, 2, 2], "mesh": 0}},
    {{"name": "side", "translation": [-3, 0, 0], "mesh": 0}}
  ],
  "meshes": [{{"name": "cube", "primitives": [{{"attributes": {{"POSITION": 0, "TEXCOORD_0": 1}}, "indices": 2, "material": 0}}]}}],
  "materials": [{{"name": "brick", "pbrMetallicRoughness": {{"baseColorFactor": [1, 0, 0, 1], "metallicFactor": 0.25, "roughnessFactor": 0.75, "baseColorTexture": {{"index": 0}}}}}}],
  "textures": [{{"source": 0}}],
  "images": [{{"uri": "brick.png"}}],
  "buffers": [{{"byteLength": {len}, "uri": "data:application/octet-stream;base64,{data}"}}],
  "bufferViews": [
    {{"buffer": 0, "byteOffset": 0, "byteLength": 96}},
    {{"buffer": 0, "byteOffset": 96, "byteLength": 64}},
    {{"buffer": 0, "byteOffset": 160, "byteLength": 72}}
  ],
  "accessors": [
    {{"bufferView": 0, "componentType": 5126, "count": 8, "type": "VEC3", "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5]}},
    {{"bufferView": 1, "componentType": 5126, "count": 8, "type": "VEC2"}},
    {{"bufferView": 2, "componentType": 5123, "count": 36, "type": "SCALAR"}}
  ]
}}"#,
        len = buf.len(),
        data = b64(&buf)
    );
    let path = tmp("cube.gltf");
    std::fs::write(&path, json).unwrap();
    path
}

/// An OBJ grid of `n` × `n` quads in the xz plane (2 n² triangles) with a blue material.
fn write_obj(n: u32) -> PathBuf {
    let mut s = String::from("mtllib grid.mtl\no grid\n");
    for z in 0..=n {
        for x in 0..=n {
            s += &format!("v {} 0 {}\n", x as f32 / n as f32 * 8.0 - 4.0, z as f32 / n as f32 * 8.0 - 4.0);
        }
    }
    s += "vn 0 1 0\nusemtl sky\n";
    let v = |x: u32, z: u32| z * (n + 1) + x + 1;
    for z in 0..n {
        for x in 0..n {
            s += &format!("f {}//1 {}//1 {}//1\n", v(x, z), v(x, z + 1), v(x + 1, z));
            s += &format!("f {}//1 {}//1 {}//1\n", v(x + 1, z), v(x, z + 1), v(x + 1, z + 1));
        }
    }
    std::fs::write(tmp("grid.mtl"), "newmtl sky\nKd 0.0 0.5 1.0\n").unwrap();
    let path = tmp("grid.obj");
    std::fs::write(&path, s).unwrap();
    path
}

#[test]
fn a_gltf_model_lands_in_the_fabric() {
    let scene = Scene::load(&write_gltf()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(scene.meshes.len(), 1);
    let m = &scene.meshes[0];
    assert_eq!(m.mesh.indices.len(), 36);
    assert!(
        m.mesh.vertices.iter().all(|v| (v.normal[0].powi(2) + v.normal[1].powi(2) + v.normal[2].powi(2) - 1.0).abs() < 1e-3),
        "normals generated"
    );
    let mat = &scene.materials[m.material as usize];
    assert_eq!(mat.record.base_color, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!((mat.record.metallic, mat.record.roughness), (0.25, 0.75));
    assert_eq!(mat.base_color_texture.as_deref(), Some("brick.png"));
    let names: Vec<&str> = scene.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"base") && names.contains(&"lid") && names.contains(&"side"), "{names:?}");

    let mut f = fabric();
    let mut k = kernels(&f, "gltf");
    let model = se_import::store(&mut f, &mut k, &scene).unwrap();
    let t = AssetTypes::of(&f).unwrap();
    let rec: MeshRecord = mesh_record(&f, model.meshes[0]).unwrap();
    assert_eq!(rec.material, model.materials[0]);
    assert!(rec.meshlet_count >= 1 && rec.group_count == 1);
    assert_eq!(f.asset(t.vertex, rec.vertices).unwrap().len(), m.mesh.vertices.len() * 48);
    let mr = f.asset(t.material, model.materials[0]).unwrap();
    let tex = u32::from_ne_bytes(mr[36..40].try_into().unwrap());
    assert_eq!(f.asset(t.texture_source, tex).unwrap(), b"brick.png");

    // the model is fabric data: it survives a snapshot and is spawned from the restored fabric
    let mut image = Vec::new();
    f.write_snapshot(|b| image.extend_from_slice(b));
    let mut g = Fabric::restore(&image).unwrap();
    let ids = spawn_model(&mut g, model.id, "prop", Placement { pos: [10.0, 0.0, 0.0], ..Default::default() }).unwrap();
    assert_eq!(ids.len(), 2, "one instance per node mesh");
    let get = |id: u32, n: &str| -> Vec<f32> {
        let fr = g.field(n).unwrap();
        g.get(id, fr).unwrap().chunks(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
    };
    let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
    let (lid, side) = if near(&get(ids[0], "Transform.pos"), &[11.0, 2.0, 0.0]) { (ids[0], ids[1]) } else { (ids[1], ids[0]) };
    assert!(near(&get(lid, "Transform.pos"), &[11.0, 2.0, 0.0]), "{:?}", get(lid, "Transform.pos"));
    assert!(near(&get(lid, "Transform.scale"), &[2.0, 2.0, 2.0]));
    let q = get(lid, "Transform.rot");
    assert!(
        (q[1].abs() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5 && (q[3].abs() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5,
        "{q:?}"
    );
    assert!(near(&get(side, "Transform.pos"), &[7.0, 0.0, 0.0]));
    let mesh: u32 = g.read(lid, g.field("Renderable.mesh").unwrap()).unwrap();
    assert_eq!(mesh, model.meshes[0]);
    assert!(Scene::load(Path::new("no/such/file.gltf")).is_err());
}

/// A 32k-triangle OBJ grid: far more than the 32 meshlets one task thread culls, drawn as meshlet
/// groups from the fabric mirror; every triangle reaches the screen, in the material's color.
#[test]
fn a_large_imported_mesh_renders_from_the_fabric() {
    let n = 128;
    let scene = Scene::load(&write_obj(n)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(scene.meshes[0].mesh.indices.len() as u32, 6 * n * n);
    let f = fabric();
    let opts = BuildOptions {
        out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-import/render"),
        job_files: vec![data().join("jobs/spin.slang")],
        cpu_features: host_cpu_features(),
    };
    let m = build_jobs(&f.schema(), &opts).unwrap_or_else(|e| panic!("{e}"));
    let p = se_schema::load_project(&data()).unwrap().pipeline;
    let mut rt = Runtime::new(
        f,
        Executor::load(m).unwrap(),
        &SolveOptions { phases: p.phases, ..Default::default() },
        RuntimeConfig { threads: 2, reserve: 0, pin: false },
    )
    .unwrap();
    let mut k = kernels(rt.fabric(), "render");
    let model = se_import::store(rt.fabric_mut(), &mut k, &scene).unwrap();
    let rec = mesh_record(rt.fabric(), model.meshes[0]).unwrap();
    assert!(rec.meshlet_count > 200 && rec.group_count > 6, "{rec:?}");
    spawn_model(rt.fabric_mut(), model.id, "prop", Placement::default()).unwrap();
    let cfg =
        RenderConfig { validation: true, out_dir: Path::new(env!("CARGO_TARGET_TMPDIR")).join("se-import/render-shader"), vsync: true };
    let mut r = match Renderer::new(Target::Offscreen { width: 160, height: 120 }, rt.fabric(), &cfg) {
        Ok(r) => r,
        Err(e) if e.contains("no Vulkan") => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    r.stats = true;
    r.culling = Culling { instance_frustum: true, meshlet_frustum: true, meshlet_cone: false };
    // from above, the whole grid in view
    let cam = Camera { near: 0.1, ..Camera::look_at([0.0, 12.0, 0.01], [0.0, 0.0, 0.0]) };
    let mut st = None;
    for _ in 0..4 {
        st = r.render(&mut rt, &cam).unwrap().gpu;
    }
    let st = st.unwrap();
    assert_eq!(st.dispatched, rec.group_count, "one draw per meshlet group: {st:?}");
    assert_eq!(st.meshlets_drawn, rec.meshlet_count, "{st:?}");
    assert_eq!(st.triangles, 2 * n * n, "every triangle drawn: {st:?}");
    let img = r.render_capture(&mut rt, &cam).unwrap();
    let c = &img[(60 * 160 + 80) * 4..][..4];
    assert!(c[2] > 100 && c[0] < 40, "the grid's blue material at the center: {c:?}");
    let (e, _) = se_render::validation_counts();
    assert_eq!(e, 0, "validation errors");
}
