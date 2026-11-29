//! Buddy allocator: invariants 1 and 2 under random alloc/free, full merge on release.
mod common;
use common::Rng;
use se_fabric::arena::{Arena, ArenaError};
use se_fabric::{ArenaConfig, BlockRef, Kind};

fn arena() -> Arena {
    Arena::create(ArenaConfig { reserve_bytes: 1 << 30, min_order: 12, max_order: 22 }).unwrap()
}

#[test]
fn blocks_are_pow2_and_self_aligned() {
    let mut a = arena();
    for order in 12..=22u8 {
        let b = a.alloc(order, Kind::Scratch).unwrap();
        let off = a.offset(b);
        assert_eq!(off % (1usize << order), 0, "order {order} block at {off:#x} not self-aligned");
        assert_eq!(a.ptr(b) as usize % (1usize << order), 0, "absolute address not aligned");
    }
    a.check().unwrap();
}

#[test]
fn random_alloc_free_keeps_invariants_and_merges_back() {
    let mut a = arena();
    let mut rng = Rng(0x5EED);
    let mut live: Vec<(BlockRef, u8)> = Vec::new();
    for step in 0..20_000 {
        if live.is_empty() || rng.below(100) < 55 {
            let order = 12 + rng.below(9) as u8; // 4 KiB .. 1 MiB
            let b = a.alloc(order, Kind::Scratch).unwrap();
            // write a recognizable pattern into the whole block
            unsafe { core::ptr::write_bytes(a.ptr(b).add(64), (b.0 & 0xFF) as u8, (1usize << order) - 64) };
            live.push((b, order));
        } else {
            let i = rng.below(live.len() as u64) as usize;
            let (b, order) = live.swap_remove(i);
            // contents untouched by other blocks
            let s = unsafe { core::slice::from_raw_parts(a.ptr(b).add(64), (1usize << order) - 64) };
            assert!(s.iter().all(|&x| x == (b.0 & 0xFF) as u8), "block {b:?} overwritten");
            a.free(b);
        }
        if step % 1000 == 0 {
            a.check().unwrap();
        }
    }
    for (b, _) in live.drain(..) {
        a.free(b);
    }
    let c = a.check().unwrap();
    assert_eq!(c.allocated, 1, "only the root block remains");
    assert_eq!(c.free_bytes as usize + 4096, a.brk(), "every byte below brk is free again");
    // Everything coalesced: the free blocks are exactly the canonical decomposition of
    // [root, brk) into the largest self-aligned blocks (max order 22).
    let (mut cur, brk, mut expected) = (4096usize, a.brk(), 0u32);
    while cur < brk {
        let mut o = 22;
        while cur % (1usize << o) != 0 || cur + (1usize << o) > brk {
            o -= 1;
        }
        cur += 1usize << o;
        expected += 1;
    }
    assert_eq!(c.free, expected, "free blocks after full release (maximal merging expected)");
}

#[test]
fn reuse_after_free_and_out_of_arena() {
    let mut a = Arena::create(ArenaConfig { reserve_bytes: 16 << 20, min_order: 12, max_order: 22 }).unwrap();
    let b1 = a.alloc(22, Kind::Data).unwrap();
    let b2 = a.alloc(22, Kind::Data).unwrap();
    let b3 = a.alloc(22, Kind::Data).unwrap();
    assert_eq!(a.alloc(22, Kind::Data), Err(ArenaError::OutOfArena));
    a.free(b2);
    assert_eq!(a.alloc(22, Kind::Data).unwrap(), b2, "freed max-order block is reused");
    a.free(b1);
    a.free(b3);
    a.check().unwrap();
}
