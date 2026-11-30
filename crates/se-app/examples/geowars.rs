//! The geowars example (spec 14 K3): a project of config and Slang jobs under `examples/geowars`, run by
//! the app shell. `cargo run -p se-app --release --example geowars -- --help` lists the options.
fn main() {
    se_app::main_in(env!("CARGO_MANIFEST_DIR"), "examples/geowars");
}
