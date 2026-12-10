// Doing the compiler's work on all cores: a map over items on a few
// threads, results in the items' order, so a build comes out the same
// byte for byte however many threads it had.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

static JOBS: AtomicUsize = AtomicUsize::new(0);

/// How many threads to use: `-j N` or CORFLI_JOBS, else every core.
pub fn jobs() -> usize {
    let j = JOBS.load(Ordering::Relaxed);
    if j > 0 {
        return j;
    }
    let n = std::env::var("CORFLI_JOBS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1));
    JOBS.store(n, Ordering::Relaxed);
    n
}

/// Sets the thread count (the -j option).
pub fn set_jobs(n: usize) {
    JOBS.store(n.max(1), Ordering::Relaxed);
}

/// f over every item, on up to jobs() threads; the results in order.
pub fn map<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let n = jobs().min(items.len());
    if n <= 1 {
        return items.into_iter().map(f).collect();
    }
    let todo: Vec<Mutex<Option<T>>> = items.into_iter().map(|t| Mutex::new(Some(t))).collect();
    let done: Vec<Mutex<Option<R>>> = (0..todo.len()).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..n {
            // the optimizer recurses deeply on big functions: a big stack
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(s, || loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= todo.len() {
                        break;
                    }
                    let t = todo[i].lock().unwrap().take().unwrap();
                    let r = f(t);
                    *done[i].lock().unwrap() = Some(r);
                })
                .expect("can't start a compiler thread");
        }
    });
    done.into_iter().map(|m| m.into_inner().unwrap().unwrap()).collect()
}
