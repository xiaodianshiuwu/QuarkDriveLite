fn main() {
    // The full high-speed transfer engine is built directly into `src/engine/`
    // under AGPL-3.0-only. Keep `QDL_REQUIRE_PROPRIETARY_ENGINE` and the
    // `proprietary-engine` feature as backward-compatible no-ops so existing
    // release scripts, tests, and CI matrices continue to work cleanly.
    println!("cargo:rerun-if-env-changed=QDL_REQUIRE_PROPRIETARY_ENGINE");
    println!("cargo:rerun-if-changed=src/engine/mod.rs");

    if !std::path::Path::new("src/engine/mod.rs").is_file() {
        panic!("Missing built-in transfer engine source at `crates/quark-transfer/src/engine/mod.rs`.");
    }
}
