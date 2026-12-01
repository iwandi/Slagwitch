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
//! Growth protocol: every `Out<T>` / `Scratch<T>` records the elements the kernel needs; when
//! one was short the runner grows it (next power of two) and calls the kernel again. Buffers stay
//! with the kernel, so repeated calls of the same size do not allocate.
use crate::abi::{ComputeFn, Library, VaryingInput};
use crate::compile::{self, EntryLayout};
use crate::discover::generic_arg_full;
use crate::ffi::{Direction, Module};
use crate::json::Json;
use crate::{engine_slang_dir, schema_module};
use se_fabric::Schema;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// How a kernel parameter is bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelParamKind {
    /// A plain value (`in`).
    Uniform,
    /// `In<T>`: read-only elements.
    In,
    /// `Out<T>` / `Scratch<T>`: elements the kernel writes; grows on request.
    Out,
}

#[derive(Debug, Clone)]
pub struct KernelParam {
    pub name: String,
    pub kind: KernelParamKind,
    /// The uniform's type, or the element type of `In` / `Out` (Slang spelling).
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct KernelDecl {
    /// `[Kernel("name")]`.
    pub name: String,
    pub func: String,
    pub params: Vec<KernelParam>,
    /// Returns a `uint` error code (0 = ok); else `void`.
    pub status: bool,
}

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
            other => return Err(format!("kernel {func}: must return void or uint (an error code), not {other}")),
        };
        let mut params = Vec::new();
        for p in f.params() {
            let name = p.name();
            let ty = p.ty();
            let kind = match ty.name().as_str() {
                "In" => KernelParamKind::In,
                "Out" | "Scratch" => KernelParamKind::Out,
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

/// The generated entries: one `numthreads(1)` compute entry per kernel, binding flat buffers
/// (`i_` / `in_` per input, `o_` / `os_` / `oc_` per output) and the status word `k_status`.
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
                    sig.push(format!("uniform RWStructuredBuffer<{t}> o_{n}"));
                    sig.push(format!("uniform RWStructuredBuffer<uint> os_{n}"));
                    sig.push(format!("uniform uint oc_{n}"));
                    args.push(format!("Out<{t}>(o_{n}, os_{n}, oc_{n})"));
                }
            }
        }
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

struct Slot {
    kind: KernelParamKind,
    name: String,
    stride: usize,
    /// Uniform: (offset, size); In: (i_, in_); Out: (o_, os_, oc_).
    offs: [usize; 3],
    /// Out: the buffer (8-byte words), its capacity in elements and its state words.
    buf: Vec<u64>,
    cap: usize,
    state: [u32; 2],
}

/// A loaded kernel and its output buffers.
pub struct Kernel {
    pub decl: KernelDecl,
    f: ComputeFn,
    size: usize,
    status_off: usize,
    slots: Vec<Slot>,
}

pub struct KernelLib {
    _lib: Option<Library>,
    kernels: Vec<Kernel>,
}

impl KernelLib {
    pub fn empty() -> KernelLib {
        KernelLib { _lib: None, kernels: Vec::new() }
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
            let mut slots = Vec::new();
            for p in &d.params {
                let n = &p.name;
                let (offs, stride) = match p.kind {
                    KernelParamKind::Uniform => {
                        let l = layout.params.get(&format!("u_{n}")).ok_or_else(|| format!("kernel {}: no parameter u_{n}", d.name))?;
                        ([l.offset, l.size, 0], l.size)
                    }
                    KernelParamKind::In => {
                        let s =
                            buffer_stride(j, &en, &format!("i_{n}")).ok_or_else(|| format!("kernel {}: {n}: element layout", d.name))?;
                        ([off(&format!("i_{n}"))?, off(&format!("in_{n}"))?, 0], s)
                    }
                    KernelParamKind::Out => {
                        let s =
                            buffer_stride(j, &en, &format!("o_{n}")).ok_or_else(|| format!("kernel {}: {n}: element layout", d.name))?;
                        ([off(&format!("o_{n}"))?, off(&format!("os_{n}"))?, off(&format!("oc_{n}"))?], s)
                    }
                };
                slots.push(Slot { kind: p.kind, name: n.clone(), stride, offs, buf: Vec::new(), cap: 0, state: [0; 2] });
            }
            kernels.push(Kernel { status_off: off("k_status")?, size: layout.size, f, slots, decl: d });
        }
        Ok(KernelLib { _lib: Some(lib), kernels })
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
        Ok(Call { k, uniforms: vec![None; n], inputs: vec![None; n] })
    }
}

/// One call of a kernel: set every uniform and input, then [`Call::run`].
pub struct Call<'a> {
    k: &'a mut Kernel,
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

    /// Starts output `name` with room for `n` elements (avoids reruns when the size is known).
    pub fn capacity(self, name: &str, n: usize) -> Result<Self, String> {
        let i = self.slot(name, KernelParamKind::Out)?;
        let s = &mut self.k.slots[i];
        if n > s.cap {
            s.cap = n;
            s.buf = vec![0u64; (n * s.stride).div_ceil(8)];
        }
        Ok(self)
    }

    /// Runs the kernel, growing short outputs and rerunning until everything fit.
    pub fn run(self) -> Result<Outputs<'a>, String> {
        let k = self.k;
        let name = k.decl.name.clone();
        for (i, s) in k.slots.iter().enumerate() {
            match s.kind {
                KernelParamKind::Uniform if self.uniforms[i].is_none() => return Err(format!("kernel {name}: uniform {} not set", s.name)),
                KernelParamKind::In if self.inputs[i].is_none() => return Err(format!("kernel {name}: input {} not set", s.name)),
                _ => {}
            }
        }
        let max_stride = k.slots.iter().map(|s| s.stride).max().unwrap_or(0);
        let zero = vec![0u64; max_stride.div_ceil(8).max(1)];
        let mut block = vec![0u64; k.size.div_ceil(8).max(1)];
        let mut status = [0u32; 1];
        for s in &mut k.slots {
            if s.kind == KernelParamKind::Out && s.cap == 0 {
                s.cap = 64;
                s.buf = vec![0u64; (64 * s.stride).div_ceil(8)];
            }
        }
        for _round in 0..40 {
            let base = block.as_mut_ptr() as *mut u8;
            let put = |off: usize, b: &[u8]| unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), base.add(off), b.len()) };
            for (i, s) in k.slots.iter_mut().enumerate() {
                match s.kind {
                    KernelParamKind::Uniform => put(s.offs[0], self.uniforms[i].as_ref().unwrap()),
                    KernelParamKind::In => {
                        let (p, n) = self.inputs[i].unwrap();
                        // an empty input reads one zeroed element
                        let (p, cnt) = if n == 0 { (zero.as_ptr() as *const u8, 1usize) } else { (p, n) };
                        put(s.offs[0], &(p as u64).to_ne_bytes());
                        put(s.offs[0] + 8, &(cnt as u64).to_ne_bytes());
                        put(s.offs[1], &(n as u32).to_ne_bytes());
                    }
                    KernelParamKind::Out => {
                        s.state = [0; 2];
                        put(s.offs[0], &(s.buf.as_mut_ptr() as u64).to_ne_bytes());
                        put(s.offs[0] + 8, &(s.cap as u64).to_ne_bytes());
                        put(s.offs[1], &(s.state.as_mut_ptr() as u64).to_ne_bytes());
                        put(s.offs[1] + 8, &2u64.to_ne_bytes());
                        put(s.offs[2], &(s.cap as u32).to_ne_bytes());
                    }
                }
            }
            put(k.status_off, &(status.as_mut_ptr() as u64).to_ne_bytes());
            put(k.status_off + 8, &1u64.to_ne_bytes());
            let mut v = VaryingInput::ONE;
            unsafe { (k.f)(&mut v, block.as_mut_ptr() as *mut _, std::ptr::null_mut()) };
            let mut grew = false;
            for s in &mut k.slots {
                if s.kind != KernelParamKind::Out {
                    continue;
                }
                let need = s.state[0].max(s.state[1]) as usize;
                if need > s.cap {
                    let cap = need.next_power_of_two();
                    let mut buf = vec![0u64; (cap * s.stride).div_ceil(8)];
                    buf[..s.buf.len()].copy_from_slice(&s.buf);
                    s.buf = buf;
                    s.cap = cap;
                    grew = true;
                }
            }
            if !grew {
                if status[0] != 0 {
                    return Err(format!("kernel {name} failed: error {}", status[0]));
                }
                return Ok(Outputs { k });
            }
        }
        Err(format!("kernel {name}: outputs kept growing (40 reruns)"))
    }
}

/// The outputs of a finished call (valid until the kernel is called again).
pub struct Outputs<'a> {
    k: &'a Kernel,
}

impl Outputs<'_> {
    fn slot(&self, name: &str) -> Result<&Slot, String> {
        self.k
            .slots
            .iter()
            .find(|s| s.name == name && s.kind == KernelParamKind::Out)
            .ok_or_else(|| format!("kernel {}: no output {name}", self.k.decl.name))
    }
    /// Elements in output `name`.
    pub fn len(&self, name: &str) -> Result<usize, String> {
        Ok(self.slot(name)?.state[0] as usize)
    }
    /// Output `name` as raw bytes (`len * stride`).
    pub fn bytes(&self, name: &str) -> Result<&[u8], String> {
        let s = self.slot(name)?;
        let n = (s.state[0] as usize).min(s.cap) * s.stride;
        Ok(unsafe { std::slice::from_raw_parts(s.buf.as_ptr() as *const u8, n) })
    }
    /// Output `name` borrowed as elements of `T` (must have the element's C layout and at most
    /// 8-byte alignment), without copying.
    pub fn slice<T: Copy>(&self, name: &str) -> Result<&[T], String> {
        let s = self.slot(name)?;
        if size_of::<T>() != s.stride || align_of::<T>() > 8 {
            return Err(format!(
                "kernel {}: output {name} has {}-byte elements, the Rust type {}",
                self.k.decl.name,
                s.stride,
                size_of::<T>()
            ));
        }
        let n = (s.state[0] as usize).min(s.cap);
        Ok(unsafe { std::slice::from_raw_parts(s.buf.as_ptr() as *const T, n) })
    }
    /// Output `name` as elements of `T` (must have the element's C layout).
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
        let n = (s.state[0] as usize).min(s.cap);
        let mut v = Vec::with_capacity(n);
        unsafe {
            std::ptr::copy_nonoverlapping(s.buf.as_ptr() as *const T, v.as_mut_ptr(), n);
            v.set_len(n);
        }
        Ok(v)
    }
    /// The element stride of output `name`.
    pub fn stride(&self, name: &str) -> Result<usize, String> {
        Ok(self.slot(name)?.stride)
    }
}
