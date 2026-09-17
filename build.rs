//! Compiles `packaging/dcs_markup_helper.c` into a small standalone helper
//! binary the main program shells out to for DCSCopyDefinitionMarkup
//! (calling it in-process from Rust crashes reliably - see
//! `dcs::lookup_markup`'s own doc comment). `-O0` is not incidental: the
//! crash workaround this helper relies on was only confirmed reliable
//! unoptimized (see the C file's own comment).
//!
//! For a plain `cargo build`/`cargo run`, the compiled copy this leaves in
//! `OUT_DIR` (baked into the binary as `DCS_MARKUP_HELPER_PATH`) is what
//! gets used. `packaging/build_app.sh` compiles its own copy straight into
//! the .app bundle for the installed app, which `dcs::lookup_markup`
//! prefers when present (see that function).

use std::path::Path;

fn main() {
    let source = "packaging/dcs_markup_helper.c";
    println!("cargo:rerun-if-changed={source}");

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR not set");
    let dest = Path::new(&out_dir).join("dcs-markup-helper");

    let status = std::process::Command::new("clang")
        .args(["-O0", "-framework", "CoreFoundation", source, "-o"])
        .arg(&dest)
        .status()
        .expect("failed to run clang - is Xcode Command Line Tools installed?");
    assert!(status.success(), "clang failed to compile {source}");

    println!("cargo:rustc-env=DCS_MARKUP_HELPER_PATH={}", dest.display());
}
