// The probe that found §8.0.54's two SMP defects: a rayon pool built and torn
// down in a loop, which is exactly what `rustup-init` does once (its
// `install.rs` builds the pool for `remove_dir_all`'s parallel deletion).
//
// On a four-core MPOS boot it died inside `crossbeam_epoch`'s collector — a
// worker read a thread-local `HANDLE` slot whose value pointed into another
// worker's stack guard page — and, after the placement door was fixed, with
// `error 6` on a page two workers faulted at once. On one core it passed, and
// on a current Linux host it passes with any core count.
//
// Build and run inside the guest (or the one-test harness):
//
//   cargo new --bin rayon_pool && cd rayon_pool
//   # Cargo.toml: rayon = "=1.10.0"; [workspace] to keep it out of any tree
//   cargo build --release --target x86_64-unknown-linux-musl
//   ./rayon_pool
//
// The loop is deliberate: each round creates eight threads and tears them
// down, so the stacks and their TLS blocks are mapped, unmapped and placed
// again many times — the window both defects need.

fn main() {
    for round in 0..200 {
        if round % 50 == 0 {
            println!("round {round}");
        }
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .build()
            .expect("pool");
        pool.install(|| {
            use rayon::prelude::*;
            (0..64u64).into_par_iter().sum::<u64>()
        });
    }
    println!("ok");
}
