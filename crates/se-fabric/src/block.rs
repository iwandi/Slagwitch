//! Block references and the 64-byte block header (spec 01 §2).

/// Names a block: `arena_offset >> min_order`. Never a pointer (P3).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct BlockRef(pub u32);

impl BlockRef {
    pub const NONE: BlockRef = BlockRef(u32::MAX);
    #[inline]
    pub fn is_none(self) -> bool {
        self.0 == u32::MAX
    }
    #[inline]
    pub fn is_some(self) -> bool {
        self.0 != u32::MAX
    }
}

/// Block kinds (spec 01 §2.3). `Free` marks a block on an allocator free list.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free = 0,
    Root = 1,
    Allocator = 2,
    Definition = 3,
    Directory = 4,
    Data = 5,
    Command = 6,
    Scratch = 7,
    Pool = 8,
    /// Asset blobs (A0, spec 09 §4.4): slabs of small blobs, or one large blob.
    Asset = 9,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            0 => Kind::Free,
            1 => Kind::Root,
            2 => Kind::Allocator,
            3 => Kind::Definition,
            4 => Kind::Directory,
            5 => Kind::Data,
            6 => Kind::Command,
            7 => Kind::Scratch,
            8 => Kind::Pool,
            9 => Kind::Asset,
            _ => return None,
        })
    }
}

/// Data block formats (spec 01 §5). Only `Lf1` is implemented in M1.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    None = 0,
    Lf1 = 1,
    Lfn = 2,
    Lk1 = 3,
    Lkn = 4,
    Spatial = 5,
}

pub const BLOCK_MAGIC: u32 = 0x5E_FA_B1; // 24 bits

/// 64-byte block header at the start of every block (spec 01 §2.4).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct BlockHeader {
    pub magic_kind: u32, // magic (24 bits) << 8 | kind
    pub order: u8,
    pub format: u8,
    pub layout: u8,
    pub flags: u8,
    pub schema_epoch: u32,
    pub stream_id: u32,
    pub next: BlockRef,
    pub prev: BlockRef,
    pub inst_start: u32,
    pub capacity: u32,
    pub count: u32,
    pub live: u32,
    pub struct_version: u32,
    pub columns_off: u16,
    pub payload_off: u16,
    pub aux: [u8; 16],
}

const _: () = assert!(size_of::<BlockHeader>() == 64);

impl BlockHeader {
    pub fn new(kind: Kind, order: u8) -> BlockHeader {
        BlockHeader {
            magic_kind: (BLOCK_MAGIC << 8) | kind as u32,
            order,
            format: Format::None as u8,
            layout: 0,
            flags: 0,
            schema_epoch: 0,
            stream_id: u32::MAX,
            next: BlockRef::NONE,
            prev: BlockRef::NONE,
            inst_start: 0,
            capacity: 0,
            count: 0,
            live: 0,
            struct_version: 0,
            columns_off: 0,
            payload_off: 64,
            aux: [0; 16],
        }
    }
    pub fn magic_ok(&self) -> bool {
        self.magic_kind >> 8 == BLOCK_MAGIC
    }
    pub fn kind(&self) -> Option<Kind> {
        if self.magic_ok() { Kind::from_u8(self.magic_kind as u8) } else { None }
    }
}

/// Column descriptor, one per field, directly after the header of a data block (spec 01 §2.4).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ColumnDesc {
    pub field: u16,
    pub elem_size: u16,
    pub offset: u32,
    pub stride: u32,
    pub write_version: u32,
}

const _: () = assert!(size_of::<ColumnDesc>() == 16);
