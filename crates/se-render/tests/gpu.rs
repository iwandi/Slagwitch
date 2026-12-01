//! M8a on the GPU (skipped without a Vulkan 1.3 device with mesh shaders): the GPU reads the
//! fabric mirror bit-exactly through the generated loaders; offscreen pixels show the scene,
//! follow change-driven and host uploads, and do not depend on the culling stages.
mod common;
use common::*;
use se_exec::runtime::Runtime;
use se_render::{Camera, Culling, Mesh, RenderConfig, Renderer, Target, validation_counts};

const W: u32 = 160;
const H: u32 = 120;

fn meshes(k: &mut se_slang::kernel::KernelLib) -> Vec<Mesh> {
    vec![Mesh::cube(k).unwrap(), Mesh::sphere_lods(k, 24, 16, 3).unwrap(), Mesh::plane(k, 8).unwrap()]
}

/// The renderer over `rt`'s fabric; stores the test meshes (ids 0, 1, 2) in it the first time.
fn renderer(rt: &mut Runtime, test: &str) -> Option<Renderer> {
    let cfg = RenderConfig { validation: true, out_dir: out_dir(test), vsync: true };
    if se_render::assets::mesh_count(rt.fabric()) == 0 {
        let mut k = kernels().lock().unwrap();
        let m = meshes(&mut k);
        se_render::store_meshes(rt.fabric_mut(), &mut k, &m, &[]).unwrap();
    }
    match Renderer::new(Target::Offscreen { width: W, height: H }, rt.fabric(), &cfg) {
        Ok(mut r) => {
            r.stats = true;
            Some(r)
        }
        Err(e) if e.contains("no Vulkan") => {
            eprintln!("skipped: {e}");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

fn px(img: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [img[i], img[i + 1], img[i + 2], img[i + 3]]
}

fn no_validation_errors() {
    let (e, _) = validation_counts();
    assert_eq!(e, 0, "validation errors");
}

#[test]
fn the_gpu_reads_the_mirror_like_the_cpu() {
    let mut rt = runtime("gpu_probe", 2);
    let props = grid(rt.fabric_mut(), "prop", 2000, 50, 3);
    let spinners = grid(rt.fabric_mut(), "spinner", 600, 30, 3);
    let Some(mut r) = renderer(&mut rt, "gpu_probe") else { return };
    let cam = Camera::look_at([0.0, 20.0, 30.0], [0.0, 0.0, -30.0]);
    for _ in 0..4 {
        rt.run_frame(1.0 / 60.0).unwrap();
        r.render(&mut rt, &cam).unwrap();
    }
    rt.run_frame(1.0 / 60.0).unwrap();
    let probe = r.probe(&mut rt).unwrap();
    let f = rt.fabric();
    let fr = |p: &str| f.field(p).unwrap();
    let (pos, rot, scale, mesh, color) =
        (fr("Transform.pos"), fr("Transform.rot"), fr("Transform.scale"), fr("Renderable.mesh"), fr("Renderable.color"));
    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    for &id in props.iter().chain(&spinners) {
        let p = probe[id as usize];
        let (gp, gr, gs) = p.transform.unwrap_or_else(|| panic!("id {id}: no Transform on the GPU"));
        assert_eq!(bits(&gp), bits(&f.read::<[f32; 3]>(id, pos).unwrap()), "pos {id}");
        assert_eq!(bits(&gr), bits(&f.read::<[f32; 4]>(id, rot).unwrap()), "rot {id}");
        assert_eq!(bits(&gs), bits(&f.read::<[f32; 3]>(id, scale).unwrap()), "scale {id}");
        let (gm, gc) = p.renderable.unwrap();
        assert_eq!(gm, f.read::<u32>(id, mesh).unwrap());
        assert_eq!(bits(&gc), bits(&f.read::<[f32; 4]>(id, color).unwrap()));
    }
    let live = probe.iter().filter(|p| p.transform.is_some()).count();
    assert_eq!(live, props.len() + spinners.len(), "no phantom instances");
    no_validation_errors();
}

#[test]
fn offscreen_pixels_follow_the_fabric() {
    let mut rt = runtime("gpu_pixels", 1);
    let f = rt.fabric_mut();
    let p = f.schema().find_pattern("spinner").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 1, |r| ids.extend(r)).unwrap();
    let id = ids[0];
    let (pos, color, speed, mesh) = (
        f.field("Transform.pos").unwrap(),
        f.field("Renderable.color").unwrap(),
        f.field("Spin.speed").unwrap(),
        f.field("Renderable.mesh").unwrap(),
    );
    f.write(id, pos, [0.0f32, 0.0, -3.0]);
    f.write(id, color, [1.0f32, 0.0, 0.0, 1.0]);
    f.write(id, mesh, 0u32);
    f.write(id, speed, 0.0f32);
    let Some(mut r) = renderer(&mut rt, "gpu_pixels") else { return };
    let cam = Camera::look_at([0.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
    rt.run_frame(1.0 / 60.0).unwrap();
    let img = r.render_capture(&mut rt, &cam).unwrap();
    let (c, corner) = (px(&img, W / 2, H / 2), px(&img, 2, 2));
    assert!(c[0] > 150 && c[1] < 10 && c[2] < 10, "lit red cube face in the center: {c:?}");
    assert!(corner[0] < 60 && corner[1] < 60 && corner[2] < 70, "background in the corner: {corner:?}");

    // spinning (job writes, change-driven upload): the face turns, its shading changes
    rt.fabric_mut().write(id, speed, 3.0f32);
    let mut last = None;
    for _ in 0..12 {
        rt.run_frame(1.0 / 30.0).unwrap();
        last = Some(r.render(&mut rt, &cam).unwrap());
    }
    assert!(!last.unwrap().upload.full, "spinning only uploads changed pages");
    let turned = r.render_capture(&mut rt, &cam).unwrap();
    assert_ne!(px(&turned, W / 2, H / 2), c, "the turned cube is shaded differently");

    // a host write behind the camera: full upload, the instance is culled
    rt.fabric_mut().write(id, pos, [0.0f32, 0.0, 5.0]);
    let mut stats = None;
    for _ in 0..3 {
        rt.run_frame(1.0 / 60.0).unwrap();
        stats = r.render(&mut rt, &cam).unwrap().gpu;
    }
    let gone = r.render_capture(&mut rt, &cam).unwrap();
    assert_eq!(px(&gone, W / 2, H / 2), corner, "nothing left in the center");
    assert_eq!(stats.unwrap().visible, 0);
    no_validation_errors();
}

#[test]
fn culling_changes_the_work_not_the_image() {
    let mut rt = runtime("gpu_cull", 2);
    grid(rt.fabric_mut(), "prop", 900, 30, 2);
    let Some(mut r) = renderer(&mut rt, "gpu_cull") else { return };
    let cam = Camera::look_at([-6.0, 3.0, 2.0], [4.0, 0.0, -20.0]);
    rt.run_frame(1.0 / 60.0).unwrap();
    let mut run = |r: &mut Renderer, c: Culling| {
        r.culling = c;
        let mut st = None;
        for _ in 0..3 {
            st = r.render(&mut rt, &cam).unwrap().gpu;
        }
        (r.render_capture(&mut rt, &cam).unwrap(), st.unwrap())
    };
    r.lod_px = 0.0; // full detail: the spheres keep their 13 meshlets
    let (all, s_all) = run(&mut r, Culling { instance_frustum: true, meshlet_frustum: true, meshlet_cone: true });
    let (none, s_none) = run(&mut r, Culling { instance_frustum: true, meshlet_frustum: false, meshlet_cone: false });
    let (raw, s_raw) = run(&mut r, Culling { instance_frustum: false, meshlet_frustum: false, meshlet_cone: false });
    assert_eq!(all, none, "meshlet culling must not change the image");
    assert_eq!(all, raw, "instance culling must not change the image");
    assert_eq!(s_raw.visible, 900);
    assert!(s_all.visible > 0 && s_all.visible < 900, "instance frustum culling: {s_all:?}");
    assert_eq!(s_none.meshlets_drawn, s_none.meshlets_in);
    assert!(s_all.meshlets_drawn < s_all.meshlets_in, "meshlet culling removed something: {s_all:?}");
    assert!(s_all.triangles < s_none.triangles);
    no_validation_errors();
}

#[test]
fn every_instance_in_view_is_drawn() {
    // more meshlets than one row of mesh workgroups (65535): the mesh grid must not wrap
    let mut rt = runtime("gpu_all", 4);
    let n = 140_000;
    grid(rt.fabric_mut(), "prop", n, 375, 2);
    let Some(mut r) = renderer(&mut rt, "gpu_all") else { return };
    // straight down from far above: everything is in view
    let cam = Camera { near: 0.5, ..Camera::look_at([0.0, 2500.0, -380.0], [0.0, 0.0, -381.0]) };
    let mut st = None;
    for _ in 0..3 {
        st = r.render(&mut rt, &cam).unwrap().gpu;
    }
    let st = st.unwrap();
    assert_eq!((st.dispatched, st.visible), (n, n), "{st:?}");
    // far away: the coarsest sphere level (1 meshlet) and the cube
    assert_eq!(st.meshlets_in, n, "{st:?}");
    no_validation_errors();
}

#[test]
fn a_regenerated_mesh_draws_next_frame() {
    use se_render::geometry::{build_meshes, regenerate};
    use se_schema::ui::MeshGen;
    let mut rt = runtime("gpu_regen", 1);
    let Some(mut r) = renderer(&mut rt, "gpu_regen") else { return };
    // a small box from a generator, in front of the camera
    let mut k = kernels().lock().unwrap();
    let named = build_meshes(rt.fabric_mut(), &mut k, &[("box".into(), MeshGen::Box { size: (0.4, 0.4, 0.4) })], None).unwrap();
    assert_eq!(named[0].0, "mesh.box");
    let mesh_id = named[0].1;
    let f = rt.fabric_mut();
    let p = f.schema().find_pattern("spinner").unwrap();
    let mut ids = Vec::new();
    f.spawn(p, 1, |r| ids.extend(r)).unwrap();
    let id = ids[0];
    let fr = |f: &se_fabric::Fabric, p: &str| f.field(p).unwrap();
    let (pos, color, speed, mesh) = (fr(f, "Transform.pos"), fr(f, "Renderable.color"), fr(f, "Spin.speed"), fr(f, "Renderable.mesh"));
    f.write(id, pos, [0.0f32, 0.0, -3.0]);
    f.write(id, color, [0.0f32, 1.0, 0.0, 1.0]);
    f.write(id, mesh, mesh_id);
    f.write(id, speed, 0.0f32);
    let cam = Camera::look_at([0.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
    let green = |img: &[u8]| (0..H).flat_map(|y| (0..W).map(move |x| (x, y))).filter(|&(x, y)| px(img, x, y)[1] > 100).count();
    rt.run_frame(1.0 / 60.0).unwrap();
    let small = green(&r.render_capture(&mut rt, &cam).unwrap());
    regenerate(&mut rt, &mut k, mesh_id, &MeshGen::RoundedBox { size: (1.2, 1.2, 1.2), radius: 0.2, segments: 3 }, None).unwrap();
    rt.run_frame(1.0 / 60.0).unwrap();
    let big = green(&r.render_capture(&mut rt, &cam).unwrap());
    assert!(small > 50 && big > 4 * small, "the regenerated mesh is drawn: {small} -> {big} pixels");
    no_validation_errors();
}
