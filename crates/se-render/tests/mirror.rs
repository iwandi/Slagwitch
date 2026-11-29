//! M8a: the CPU side of the GPU fabric mirror (no GPU needed). A copy synced at identical arena
//! offsets resolves every instance through the page tables (Rust twin of `fab_locate`) to the
//! fabric's current values; between structural changes only changed pages are copied.
mod common;
use common::*;
use se_exec::runtime::Runtime;
use se_render::mirror::{Mirror, field_offset, locate};

/// Every Transform / Renderable value read through the copy's page tables equals the fabric's.
fn check_parity(rt: &Runtime, copy: &[u8]) -> usize {
    let f = rt.fabric();
    let w: &[u32] = unsafe { std::slice::from_raw_parts(copy.as_ptr() as *const u32, copy.len() / 4) };
    let shift = f.lookup_view().unwrap().block_shift;
    let mut checked = 0;
    for comp in ["Transform", "Renderable"] {
        let c = f.schema().find_component(comp).unwrap();
        let l1 = f.stream_l1(c);
        let fields: Vec<_> = (0..f.schema().component(c).field_count)
            .map(|i| se_fabric::FieldRef {
                index: i,
                ..f.field(&format!("{comp}.{}", f.schema().field_name(&f.schema().component_field(c, i as u32)))).unwrap()
            })
            .collect();
        for id in 0..f.id_page_end() << se_fabric::PAGE_BITS {
            let found = locate(w, shift, l1, id);
            assert_eq!(found.is_some(), f.has(id, c), "{comp} presence of {id}");
            let Some((bw, slot)) = found else { continue };
            for fr in &fields {
                let want = f.get(id, *fr).unwrap();
                let at = field_offset(w, bw, fr.index, slot, fr.size as usize);
                assert_eq!(&copy[at..at + want.len()], want, "{comp} field {} of id {id}", fr.index);
            }
            checked += 1;
        }
    }
    checked
}

#[test]
fn mirror_copies_follow_changed_pages() {
    let mut rt = runtime("mirror", 2);
    let props = grid(rt.fabric_mut(), "prop", 3000, 60, 3);
    let spinners = grid(rt.fabric_mut(), "spinner", 700, 30, 3);
    let comps = ["Transform", "Renderable"].map(|n| rt.fabric().schema().find_component(n).unwrap());
    let mut m = Mirror::new(rt.fabric(), &comps, 2);
    let cap = Mirror::required_bytes(rt.fabric()) + (1 << 20);
    let mut copies = [vec![0u8; cap], vec![0u8; cap]];
    let mut sizes = Vec::new();
    for frame in 0..6 {
        rt.run_frame(1.0 / 60.0).unwrap();
        let k = frame % 2;
        let epoch = rt.host_epoch();
        let (f, ex) = rt.parts_mut();
        let st = unsafe { m.sync(k, f, ex, epoch, copies[k].as_mut_ptr(), cap) };
        sizes.push((st.full, st.bytes));
        assert_eq!(check_parity(&rt, &copies[k]), 2 * (props.len() + spinners.len()));
    }
    // first use of each copy is full, then only the spinners' Transform pages (700 ids: 3 pages
    // x 3 fields) move
    assert!(sizes[0].0 && sizes[1].0, "{sizes:?}");
    let brk = Mirror::required_bytes(rt.fabric());
    for &(full, bytes) in &sizes[2..] {
        assert!(!full && bytes > 0 && bytes <= 3 * 256 * 40, "{sizes:?} (arena {brk} bytes)");
    }

    // a structural change (spawn) and a host write both force full syncs, still exact
    grid(rt.fabric_mut(), "prop", 10, 5, 3);
    for frame in 6..8 {
        rt.run_frame(1.0 / 60.0).unwrap();
        let k = frame % 2;
        let epoch = rt.host_epoch();
        let (f, ex) = rt.parts_mut();
        let st = unsafe { m.sync(k, f, ex, epoch, copies[k].as_mut_ptr(), cap) };
        assert!(st.full);
        check_parity(&rt, &copies[k]);
    }
}

#[test]
fn a_static_scene_uploads_nothing() {
    let mut rt = runtime("mirror_static", 1);
    grid(rt.fabric_mut(), "prop", 5000, 70, 3);
    let comps = ["Transform", "Renderable"].map(|n| rt.fabric().schema().find_component(n).unwrap());
    let mut m = Mirror::new(rt.fabric(), &comps, 2);
    let cap = Mirror::required_bytes(rt.fabric());
    let mut copy = vec![0u8; cap];
    for frame in 0..4 {
        rt.run_frame(1.0 / 60.0).unwrap();
        let epoch = rt.host_epoch();
        let (f, ex) = rt.parts_mut();
        let st = unsafe { m.sync(0, f, ex, epoch, copy.as_mut_ptr(), cap) };
        assert_eq!(st.full, frame == 0);
        if frame > 0 {
            assert_eq!(st.bytes, 0);
        }
    }
    check_parity(&rt, &copy);
}

#[test]
fn structure_outside_the_mirrored_streams_keeps_syncs_incremental() {
    let mut rt = runtime("mirror_streams", 1);
    grid(rt.fabric_mut(), "prop", 2000, 50, 3);
    let tracer = rt.fabric().schema().find_pattern("tracer").unwrap();
    let mut first = Vec::new();
    rt.fabric_mut().spawn(tracer, 1, |r| first.extend(r)).unwrap(); // allocates the tracer block
    let comps = ["Transform", "Renderable"].map(|n| rt.fabric().schema().find_component(n).unwrap());
    let mut m = Mirror::new(rt.fabric(), &comps, 1);
    let cap = Mirror::required_bytes(rt.fabric()) + (1 << 20);
    let mut copy = vec![0u8; cap];
    let mut sync = |rt: &mut Runtime| {
        rt.run_frame(1.0 / 60.0).unwrap();
        let epoch = rt.host_epoch();
        let (f, ex) = rt.parts_mut();
        unsafe { m.sync(0, f, ex, epoch, copy.as_mut_ptr(), cap) }
    };
    assert!(sync(&mut rt).full);
    // spawn and despawn tracers through structural commands (no host write): the arena keeps its
    // size, only the tracer stream changes
    let brk = Mirror::required_bytes(rt.fabric());
    rt.commands().spawn(tracer, 40);
    let st = sync(&mut rt);
    assert_eq!(Mirror::required_bytes(rt.fabric()), brk, "the tracers fit the existing block");
    assert!(!st.full, "tracer structure does not touch the mirrored streams: {st:?}");
    let h = rt.fabric().handle(first[0]);
    rt.commands().despawn(h);
    assert!(!sync(&mut rt).full);
    // a prop spawn does
    let prop = rt.fabric().schema().find_pattern("prop").unwrap();
    rt.commands().spawn(prop, 1);
    assert!(sync(&mut rt).full);
}
