//! Kernels (spec 15 §2): Slang functions with `[Kernel("name")]` that run once per call over
//! whole inputs, with outputs that grow on request. Built as their own library
//! (`kernels_cpu.dll`) against `fabric`, `kernel` and the schema-only `schema.slang`, right after
//! the fabric exists; called by the host at load time or at run time.
//!
//! ```ignore
//! let mut lib = build_kernels(&schema, &KernelOptions { out_dir, files, cpu_features: None })?;
//! let out = lib.call("nav_build")?.uniform("g", &grid)?.input("cost", &costs)?.run()?;
//! let polys: Vec<PolyRecord> = out.get("polys")?;
//! ```
//!
//! Memory (spec 15 §2.1): `Out<T>` / `Scratch<T>` live in 64 KiB chunks of the library's kernel
//! memory (an arena), linked through a chunk table per array; data never moves. A call gets a
//! magazine of free chunks and arrays take from it as they grow. When it runs out, a resumable
//! kernel (with a `State<S>` parameter) saves its place and returns `KERNEL_MORE`: the runner
//! refills the magazine and calls it again. A kernel without State starts over with a larger
//! magazine (its arrays keep their chunks). Chunks stay with the kernel's arrays across calls,
//! so repeated calls of the same size take none.
use crate::abi::{ComputeFn, Library, VaryingInput};
use crate::compile::{self, EntryLayout};
use crate::discover::generic_arg_full;
use crate::ffi::{Direction, Module};
use crate::json::Json;
use crate::{engine_slang_dir, schema_module};
use se_fabric::arena::{Arena, ArenaConfig};
use se_fabric::{BlockRef, Kind, Schema};
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// How a kernel parameter is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelParamKind {
    /// A plain value (`in`).
    Uniform,
    /// `In<T>`: read-only elements.
    In,
    /// `Out<T>` / `Scratch<T>`: elements the kernel writes, in chunks; grows on request.
    Out,
    /// `State<S>`: the resume state of a resumable kernel.
    State,
    /// `Flat<T>`: a contiguous array (one run of the kernel memory) for random access.
    Flat,
}

#[derive(Debug, Clone)]
pub struct KernelParam {
    pub name: String,
    pub kind: KernelParamKind,
    /// The uniform's type, the element type of `In` / `Out` or the state type (Slang spelling).
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct KernelDecl {
    /// `[Kernel("name")]`.
    pub name: String,
    pub func: String,
    pub params: Vec<KernelParam>,
    /// Returns a `uint` status (0 = ok, `KERNEL_MORE`, else an error code); else `void`.
    pub status: bool,
}

/// "Refill the magazine and call again" (`kernel.slang` `KERNEL_MORE`).
pub const KERNEL_MORE: u32 = u32::MAX;

pub struct KernelOptions {
    /// Working directory: generated sources, object, DLL, reflection and the cache key.
    pub out_dir: PathBuf,
    /// Kernel files (`module.ron` `kernels`); compiled together as one module.
    pub files: Vec<PathBuf>,
    /// LLVM target features, e.g. `host_cpu_features()`.
    pub cpu_features: Option<String>,
}

/// Finds every `[Kernel]` function of `files`.
pub fn discover_kernels(search_paths: &[&str], files: &[&str]) -> Result<Vec<KernelDecl>, String> {
    let module = Module::load(search_paths, files, &[("__se_kanchor.slang", "void __se_kanchor() {}")])?;
    let anchor = module.find_function("__se_kanchor").ok_or("anchor function not found")?;
    let module_decl = anchor.decl().parent().ok_or("anchor has no parent declaration")?;
    let mut out = Vec::new();
    for child in module_decl.children() {
        let Some(f) = child.as_function() else { continue };
        let attrs = f.attributes();
        let Some(k) = attrs.iter().find(|a| a.name == "Kernel") else { continue };
        let func = f.name();
        let status = match f.result_text().as_str() {
            "void" => false,
            "uint" => true,
            other => return Err(format!("kernel {func}: must return void or uint (a status), not {other}")),
        };
        let mut params = Vec::new();
        for p in f.params() {
            let name = p.name();
            let ty = p.ty();
            let kind = match ty.name().as_str() {
                "In" => KernelParamKind::In,
                "Out" | "Scratch" => KernelParamKind::Out,
                "State" => KernelParamKind::State,
                "Flat" => KernelParamKind::Flat,
                _ => KernelParamKind::Uniform,
            };
            if p.direction() != Direction::In {
                return Err(format!("kernel {func}: parameter {name} must be `in` (Out<T> writes through)"));
            }
            let ty = match kind {
                KernelParamKind::Uniform => ty.text(),
                _ => generic_arg_full(&ty).ok_or_else(|| format!("kernel {func}: {name}: cannot read the element type"))?,
            };
            if name.starts_with("k_") {
                return Err(format!("kernel {func}: parameter names starting with k_ are reserved"));
            }
            params.push(KernelParam { name, kind, ty });
        }
        let name = k.args.first().cloned().unwrap_or_else(|| func.clone());
        if out.iter().any(|d: &KernelDecl| d.name == name) {
            return Err(format!("duplicate kernel name \"{name}\""));
        }
        out.push(KernelDecl { name, func, params, status });
    }
    Ok(out)
}

fn entry_name(d: &KernelDecl) -> String {
    format!("kernel__{}", d.func)
}

/// The generated entries: one `numthreads(1)` compute entry per kernel. Per input `i_` / `in_`;
/// per output `ot_` (an unused typed buffer: its element layout for reflection), `oh_` (length,
/// chunk count, table capacity, chunk table), `os_` (log2 elements per chunk), `ost_` (stride);
/// per state `sb_`; shared: the kernel memory `k_mem`, the chunk magazine `k_mag`, the status word.
pub fn generate(decls: &[KernelDecl]) -> String {
    let mut out =
        String::from("// GENERATED kernel entries (spec 15 §2). Do not edit.\nimport fabric;\nimport schema;\nimport kernel;\n\n");
    for d in decls {
        let mut sig = Vec::new();
        let mut args = Vec::new();
        for p in &d.params {
            let (n, t) = (&p.name, &p.ty);
            match p.kind {
                KernelParamKind::Uniform => {
                    sig.push(format!("uniform {t} u_{n}"));
                    args.push(format!("u_{n}"));
                }
                KernelParamKind::In => {
                    sig.push(format!("uniform StructuredBuffer<{t}> i_{n}"));
                    sig.push(format!("uniform uint in_{n}"));
                    args.push(format!("In<{t}>(i_{n}, in_{n})"));
                }
                KernelParamKind::Out => {
                    sig.push(format!("uniform RWStructuredBuffer<{t}> ot_{n}"));
                    sig.push(format!("uniform RWStructuredBuffer<uint> oh_{n}"));
                    sig.push(format!("uniform uint os_{n}"));
                    sig.push(format!("uniform uint ost_{n}"));
                    args.push(format!("Out<{t}>(k_mem, k_mag, oh_{n}, os_{n}, ost_{n})"));
                }
                KernelParamKind::State => {
                    sig.push(format!("uniform RWStructuredBuffer<{t}> sb_{n}"));
                    args.push(format!("State<{t}>(sb_{n})"));
                }
                KernelParamKind::Flat => {
                    sig.push(format!("uniform RWStructuredBuffer<{t}> ft_{n}"));
                    sig.push(format!("uniform RWStructuredBuffer<uint> fh_{n}"));
                    sig.push(format!("uniform uint fc_{n}"));
                    args.push(format!("Flat<{t}>(ft_{n}, k_mag, fh_{n}, fc_{n})"));
                }
            }
        }
        sig.push("uniform RWByteAddressBuffer k_mem".into());
        sig.push("uniform RWStructuredBuffer<uint> k_mag".into());
        sig.push("uniform RWStructuredBuffer<uint> k_status".into());
        writeln!(out, "// ---- kernel {} ({}) ----", d.name, d.func).unwrap();
        writeln!(out, "[shader(\"compute\")]\n[numthreads(1, 1, 1)]\nvoid {}({})\n{{", entry_name(d), sig.join(", ")).unwrap();
        if d.status {
            writeln!(out, "    k_status[0] = {}({});", d.func, args.join(", ")).unwrap();
        } else {
            writeln!(out, "    {}({});\n    k_status[0] = 0u;", d.func, args.join(", ")).unwrap();
        }
        out.push_str("}\n\n");
    }
    out
}

/// C-layout (size, alignment) of a reflected type (`-fvk-use-c-layout`).
fn c_layout(t: &Json) -> Option<(usize, usize)> {
    match t.get("kind")?.str()? {
        "scalar" => {
            let s = match t.get("scalarType")?.str()? {
                "int8" | "uint8" => 1,
                "int16" | "uint16" | "float16" => 2,
                "int32" | "uint32" | "float32" | "bool" => 4,
                "int64" | "uint64" | "float64" => 8,
                _ => return None,
            };
            Some((s, s))
        }
        "vector" => {
            let (s, a) = c_layout(t.get("elementType")?)?;
            Some((s * t.get("elementCount")?.num()? as usize, a))
        }
        "matrix" => {
            let (s, a) = c_layout(t.get("elementType")?)?;
            Some((s * (t.get("rowCount")?.num()? * t.get("columnCount")?.num()?) as usize, a))
        }
        "array" => {
            let (s, a) = c_layout(t.get("elementType")?)?;
            Some((s.next_multiple_of(a) * t.get("elementCount")?.num()? as usize, a))
        }
        "struct" => {
            let (mut end, mut align) = (0usize, 1usize);
            for f in t.get("fields")?.arr() {
                let (s, a) = c_layout(f.get("type")?)?;
                let off = f.at(&["binding", "offset"])?.num()? as usize;
                end = end.max(off + s);
                align = align.max(a);
            }
            Some((end.next_multiple_of(align).max(1), align))
        }
        _ => None,
    }
}

/// Element stride of the buffer parameter `param` of entry `entry` in the reflection JSON.
fn buffer_stride(j: &Json, entry: &str, param: &str) -> Option<usize> {
    let e = j.get("entryPoints")?.arr().iter().find(|e| e.get("name").and_then(Json::str) == Some(entry))?;
    let p = e.get("parameters")?.arr().iter().find(|p| p.get("name").and_then(Json::str) == Some(param))?;
    c_layout(p.at(&["type", "resultType"])?).map(|(s, _)| s)
}

fn fnv(h: &mut u64, b: &[u8]) {
    for &x in b {
        *h = (*h ^ x as u64).wrapping_mul(0x100000001b3);
    }
    *h = (*h ^ b.len() as u64).wrapping_mul(0x100000001b3);
}

/// Builds the kernel library of `opts.files` against `schema` (cached in `opts.out_dir` by a
/// hash of the sources, the engine modules and the schema). No files, or no kernels: an empty
/// library.
pub fn build_kernels(schema: &Schema, opts: &KernelOptions) -> Result<KernelLib, String> {
    if opts.files.is_empty() {
        return Ok(KernelLib::empty());
    }
    std::fs::create_dir_all(&opts.out_dir).map_err(|e| format!("{}: {e}", opts.out_dir.display()))?;
    let schema_src = schema_module(schema)?;
    let schema_path = opts.out_dir.join("schema.slang");
    if std::fs::read_to_string(&schema_path).ok().as_deref() != Some(schema_src.as_str()) {
        std::fs::write(&schema_path, &schema_src).map_err(|e| e.to_string())?;
    }
    let mut search = vec![engine_slang_dir(), opts.out_dir.clone()];
    for f in &opts.files {
        if let Some(dir) = f.parent().map(Path::to_path_buf)
            && !search.contains(&dir)
        {
            search.push(dir);
        }
    }
    let to_s = |p: &PathBuf| p.to_string_lossy().into_owned();
    let search_s: Vec<String> = search.iter().map(to_s).collect();
    let files_s: Vec<String> = opts.files.iter().map(to_s).collect();
    let decls = discover_kernels(
        &search_s.iter().map(String::as_str).collect::<Vec<_>>(),
        &files_s.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    if decls.is_empty() {
        return Ok(KernelLib::empty());
    }
    let generated = generate(&decls);

    // cache key: generated entries, schema, kernel files, the files they may import from their
    // directories and the engine modules
    let mut h = 0xcbf29ce484222325u64;
    fnv(&mut h, generated.as_bytes());
    fnv(&mut h, schema_src.as_bytes());
    fnv(&mut h, opts.cpu_features.as_deref().unwrap_or("").as_bytes());
    let mut deps: Vec<PathBuf> = search
        .iter()
        .filter(|d| **d != opts.out_dir)
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path())))
        .filter(|p| p.extension().is_some_and(|x| x == "slang"))
        .collect();
    deps.sort();
    deps.dedup();
    for p in &deps {
        fnv(&mut h, p.to_string_lossy().as_bytes());
        fnv(&mut h, &std::fs::read(p).unwrap_or_default());
    }
    let key = format!("{h:016x}");
    let (dll, refl, key_path) =
        (opts.out_dir.join("kernels_cpu.dll"), opts.out_dir.join("kernels_cpu.json"), opts.out_dir.join("kernels.key"));
    let cached = std::fs::read_to_string(&key_path).ok().as_deref() == Some(key.as_str()) && dll.exists() && refl.exists();
    if !cached {
        std::fs::remove_file(&key_path).ok();
        compile::compile_named("kernels", &search, &opts.files, &generated, &opts.out_dir, opts.cpu_features.as_deref())?;
        std::fs::write(&key_path, &key).map_err(|e| e.to_string())?;
    }
    let text = std::fs::read_to_string(&refl).map_err(|e| format!("{}: {e}", refl.display()))?;
    let (layouts, json) = compile::read_reflection(&text)?;
    KernelLib::load(&dll, decls, &layouts, &json)
}

// ---- kernel memory -----------------------------------------------------------------------------
/// Chunk size (`kernel.slang` `KERNEL_CHUNK_SHIFT`).
pub const CHUNK_SHIFT: u32 = 16;
pub const CHUNK_BYTES: usize = 1 << CHUNK_SHIFT;
/// Chunks one array can link (its table): 4096 x 64 KiB = 256 MiB.
pub const MAX_CHUNKS: usize = 4096;
/// Header words before an array's chunk table and before the magazine's chunk references.
const HDR: usize = 4;
/// The arena order chunks are carved from (4 MiB: 63 chunks, the first holds the block header).
const POOL_ORDER: u8 = 22;
/// The largest block of kernel memory: a flat array holds up to 1 GiB.
const POOL_MAX_ORDER: u8 = 30;
/// Kernel memory: byte offsets below 2 GiB (Slang sign-extends byte-address-buffer offsets).
const POOL_RESERVE: u64 = 1 << 31;
/// Chunks in a call's first magazine.
const FIRST_MAGAZINE: usize = 64;

/// The kernels' memory: 64 KiB chunks carved from 4 MiB blocks of an arena (the fabric's
/// allocator), addressed by 32-bit byte offsets. Free chunks are kept for the next call.
struct ChunkPool {
    arena: Arena,
    free: Vec<u32>,
}

impl ChunkPool {
    fn new() -> Result<ChunkPool, String> {
        let arena = Arena::create(ArenaConfig { reserve_bytes: POOL_RESERVE, min_order: CHUNK_SHIFT as u8, max_order: POOL_MAX_ORDER })
            .map_err(|e| format!("kernel memory: {e:?}"))?;
        Ok(ChunkPool { arena, free: Vec::new() })
    }
    fn take(&mut self) -> Result<u32, String> {
        if self.free.is_empty() {
            let b = self.arena.alloc(POOL_ORDER, Kind::Scratch).map_err(|e| format!("kernel memory: {e:?}"))?;
            let first = (self.arena.offset(b) >> CHUNK_SHIFT) as u32;
            // chunk 0 of the block holds its header
            self.free.extend((first + 1..first + (1 << (POOL_ORDER as u32 - CHUNK_SHIFT))).rev());
        }
        Ok(self.free.pop().unwrap())
    }
    fn give(&mut self, c: u32) {
        self.free.push(c);
    }
    fn chunk(&self, c: u32) -> *mut u8 {
        unsafe { self.arena.base().add((c as usize) << CHUNK_SHIFT) }
    }
    /// A run of at least `bytes` (one block; the payload after its header): the block, the
    /// payload's address, its size.
    fn alloc_run(&mut self, bytes: usize) -> Result<(BlockRef, u32, usize), String> {
        let order = (bytes + 64).next_power_of_two().trailing_zeros().max(CHUNK_SHIFT) as u8;
        if order > POOL_MAX_ORDER {
            return Err(format!("kernel memory: a flat array of {bytes} bytes is larger than 1 GiB"));
        }
        let b = self.arena.alloc(order, Kind::Scratch).map_err(|e| format!("kernel memory: {e:?}"))?;
        Ok((b, self.arena.offset(b) as u32 + 64, (1usize << order) - 64))
    }
    fn free_run(&mut self, b: BlockRef) {
        self.arena.free(b);
    }
    fn at(&self, addr: u32) -> *mut u8 {
        unsafe { self.arena.base().add(addr as usize) }
    }
}

/// Gives flat slot `s` a run of at least `need` elements, keeping its first `keep` elements.
fn grow_flat(pool: &mut ChunkPool, s: &mut Slot, need: usize, keep: usize) -> Result<(), String> {
    let elems = need.max(2 * s.cap as usize).max(16);
    let (b, base, size) = pool.alloc_run(elems * s.stride)?;
    if let Some(old) = s.run {
        let n = keep.min(s.cap as usize) * s.stride;
        unsafe { std::ptr::copy_nonoverlapping(pool.at(s.base), pool.at(base), n) };
        pool.free_run(old);
    }
    s.run = Some(b);
    s.base = base;
    s.cap = (size / s.stride) as u32;
    Ok(())
}

struct Slot {
    kind: KernelParamKind,
    name: String,
    stride: usize,
    /// Uniform: (offset, size); In: (i_, in_); Out: (ot_, oh_, os_, ost_); State: (sb_); Flat:
    /// (ft_: the run as a typed buffer, fh_, fc_).
    offs: [usize; 4],
    /// Flat: its run of kernel memory, the run's address and capacity (elements).
    run: Option<BlockRef>,
    base: u32,
    cap: u32,
    /// Out: log2 of elements per chunk.
    shift: u32,
    /// Out: length, chunk count, table capacity, the most chunks a refused request asked for,
    /// then the chunk table; Flat: length, 0, pushes refused, the most elements asked for;
    /// State: the state (zeroed on a fresh call).
    words: Vec<u32>,
}

/// A loaded kernel and its outputs' chunks.
pub struct Kernel {
    pub decl: KernelDecl,
    f: ComputeFn,
    size: usize,
    /// Offsets of `k_mem`, `k_mag`, `k_status`.
    shared: [usize; 3],
    slots: Vec<Slot>,
    /// Chunks the next call's magazine starts with (doubles when a call ran short).
    magazine: usize,
    /// The magazine: chunks kept for the next call (taken from the pool as needed).
    spare: Vec<u32>,
    resumable: bool,
}

/// Counters of the last call of a kernel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallStats {
    /// Kernel entries: 1 + resumes + restarts.
    pub runs: u32,
    /// Times a resumable kernel continued after a refill (KERNEL_MORE).
    pub resumes: u32,
    /// Times a kernel without State started over with a larger magazine.
    pub restarts: u32,
    /// Chunks the call's arrays took from its magazine (outputs and scratch that grew).
    pub chunks_taken: u32,
}

pub struct KernelLib {
    pool: Option<ChunkPool>,
    kernels: Vec<Kernel>,
    // after the kernels: their entries point into it
    _lib: Option<Library>,
}

impl KernelLib {
    pub fn empty() -> KernelLib {
        KernelLib { _lib: None, kernels: Vec::new(), pool: None }
    }

    fn load(
        dll: &Path,
        decls: Vec<KernelDecl>,
        layouts: &std::collections::BTreeMap<String, EntryLayout>,
        j: &Json,
    ) -> Result<KernelLib, String> {
        let lib = Library::load(dll)?;
        let mut kernels = Vec::new();
        for d in decls {
            let en = entry_name(&d);
            let f = lib.entry(&en).ok_or_else(|| format!("kernel library: no entry {en}"))?;
            let layout = layouts.get(&en).ok_or_else(|| format!("kernel library: no layout of {en}"))?;
            let off = |p: &str| layout.params.get(p).map(|l| l.offset).ok_or_else(|| format!("kernel {}: no parameter {p}", d.name));
            let stride_of = |p: &str| buffer_stride(j, &en, p).ok_or_else(|| format!("kernel {}: {p}: element layout", d.name));
            let mut slots = Vec::new();
            for p in &d.params {
                let n = &p.name;
                let mut slot = Slot {
                    kind: p.kind,
                    name: n.clone(),
                    stride: 0,
                    offs: [0; 4],
                    run: None,
                    base: 0,
                    cap: 0,
                    shift: 0,
                    words: Vec::new(),
                };
                match p.kind {
                    KernelParamKind::Uniform => {
                        let l = layout.params.get(&format!("u_{n}")).ok_or_else(|| format!("kernel {}: no parameter u_{n}", d.name))?;
                        slot.offs = [l.offset, l.size, 0, 0];
                        slot.stride = l.size;
                    }
                    KernelParamKind::In => {
                        slot.stride = stride_of(&format!("i_{n}"))?;
                        slot.offs = [off(&format!("i_{n}"))?, off(&format!("in_{n}"))?, 0, 0];
                    }
                    KernelParamKind::Out => {
                        slot.stride = stride_of(&format!("ot_{n}"))?;
                        if slot.stride > CHUNK_BYTES {
                            return Err(format!("kernel {}: {n}: elements of {} bytes do not fit a 64 KiB chunk", d.name, slot.stride));
                        }
                        // the most elements a chunk holds, a power of two
                        slot.shift = (CHUNK_BYTES / slot.stride).ilog2();
                        slot.offs =
                            [off(&format!("ot_{n}"))?, off(&format!("oh_{n}"))?, off(&format!("os_{n}"))?, off(&format!("ost_{n}"))?];
                        slot.words = vec![0; HDR + MAX_CHUNKS];
                        slot.words[2] = MAX_CHUNKS as u32;
                    }
                    KernelParamKind::State => {
                        slot.stride = stride_of(&format!("sb_{n}"))?;
                        slot.offs = [off(&format!("sb_{n}"))?, 0, 0, 0];
                        slot.words = vec![0; slot.stride.div_ceil(4).max(2) + 1];
                    }
                    KernelParamKind::Flat => {
                        slot.stride = stride_of(&format!("ft_{n}"))?;
                        slot.offs = [off(&format!("ft_{n}"))?, off(&format!("fh_{n}"))?, off(&format!("fc_{n}"))?, 0];
                        slot.words = vec![0; HDR];
                    }
                }
                slots.push(slot);
            }
            let resumable = slots.iter().any(|s| s.kind == KernelParamKind::State);
            kernels.push(Kernel {
                shared: [off("k_mem")?, off("k_mag")?, off("k_status")?],
                size: layout.size,
                f,
                slots,
                decl: d,
                magazine: FIRST_MAGAZINE,
                spare: Vec::new(),
                resumable,
            });
        }
        Ok(KernelLib { pool: Some(ChunkPool::new()?), kernels, _lib: Some(lib) })
    }

    pub fn kernels(&self) -> impl Iterator<Item = &KernelDecl> {
        self.kernels.iter().map(|k| &k.decl)
    }

    pub fn has(&self, name: &str) -> bool {
        self.kernels.iter().any(|k| k.decl.name == name)
    }

    /// Starts a call of kernel `name`.
    pub fn call(&mut self, name: &str) -> Result<Call<'_>, String> {
        let k = self.kernels.iter_mut().find(|k| k.decl.name == name).ok_or_else(|| format!("no kernel \"{name}\" (module kernels)"))?;
        let n = k.slots.len();
        let pool = self.pool.as_mut().ok_or("the kernel library has no memory")?;
        Ok(Call { k, pool, uniforms: vec![None; n], inputs: vec![None; n] })
    }

    /// Returns the chunks every kernel's outputs and scratch hold to the pool (they are taken
    /// again on demand).
    pub fn trim(&mut self) {
        let Some(pool) = self.pool.as_mut() else { return };
        for k in &mut self.kernels {
            for s in k.slots.iter_mut().filter(|s| s.kind == KernelParamKind::Out) {
                for &c in &s.words[HDR..HDR + s.words[1] as usize] {
                    pool.give(c);
                }
                s.words[0] = 0;
                s.words[1] = 0;
            }
            for c in k.spare.drain(..) {
                pool.give(c);
            }
            for s in k.slots.iter_mut().filter(|s| s.kind == KernelParamKind::Flat) {
                if let Some(b) = s.run.take() {
                    pool.free_run(b);
                }
                s.words[0] = 0;
                s.base = 0;
                s.cap = 0;
            }
        }
    }
}

/// One call of a kernel: set every uniform and input, then [`Call::run`].
pub struct Call<'a> {
    k: &'a mut Kernel,
    pool: &'a mut ChunkPool,
    uniforms: Vec<Option<Vec<u8>>>,
    /// (pointer, elements)
    inputs: Vec<Option<(*const u8, usize)>>,
}

impl<'a> Call<'a> {
    fn slot(&self, name: &str, kind: KernelParamKind) -> Result<usize, String> {
        let k = &self.k.decl.name;
        let i = self.k.slots.iter().position(|s| s.name == name).ok_or_else(|| format!("kernel {k}: no parameter {name}"))?;
        if self.k.slots[i].kind != kind {
            return Err(format!("kernel {k}: {name} is {:?}, not {kind:?}", self.k.slots[i].kind));
        }
        Ok(i)
    }

    /// Sets uniform `name`; `T` must have the parameter's C layout (trailing padding allowed).
    pub fn uniform<T: Copy>(mut self, name: &str, v: &T) -> Result<Self, String> {
        let i = self.slot(name, KernelParamKind::Uniform)?;
        let size = self.k.slots[i].offs[1];
        let n = size_of::<T>();
        if n < size || n >= size + 16 {
            return Err(format!("kernel {}: uniform {name} is {size} bytes, the Rust value {n}", self.k.decl.name));
        }
        let b = unsafe { std::slice::from_raw_parts(v as *const T as *const u8, size) };
        self.uniforms[i] = Some(b.to_vec());
        Ok(self)
    }

    /// Binds input `name` to `v` (not copied; `T` must have the element's C layout).
    pub fn input<T: Copy>(mut self, name: &str, v: &'a [T]) -> Result<Self, String> {
        let i = self.slot(name, KernelParamKind::In)?;
        let s = self.k.slots[i].stride;
        if size_of::<T>() != s {
            return Err(format!("kernel {}: input {name} has {s}-byte elements, the Rust type {}", self.k.decl.name, size_of::<T>()));
        }
        self.inputs[i] = Some((v.as_ptr() as *const u8, v.len()));
        Ok(self)
    }

    /// Gives output `name` room for `n` elements before the call (takes its chunks or its run
    /// now).
    pub fn capacity(self, name: &str, n: usize) -> Result<Self, String> {
        let k = &self.k.decl.name;
        let i = self.k.slots.iter().position(|s| s.name == name).ok_or_else(|| format!("kernel {k}: no parameter {name}"))?;
        if self.k.slots[i].kind == KernelParamKind::Flat {
            let s = &mut self.k.slots[i];
            if n > s.cap as usize {
                grow_flat(self.pool, s, n, s.words[0] as usize)?;
            }
            return Ok(self);
        }
        let i = self.slot(name, KernelParamKind::Out)?;
        let s = &mut self.k.slots[i];
        let chunks = n.div_ceil(1 << s.shift).min(MAX_CHUNKS);
        while (s.words[1] as usize) < chunks {
            let c = self.pool.take()?;
            let have = s.words[1] as usize;
            s.words[HDR + have] = c;
            s.words[1] += 1;
        }
        Ok(self)
    }

    /// Runs the kernel. When its magazine runs out a resumable kernel is refilled and continues;
    /// one without State starts over with a larger magazine (its arrays emptied, their chunks
    /// kept).
    pub fn run(self) -> Result<Outputs<'a>, String> {
        let Call { k, pool, uniforms, inputs } = self;
        let name = k.decl.name.clone();
        for (i, s) in k.slots.iter().enumerate() {
            match s.kind {
                KernelParamKind::Uniform if uniforms[i].is_none() => return Err(format!("kernel {name}: uniform {} not set", s.name)),
                KernelParamKind::In if inputs[i].is_none() => return Err(format!("kernel {name}: input {} not set", s.name)),
                _ => {}
            }
        }
        let max_stride = k.slots.iter().map(|s| s.stride).max().unwrap_or(0);
        let zero = vec![0u64; max_stride.div_ceil(8).max(1)];
        // a non-null, aligned pointer for the layout-only `ot_` buffers (never read)
        let dummy = [0u64; 1];
        let mut block = vec![0u64; k.size.div_ceil(8).max(1)];
        let mut status = [0u32; 1];
        let mut stats = CallStats::default();
        let fresh = |k: &mut Kernel| {
            for s in &mut k.slots {
                match s.kind {
                    KernelParamKind::Out | KernelParamKind::Flat => s.words[0] = 0,
                    KernelParamKind::State => s.words.fill(0),
                    _ => {}
                }
            }
        };
        fresh(k);
        let mut mag: Vec<u32> = Vec::new();
        for _ in 0..64 {
            // the magazine
            while k.spare.len() < k.magazine {
                k.spare.push(pool.take()?);
            }
            // the kernel takes from the end: lowest address last, so an array that takes several
            // chunks in one step gets consecutive ones (contiguous views)
            k.spare.sort_unstable_by(|a, b| b.cmp(a));
            mag.clear();
            mag.resize(HDR, 0);
            mag.extend_from_slice(&k.spare);
            mag[0] = k.spare.len() as u32;
            for s in k.slots.iter_mut().filter(|s| matches!(s.kind, KernelParamKind::Out | KernelParamKind::Flat)) {
                s.words[3] = 0;
                if s.kind == KernelParamKind::Flat {
                    s.words[2] = 0;
                }
            }

            let base = block.as_mut_ptr() as *mut u8;
            let put = |off: usize, b: &[u8]| unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), base.add(off), b.len()) };
            let buffer = |off: usize, p: *const u8, n: usize| {
                put(off, &(p as u64).to_ne_bytes());
                put(off + 8, &(n as u64).to_ne_bytes());
            };
            for (i, s) in k.slots.iter_mut().enumerate() {
                match s.kind {
                    KernelParamKind::Uniform => put(s.offs[0], uniforms[i].as_ref().unwrap()),
                    KernelParamKind::In => {
                        let (p, n) = inputs[i].unwrap();
                        // an empty input reads one zeroed element
                        let (p, cnt) = if n == 0 { (zero.as_ptr() as *const u8, 1usize) } else { (p, n) };
                        buffer(s.offs[0], p, cnt);
                        put(s.offs[1], &(n as u32).to_ne_bytes());
                    }
                    KernelParamKind::Out => {
                        buffer(s.offs[0], dummy.as_ptr() as *const u8, 0);
                        buffer(s.offs[1], s.words.as_mut_ptr() as *const u8, s.words.len());
                        put(s.offs[2], &s.shift.to_ne_bytes());
                        put(s.offs[3], &(s.stride as u32).to_ne_bytes());
                    }
                    KernelParamKind::State => buffer(s.offs[0], s.words.as_mut_ptr() as *const u8, 1),
                    KernelParamKind::Flat => {
                        // the run as a typed buffer; without one, a zeroed element (reads only)
                        if s.run.is_some() {
                            buffer(s.offs[0], pool.at(s.base) as *const u8, s.cap as usize);
                        } else {
                            buffer(s.offs[0], zero.as_ptr() as *const u8, 1);
                        }
                        buffer(s.offs[1], s.words.as_mut_ptr() as *const u8, s.words.len());
                        put(s.offs[2], &s.cap.to_ne_bytes());
                    }
                }
            }
            buffer(k.shared[0], pool.arena.base(), POOL_RESERVE as usize);
            buffer(k.shared[1], mag.as_mut_ptr() as *const u8, mag.len());
            buffer(k.shared[2], status.as_mut_ptr() as *const u8, 1);
            let mut v = VaryingInput::ONE;
            status[0] = 0;
            unsafe { (k.f)(&mut v, block.as_mut_ptr() as *mut _, std::ptr::null_mut()) };
            stats.runs += 1;

            // chunks the kernel did not take stay in the kernel's magazine; what the arrays lack
            let (left, refused, overflow) = (mag[0] as usize, mag[1] != 0, mag[2]);
            stats.chunks_taken += (k.spare.len() - left) as u32;
            k.spare.clear();
            k.spare.extend_from_slice(&mag[HDR..HDR + left]);
            let lacking: usize =
                k.slots.iter().filter(|s| s.kind == KernelParamKind::Out).map(|s| s.words[3].saturating_sub(s.words[1]) as usize).sum();
            if overflow > 0 {
                return Err(format!("kernel {name}: an array outgrew its chunk table ({MAX_CHUNKS} chunks)"));
            }
            // flat arrays that asked for more get a larger run (keeping what they hold)
            for s in k.slots.iter_mut().filter(|s| s.kind == KernelParamKind::Flat) {
                if s.words[3] > s.cap {
                    grow_flat(pool, s, s.words[3] as usize, s.words[0] as usize)?;
                }
            }
            if status[0] == KERNEL_MORE {
                if !k.resumable {
                    return Err(format!("kernel {name} returned KERNEL_MORE without a State parameter"));
                }
                stats.resumes += 1;
                if lacking > 0 {
                    k.magazine = (2 * k.magazine).max(lacking);
                }
                continue;
            }
            if refused {
                // ran short without resuming: start over, with room for what it lacked
                stats.restarts += 1;
                if lacking > 0 {
                    k.magazine = (2 * k.magazine).max(lacking + FIRST_MAGAZINE);
                }
                fresh(k);
                continue;
            }
            if status[0] != 0 {
                return Err(format!("kernel {name} failed: error {}", status[0]));
            }
            return Ok(Outputs { k, pool, stats });
        }
        Err(format!("kernel {name}: kept running out of memory (64 runs)"))
    }
}

/// The outputs of a finished call (valid until the kernel is called again).
pub struct Outputs<'a> {
    k: &'a Kernel,
    pool: &'a ChunkPool,
    pub stats: CallStats,
}

impl Outputs<'_> {
    fn slot(&self, name: &str) -> Result<&Slot, String> {
        self.k
            .slots
            .iter()
            .find(|s| s.name == name && matches!(s.kind, KernelParamKind::Out | KernelParamKind::Flat))
            .ok_or_else(|| format!("kernel {}: no output {name}", self.k.decl.name))
    }
    /// Elements in output `name`.
    pub fn len(&self, name: &str) -> Result<usize, String> {
        Ok(self.slot(name)?.words[0] as usize)
    }
    /// The element stride of output `name`.
    pub fn stride(&self, name: &str) -> Result<usize, String> {
        Ok(self.slot(name)?.stride)
    }
    /// Output `name` in place: the used bytes of each chunk, in order (no copy); a flat array is
    /// one piece.
    pub fn chunks(&self, name: &str) -> Result<Vec<&[u8]>, String> {
        let s = self.slot(name)?;
        if s.kind == KernelParamKind::Flat {
            let n = (s.words[0] as usize).min(s.cap as usize) * s.stride;
            return Ok(if n == 0 { Vec::new() } else { vec![unsafe { std::slice::from_raw_parts(self.pool.at(s.base) as *const u8, n) }] });
        }
        let (mut left, per) = (s.words[0] as usize, 1usize << s.shift);
        let mut out = Vec::new();
        for &c in &s.words[HDR..HDR + s.words[1] as usize] {
            if left == 0 {
                break;
            }
            let n = left.min(per);
            out.push(unsafe { std::slice::from_raw_parts(self.pool.chunk(c) as *const u8, n * s.stride) });
            left -= n;
        }
        Ok(out)
    }
    /// Output `name` as elements of `T` (must have the element's C layout), gathered from its
    /// chunks.
    pub fn get<T: Copy>(&self, name: &str) -> Result<Vec<T>, String> {
        let s = self.slot(name)?;
        if size_of::<T>() != s.stride {
            return Err(format!(
                "kernel {}: output {name} has {}-byte elements, the Rust type {}",
                self.k.decl.name,
                s.stride,
                size_of::<T>()
            ));
        }
        let mut v: Vec<T> = Vec::with_capacity(s.words[0] as usize);
        for part in self.chunks(name)? {
            let n = part.len() / s.stride;
            unsafe {
                std::ptr::copy_nonoverlapping(part.as_ptr() as *const T, v.as_mut_ptr().add(v.len()), n);
                v.set_len(v.len() + n);
            }
        }
        Ok(v)
    }
}
