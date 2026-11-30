//! Static solve (spec 03 §4.1): phases in order; inside a phase, `[After]` edges plus ordering
//! of conflicting jobs; levels of jobs that may run concurrently; a sync point after each phase.
//!
//! Conflict: two jobs in one phase touch the same column (or component, with
//! `write_granularity: Component`) and at least one writes. A conflict without a path between
//! the two jobs is an **ambiguity**: an error by default, or ordered by declaration.
use crate::{Executor, JobId};
use se_slang::Access;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ambiguity {
    Error,
    Warn,
    DeclarationOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteGranularity {
    Field,
    Component,
}

#[derive(Debug, Clone)]
pub struct SolveOptions {
    /// Phase order. Empty: phases in the order jobs first use them.
    pub phases: Vec<String>,
    /// Repeated phases (substeps, spec 08 §4.1): (phase, iterations per frame).
    pub repeat: Vec<(String, u32)>,
    pub ambiguity: Ambiguity,
    pub write_granularity: WriteGranularity,
    /// Project clocks (spec 09 §3): (name, parent), parents first, besides the built-in ones.
    pub clocks: Vec<(String, String)>,
    /// (phase, clock): the phase's jobs see that clock's time step; unlisted phases run on `game`.
    pub phase_clocks: Vec<(String, String)>,
}

impl Default for SolveOptions {
    fn default() -> Self {
        SolveOptions {
            phases: Vec::new(),
            repeat: Vec::new(),
            ambiguity: Ambiguity::Error,
            write_granularity: WriteGranularity::Field,
            clocks: Vec::new(),
            phase_clocks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhasePlan {
    pub name: String,
    /// Levels in order; jobs within a level have no edge between them and may run together.
    pub levels: Vec<Vec<JobId>>,
    /// The levels run this many times per frame; the sync point follows the last iteration.
    pub repeat: u32,
    /// Clock id (spec 09 §3): the phase runs only when it advanced, its jobs see its time step.
    pub clock: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// A sync point (structural commands) follows every phase.
    pub phases: Vec<PhasePlan>,
    /// Jobs of phase `sync` (spec 14 P3): run inside sync points by the runtime, on the commands
    /// it posts there (relation policies), never in a phase.
    pub sync: Vec<JobId>,
    /// Jobs of phase `spatial` (spec 14 S4): the spatial domains' cell jobs, run by the runtime
    /// right before an index build that needs fresh cells.
    pub spatial: Vec<JobId>,
}

/// The phase name of jobs the runtime runs inside sync points (spec 14 P3).
pub const SYNC_PHASE: &str = "sync";
/// The phase name of the spatial domains' cell jobs (spec 14 S4).
pub const SPATIAL_PHASE: &str = "spatial";

impl Plan {
    /// Human-readable plan dump (spec 03 §8).
    pub fn dump(&self, ex: &Executor) -> String {
        let mut s = String::new();
        for p in &self.phases {
            let clock = if p.clock == crate::CLOCK_GAME { String::new() } else { format!(" [clock {}]", p.clock) };
            if p.repeat > 1 {
                s.push_str(&format!("phase {} (x{}){clock}\n", p.name, p.repeat));
            } else {
                s.push_str(&format!("phase {}{clock}\n", p.name));
            }
            for (i, l) in p.levels.iter().enumerate() {
                let names: Vec<&str> = l.iter().map(|j| ex.job(*j).name()).collect();
                s.push_str(&format!("  level {i}: {}\n", names.join(", ")));
            }
            s.push_str("  -- sync point --\n");
        }
        s
    }
}

pub struct Solved {
    pub plan: Plan,
    pub warnings: Vec<String>,
}

/// Keys a job touches: (component, field or u16::MAX for component granularity, access, label).
/// A `Lookup<C>` parameter reads every field of C (any instance, by handle).
fn keys(ex: &Executor, j: usize, g: WriteGranularity) -> Vec<(u32, u16, Access, String)> {
    let job = ex.job(JobId(j));
    let comp_g = g == WriteGranularity::Component;
    let mut v: Vec<_> = job
        .columns
        .iter()
        .zip(&job.decl.columns)
        .map(|(c, d)| {
            let label = if comp_g { d.component().to_string() } else { d.path.clone() };
            (c.comp, if comp_g { u16::MAX } else { c.field }, c.access, label)
        })
        .collect();
    let lookup_names = job.decl.lookups();
    for (l, (_, name)) in job.lookups.iter().zip(&lookup_names) {
        let label = format!("Lookup<{name}>");
        if comp_g {
            v.push((l.comp, u16::MAX, Access::Read, label));
        } else {
            v.extend((0..l.field_count).map(|f| (l.comp, f, Access::Read, label.clone())));
        }
    }
    // RWLookup<C> (spec 08 §4.2) reads and writes every field of C, on any instance
    for (l, (_, name)) in job.rw_lookups.iter().zip(job.decl.rw_lookups()) {
        let label = format!("RWLookup<{name}>");
        if comp_g {
            v.push((l.comp, u16::MAX, Access::ReadWrite, label));
        } else {
            v.extend((0..l.field_count).map(|f| (l.comp, f, Access::ReadWrite, label.clone())));
        }
    }
    // a detector reads what it watches: it must be ordered against the writers (M4d)
    for &(comp, field) in &job.changed {
        v.push((comp, if comp_g { u16::MAX } else { field }, Access::Read, "[Changed]".to_string()));
    }
    v
}

/// True if no instance can match both jobs: one requires a component the other excludes
/// (`[With]` / `[Without]`, e.g. resolvers for bodies and for everything else, spec 09 §4.3).
fn disjoint(ex: &Executor, a: usize, b: usize) -> bool {
    let (ja, jb) = (ex.job(JobId(a)), ex.job(JobId(b)));
    ja.required().any(|c| jb.without.contains(&c)) || jb.required().any(|c| ja.without.contains(&c))
}

/// First conflicting key between two jobs, as "Component.field" (or "Lookup<C>") text. Jobs over
/// disjoint instances never conflict on their own columns, only through Lookup, RWLookup and
/// `[Changed]` (which reach or watch other instances' pages).
fn conflict(ex: &Executor, a: usize, b: usize, g: WriteGranularity) -> Option<(String, bool, bool)> {
    let (ka, kb) = (keys(ex, a, g), keys(ex, b, g));
    let indirect = |l: &str| l.starts_with("Lookup<") || l.starts_with("RWLookup<") || l == "[Changed]";
    let apart = disjoint(ex, a, b);
    for (c, f, xa, la) in &ka {
        for (c2, f2, xb, lb) in &kb {
            if apart && !indirect(la) && !indirect(lb) {
                continue;
            }
            if c == c2 && f == f2 && (*xa != Access::Read || *xb != Access::Read) {
                // a write always involves a column; name it, and the Lookup that reads it

                let label = match (indirect(la), indirect(lb)) {
                    (true, _) => format!("{lb} via {la}"),
                    (_, true) => format!("{la} via {lb}"),
                    _ => la.clone(),
                };
                return Some((label, *xa != Access::Read, *xb != Access::Read));
            }
        }
    }
    None
}

fn closure(n: usize, edges: &[(usize, usize)]) -> Vec<Vec<bool>> {
    let mut reach = vec![vec![false; n]; n];
    for &(a, b) in edges {
        reach[a][b] = true;
    }
    for k in 0..n {
        for i in 0..n {
            if reach[i][k] {
                for j in 0..n {
                    if reach[k][j] {
                        reach[i][j] = true;
                    }
                }
            }
        }
    }
    reach
}

pub fn solve(ex: &Executor, opts: &SolveOptions) -> Result<Solved, Vec<String>> {
    let mut errs = Vec::new();
    let mut warnings = Vec::new();
    let n = ex.job_count();
    let job = |i: usize| ex.job(JobId(i));

    // phase order
    let mut phases = opts.phases.clone();
    // engine phases outside the pipeline: run by the runtime itself
    let is_sync = |i: usize| job(i).decl.phase == SYNC_PHASE || job(i).decl.phase == SPATIAL_PHASE;
    if phases.is_empty() {
        for i in 0..n {
            if !is_sync(i) && !phases.contains(&job(i).decl.phase) {
                phases.push(job(i).decl.phase.clone());
            }
        }
    }
    let phase_of = |i: usize| phases.iter().position(|p| *p == job(i).decl.phase);
    for i in 0..n {
        if phase_of(i).is_none() && !is_sync(i) {
            errs.push(format!(
                "job {}: phase \"{}\" is not in the pipeline (phases: {})",
                job(i).name(),
                job(i).decl.phase,
                phases.join(", ")
            ));
        }
    }
    // Commands (M4c) become visible at the sync point after the phase that buffers them: every
    // producer of a Commands<E> consumer's command type must run in an earlier phase than the consumer.
    for i in 0..n {
        let Some(ib) = &job(i).queue else { continue };
        if is_sync(i) {
            continue; // its commands come from the runtime
        }
        let (Some(pc), ename) = (phase_of(i), ex.command_name(ib.command)) else { continue };
        let producers: Vec<usize> = (0..n).filter(|&p| job(p).buffers.iter().any(|e| e.command == ib.command)).collect();
        if producers.is_empty() {
            errs.push(format!("job {}: Commands<{ename}> but no job buffers {ename}", job(i).name()));
        }
        for p in producers {
            if phase_of(p).is_some_and(|pp| pp >= pc) {
                errs.push(format!(
                    "job {}: Commands<{ename}> in phase \"{}\" must run in a later phase than its producer {} (phase \"{}\"); commands are delivered at sync points",
                    job(i).name(),
                    job(i).decl.phase,
                    job(p).name(),
                    job(p).decl.phase
                ));
            }
        }
    }
    // [Colored] fields change only structurally (spec 08 §4.2): a job writing one would make
    // the coloring stale in the middle of a frame
    for i in 0..n {
        for &(comp, field) in &job(i).colored {
            for w in 0..n {
                if let Some(k) = job(w).columns.iter().position(|c| c.comp == comp && c.field == field && c.access.writes()) {
                    errs.push(format!(
                        "job {} writes {}, a [Colored] field of job {}; colored fields may change only through structural commands or the host",
                        job(w).name(),
                        job(w).decl.columns[k].path,
                        job(i).name()
                    ));
                }
            }
        }
    }
    // clocks (spec 09 §3): valid definitions, known phases and clocks
    let clocks = match crate::Clocks::new(&opts.clocks) {
        Ok(c) => c,
        Err(e) => {
            errs.push(e);
            crate::Clocks::default()
        }
    };
    for (ph, c) in &opts.phase_clocks {
        if !phases.contains(ph) {
            errs.push(format!("phase_clocks: unknown phase \"{ph}\""));
        }
        if clocks.id(c).is_none() {
            errs.push(format!("phase_clocks: phase \"{ph}\" names an unknown clock \"{c}\""));
        }
    }
    // repeated phases (spec 08 §4.1): known phases; no records (the next iteration would
    // overwrite them before the sync point delivers them)
    for (ph, k) in &opts.repeat {
        if !phases.contains(ph) {
            errs.push(format!("repeat: unknown phase \"{ph}\""));
        } else if *k == 0 {
            errs.push(format!("repeat: phase \"{ph}\" must run at least once"));
        }
    }
    for i in 0..n {
        let Some(pi) = phase_of(i) else { continue };
        if opts.repeat.iter().any(|(p, k)| *p == phases[pi] && *k > 1) && (!job(i).buffers.is_empty() || job(i).world.is_some()) {
            errs.push(format!(
                "job {}: phase \"{}\" repeats, so it cannot record commands (CommandBuffer / WorldCommands); record them in a phase that runs once",
                job(i).name(),
                phases[pi]
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    let mut plan = Plan::default();
    for (pi, pname) in phases.iter().enumerate() {
        let members: Vec<usize> = (0..n).filter(|&i| phase_of(i) == Some(pi)).collect();
        let local = |g: usize| members.iter().position(|&m| m == g);
        let m = members.len();
        let mut edges: Vec<(usize, usize)> = Vec::new();
        for (li, &g) in members.iter().enumerate() {
            for a in &job(g).decl.after {
                match (0..n).find(|&x| job(x).name() == a) {
                    None => errs.push(format!("job {}: [After(\"{a}\")] names an unknown job", job(g).name())),
                    Some(t) => match phase_of(t).unwrap().cmp(&pi) {
                        std::cmp::Ordering::Less => {} // earlier phase: already ordered
                        std::cmp::Ordering::Greater => {
                            errs.push(format!("job {}: [After(\"{a}\")] but {a} runs in a later phase", job(g).name()))
                        }
                        std::cmp::Ordering::Equal => edges.push((local(t).unwrap(), li)),
                    },
                }
            }
        }
        // cycles (Kahn)
        let mut indeg = vec![0usize; m];
        for &(_, b) in &edges {
            indeg[b] += 1;
        }
        let mut queue: Vec<usize> = (0..m).filter(|&i| indeg[i] == 0).collect();
        let mut seen = 0;
        while let Some(i) = queue.pop() {
            seen += 1;
            for &(a, b) in &edges {
                if a == i {
                    indeg[b] -= 1;
                    if indeg[b] == 0 {
                        queue.push(b);
                    }
                }
            }
        }
        if seen < m {
            let cyc: Vec<&str> = (0..m).filter(|&i| indeg[i] > 0).map(|i| job(members[i]).name()).collect();
            errs.push(format!("phase {pname}: [After] cycle among {}", cyc.join(", ")));
            continue;
        }
        // conflicts without an order
        let mut reach = closure(m, &edges);
        for a in 0..m {
            for b in a + 1..m {
                if reach[a][b] || reach[b][a] {
                    continue;
                }
                if let Some((path, wa, wb)) = conflict(ex, members[a], members[b], opts.write_granularity) {
                    let (na, nb) = (job(members[a]).name(), job(members[b]).name());
                    let who = match (wa, wb) {
                        (true, true) => "both write".to_string(),
                        (true, false) => format!("{na} writes"),
                        _ => format!("{nb} writes"),
                    };
                    let msg = format!(
                        "phase {pname}: jobs {na} and {nb} conflict on {path} ({who}) without an order; add [After(\"{na}\")] to {nb} or the reverse"
                    );
                    match opts.ambiguity {
                        Ambiguity::Error => {
                            errs.push(msg);
                            continue;
                        }
                        Ambiguity::Warn => warnings.push(format!("{msg} (ordered by declaration)")),
                        Ambiguity::DeclarationOrder => {}
                    }
                    edges.push((a, b));
                    reach = closure(m, &edges);
                }
            }
        }
        // levels: longest path from a source
        let mut level = vec![0usize; m];
        let mut changed = true;
        while changed {
            changed = false;
            for &(a, b) in &edges {
                if level[b] < level[a] + 1 {
                    level[b] = level[a] + 1;
                    changed = true;
                }
            }
        }
        let depth = level.iter().copied().max().map_or(0, |x| x + 1);
        let levels = (0..depth).map(|l| (0..m).filter(|&i| level[i] == l).map(|i| JobId(members[i])).collect()).collect();
        let repeat = opts.repeat.iter().find(|(p, _)| p == pname).map_or(1, |&(_, k)| k);
        let clock = opts.phase_clocks.iter().find(|(p, _)| p == pname).and_then(|(_, c)| clocks.id(c)).unwrap_or(crate::CLOCK_GAME);
        plan.phases.push(PhasePlan { name: pname.clone(), levels, repeat, clock });
    }
    plan.sync = (0..n).filter(|&i| job(i).decl.phase == SYNC_PHASE).map(JobId).collect();
    plan.spatial = (0..n).filter(|&i| job(i).decl.phase == SPATIAL_PHASE).map(JobId).collect();
    if errs.is_empty() { Ok(Solved { plan, warnings }) } else { Err(errs) }
}
