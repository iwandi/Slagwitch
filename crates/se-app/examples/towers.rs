//! The towers example (spec 14 K3): a project of config and Slang jobs under `examples/towers`, run by
//! the app shell. `cargo run -p se-app --release --example towers -- --help` lists the options.
fn main() {
    se_app::main_in(env!("CARGO_MANIFEST_DIR"), "examples/towers");
}
