//! Generates the band-limited step kernel at build time so no trigonometry runs at runtime.
//! The output lives in Cargo's `OUT_DIR` (under the workspace's `_local/target`), not in git.

use std::{
    env,
    f64::consts::{PI, TAU},
    fmt::Write as _,
    fs,
    path::PathBuf,
};

const KERNEL_TAPS: usize = 32;
const KERNEL_PHASES: usize = 64;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let mut source = String::from("[\n");
    for phase in 0..KERNEL_PHASES {
        let fraction = phase as f64 / KERNEL_PHASES as f64;
        let mut taps: [f64; KERNEL_TAPS] = std::array::from_fn(|tap| {
            let window_position = tap as f64 / (KERNEL_TAPS - 1) as f64;
            let window = 0.42 - 0.5 * (TAU * window_position).cos()
                + 0.08 * (2.0 * TAU * window_position).cos();
            let x = tap as f64 - 15.5 - fraction;
            let sinc = if x.abs() < 1e-14 {
                0.9
            } else {
                (0.9 * PI * x).sin() / (PI * x)
            };
            sinc * window
        });
        let sum: f64 = taps.iter().sum();
        for tap in &mut taps {
            *tap /= sum;
        }
        let sum: f64 = taps.iter().take(KERNEL_TAPS - 1).sum();
        taps[KERNEL_TAPS - 1] = 1.0 - sum;
        source.push_str("    [");
        for tap in taps {
            // `{:?}` prints the shortest literal that round-trips to the same f64.
            write!(source, "{tap:?}, ").expect("writing to a String cannot fail");
        }
        source.push_str("],\n");
    }
    source.push_str("]\n");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(out.join("step_kernel.rs"), source).expect("write generated step kernel");
}
