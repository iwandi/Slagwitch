//! Slang-Eng Data Fabric (spec `docs/spec/01-data-fabric.md`).
//!
//! Milestone M1 scope: one virtual arena of power-of-two blocks with a buddy allocator, the
//! Root Block, a binary schema in a Definition block, per-component streams with two-level
//! id-page tables, LF1 (linear, one slot per instance) data blocks, id pools with contiguous
//! allocation and lowest-id reuse, generations, host-side field access, iteration,
//! invariant validation and snapshot/restore.
//!
//! The core is `#![no_std]` and does not use `alloc`: every byte of state lives in arena blocks.
//! The `std` feature only adds load-time helpers (schema builder, snapshot files).
#![no_std]
#![allow(clippy::new_without_default)]

#[cfg(feature = "std")]
extern crate std;

pub mod arena;
pub mod block;
pub mod fabric;
mod os;
pub mod schema;

/// Ids per id page = 2^PAGE_BITS (spec 01 §4.2, `id_page_bits`; fixed at 8 in M1).
pub const PAGE_BITS: u32 = 8;
pub const PAGE: u32 = 1 << PAGE_BITS;

pub use arena::ArenaConfig;
pub use block::{BlockRef, Format, Kind};
pub use fabric::{BlockView, Fabric, FabricError, FieldMap, FieldRef, Handle, LookupView, PageLoc, Stats};
#[cfg(feature = "std")]
pub use fabric::{MigrationPlan, MigrationStats};
pub use schema::{
    CHANNEL_EVENTS, COMP_ASSET, COMP_COMMAND, CORE_GENERATION, CORE_PATTERN, ChannelDef, DomainDef, Interp, PATTERN_NONE, Scalar, Schema,
};
#[cfg(feature = "std")]
pub use schema::{ChannelSpec, DomainSpec, FieldSpec, PatternSpec, SchemaBuilder};

#[cfg(feature = "std")]
impl Fabric {
    /// The snapshot image as a byte vector.
    pub fn snapshot_vec(&self) -> std::vec::Vec<u8> {
        let mut v = std::vec::Vec::with_capacity(self.snapshot_len());
        self.write_snapshot(|c| v.extend_from_slice(c));
        v
    }

    /// Writes the snapshot image to a file.
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut res = Ok(());
        self.write_snapshot(|c| {
            if res.is_ok() {
                res = w.write_all(c);
            }
        });
        res?;
        w.flush()
    }

    /// Loads and validates a snapshot written by `save`.
    pub fn load(path: &std::path::Path) -> std::io::Result<Result<Fabric, FabricError>> {
        let image = std::fs::read(path)?;
        Ok(Fabric::restore(&image))
    }
}
