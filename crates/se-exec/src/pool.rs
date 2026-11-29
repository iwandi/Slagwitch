//! Persistent worker pool (spec 03 §5). The calling thread is worker 0. `run(f)` executes
//! `f(worker)` on every worker and returns when all are done. Idle workers spin briefly, then
//! yield, then park; `run` unparks them. No allocation per `run`.
use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle, Thread};

type Task = &'static (dyn Fn(usize) + Sync);

struct Shared {
    generation: AtomicU64,
    remaining: AtomicUsize,
    shutdown: AtomicBool,
    task: UnsafeCell<Option<Task>>,
}

// `task` is written by `run` before the generation bump (Release) and read by workers after
// observing it (Acquire); `run` does not return before every worker has finished with it.
unsafe impl Sync for Shared {}

pub struct Pool {
    shared: Arc<Shared>,
    workers: Vec<(JoinHandle<()>, Thread)>,
}

/// SMT-aware CPU index for worker `w`: one hardware thread per physical core first (Windows
/// numbers SMT siblings adjacently), then the siblings (spike S4).
pub fn cpu_for(w: usize) -> usize {
    let logical = thread::available_parallelism().map(|x| x.get()).unwrap_or(1);
    if logical < 2 || !logical.is_multiple_of(2) {
        return w % logical;
    }
    let cores = logical / 2;
    if w < cores { 2 * w } else { (2 * (w - cores) + 1) % logical }
}

/// Pins the calling thread to logical CPU `cpu` (no-op where unsupported).
pub fn pin_current_thread(cpu: usize) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> *mut std::ffi::c_void;
            fn SetThreadAffinityMask(t: *mut std::ffi::c_void, mask: usize) -> usize;
        }
        if cpu < usize::BITS as usize {
            unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) };
        }
    }
    #[cfg(not(windows))]
    let _ = cpu;
}

impl Pool {
    /// `threads` workers in total, including the calling thread. With `pin`, worker `w > 0` is
    /// pinned to `cpu_for(w)` (the caller decides about pinning worker 0).
    pub fn new(threads: usize, pin: bool) -> Pool {
        let threads = threads.max(1);
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(0),
            remaining: AtomicUsize::new(0),
            shutdown: AtomicBool::new(false),
            task: UnsafeCell::new(None),
        });
        let workers = (1..threads)
            .map(|w| {
                let sh = shared.clone();
                let h = thread::Builder::new()
                    .name(format!("se-worker-{w}"))
                    .spawn(move || {
                        if pin {
                            pin_current_thread(cpu_for(w));
                        }
                        worker_loop(&sh, w)
                    })
                    .expect("spawn worker");
                let t = h.thread().clone();
                (h, t)
            })
            .collect();
        Pool { shared, workers }
    }

    pub fn threads(&self) -> usize {
        self.workers.len() + 1
    }

    /// Runs `f(worker)` on all workers (worker 0 = caller) and waits for completion.
    pub fn run(&self, f: &(dyn Fn(usize) + Sync)) {
        if self.workers.is_empty() {
            f(0);
            return;
        }
        let sh = &*self.shared;
        // Lifetime extension: workers only use the task until `remaining` reaches 0, and we do
        // not return before that.
        let task: Task = unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), Task>(f) };
        unsafe { *sh.task.get() = Some(task) };
        sh.remaining.store(self.workers.len(), Ordering::Relaxed);
        sh.generation.fetch_add(1, Ordering::Release);
        for (_, t) in &self.workers {
            t.unpark();
        }
        f(0);
        let mut spins = 0u32;
        while sh.remaining.load(Ordering::Acquire) != 0 {
            spins += 1;
            if spins < 1 << 14 {
                std::hint::spin_loop();
            } else {
                thread::yield_now();
            }
        }
        unsafe { *sh.task.get() = None };
    }
}

fn worker_loop(sh: &Shared, w: usize) {
    let mut seen = 0u64;
    loop {
        let mut spins = 0u32;
        loop {
            let g = sh.generation.load(Ordering::Acquire);
            if g != seen {
                seen = g;
                break;
            }
            spins += 1;
            if spins < 1 << 12 {
                std::hint::spin_loop();
            } else if spins < (1 << 12) + 64 {
                thread::yield_now();
            } else {
                thread::park(); // a pending unpark makes this return immediately
            }
        }
        if sh.shutdown.load(Ordering::Acquire) {
            return;
        }
        let task = unsafe { (*sh.task.get()).expect("task published before generation") };
        task(w);
        sh.remaining.fetch_sub(1, Ordering::Release);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.generation.fetch_add(1, Ordering::Release);
        for (h, t) in self.workers.drain(..) {
            t.unpark();
            h.join().ok();
        }
    }
}
