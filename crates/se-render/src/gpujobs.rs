//! GPU jobs in the renderer (spec 12 §2–§3): the GPU-resident components' columns (one buffer,
//! a column per component, `c_stride` bytes per instance id), the jobs' compute pipelines and
//! their per-frame parameter blocks (page lists, L1 blocks, column offsets, uniforms).
use se_fabric::Fabric;
use se_slang::{GpuJob, GpuJobSet};
use std::path::Path;

/// One GPU-resident component's column: its id and words per instance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Col {
    pub comp: u32,
    pub words: u32,
}

pub(crate) struct GpuJobs {
    pub set: GpuJobSet,
    /// Job indices in run order (the project's phases, then declaration order).
    pub order: Vec<usize>,
    pub cols: Vec<Col>,
    /// Uniform words the host set, per job (`set_gpu_uniform`).
    pub uniforms: Vec<Vec<u32>>,
    /// Per job of the last written frame: block offset (words) and page count.
    pub blocks: Vec<(u32, u32)>,
}

/// Compiles the job files with the generated GPU entries into one SPIR-V module.
pub(crate) fn compile(set: &GpuJobSet, out_dir: &Path) -> Result<Vec<u32>, String> {
    let out = out_dir.join("gpu_jobs.spv");
    // the jobs' own schema module first in the include path
    let dir = out_dir.join("gpu_jobs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("schema.slang"), &set.schema).map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(se_slang::slangc_path());
    for f in &set.files {
        cmd.arg(f);
    }
    cmd.arg(&set.source);
    cmd.arg("-I").arg(&dir);
    for s in &set.search {
        cmd.arg("-I").arg(s);
    }
    cmd.args([
        "-module-name",
        "gpu_jobs",
        "-target",
        "spirv",
        "-profile",
        "spirv_1_6",
        "-fvk-use-entrypoint-name",
        "-fvk-use-scalar-layout",
        "-O2",
    ]);
    cmd.arg("-o").arg(&out);
    let o = cmd.output().map_err(|e| format!("failed to start slangc: {e}"))?;
    if !o.status.success() {
        return Err(format!("GPU jobs: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)));
    }
    let bytes = std::fs::read(&out).map_err(|e| e.to_string())?;
    ash::util::read_spv(&mut std::io::Cursor::new(bytes)).map_err(|e| e.to_string())
}

impl GpuJobs {
    pub fn new(set: &GpuJobSet, f: &Fabric, phases: &[String]) -> GpuJobs {
        let s = f.schema();
        let cols = set.resident.iter().map(|&c| Col { comp: c, words: (s.c_stride(c) as u32).div_ceil(4) }).collect();
        let rank = |j: &GpuJob| phases.iter().position(|p| *p == j.phase).unwrap_or(usize::MAX);
        let mut order: Vec<usize> = (0..set.jobs.len()).collect();
        order.sort_by_key(|&i| (rank(&set.jobs[i]), i));
        let uniforms = set.jobs.iter().map(|j| vec![0u32; j.uniforms.iter().map(|u| u.words).sum::<u32>() as usize]).collect();
        GpuJobs { set: set.clone(), order, cols, uniforms, blocks: vec![(0, 0); set.jobs.len()] }
    }

    /// Words of the column buffer for `ids` instance ids.
    pub fn col_words(&self, ids: u32) -> u64 {
        self.cols.iter().map(|c| c.words as u64 * ids as u64).sum()
    }

    /// First word of component `comp`'s column for a capacity of `ids` ids.
    pub fn col_base(&self, comp: u32, ids: u32) -> Option<u32> {
        let mut at = 0u32;
        for c in &self.cols {
            if c.comp == comp {
                return Some(at);
            }
            at += c.words * ids;
        }
        None
    }

    /// Words the parameter blocks of all jobs need this frame (an upper bound).
    pub fn block_words(&self, f: &Fabric) -> usize {
        self.set.jobs.iter().map(|j| j.header_words as usize + f.id_page_end() as usize).sum()
    }

    /// Writes every job's parameter block into `dst` (`cap` words); returns the words used.
    /// `view` is the `GpuView` uniform.
    ///
    /// # Safety
    /// `dst` must be valid for `cap` words, `cap >= block_words(f)`.
    pub unsafe fn write_blocks(&mut self, f: &Fabric, dst: *mut u32, cap: usize, ids: u32, view: [u32; 24]) -> usize {
        let lv = f.lookup_view().expect("mirrorable arena");
        let gen_l1 = f.stream_l1(se_fabric::schema::CORE_GENERATION);
        let mut at = 0usize;
        let put = |i: usize, v: u32| {
            assert!(i < cap);
            unsafe { dst.add(i).write_unaligned(v) };
        };
        for (ji, j) in self.set.jobs.iter().enumerate() {
            let base = at;
            put(base + 1, lv.block_shift);
            put(base + 2, gen_l1);
            for (k, &c) in j.comps.iter().enumerate() {
                put(base + 3 + 2 * k, f.stream_l1(c));
                put(base + 4 + 2 * k, self.col_base(c, ids).unwrap_or(u32::MAX));
            }
            for (k, &c) in j.with.iter().chain(&j.without).enumerate() {
                put(base + j.with_offset() as usize + k, f.stream_l1(c));
            }
            for (k, &c) in j.lookups.iter().enumerate() {
                put(base + j.lookup_offset() as usize + k, f.stream_l1(c));
            }
            for (k, &c) in j.assets.iter().enumerate() {
                put(base + j.asset_offset() as usize + k, f.asset_index(c));
            }
            let mut uw = 0usize;
            for u in &j.uniforms {
                for w in 0..u.words as usize {
                    let v = if u.ty == "GpuView" { view[w] } else { self.uniforms[ji][uw + w] };
                    put(base + u.offset as usize + w, v);
                }
                uw += u.words as usize;
            }
            // the pages holding the job's first component
            let pages = base + j.header_words as usize;
            let mut n = 0usize;
            for page in 0..f.id_page_end() {
                if f.page_loc(j.comps[0], page).is_some() {
                    put(pages + n, page);
                    n += 1;
                }
            }
            put(base, n as u32);
            self.blocks[ji] = (base as u32, n as u32);
            at = pages + n;
        }
        at
    }
}
