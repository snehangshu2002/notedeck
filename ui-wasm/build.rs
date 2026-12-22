//! Debug builds of the UI need more than the default 1 MiB of WebAssembly stack: mounting the
//! app nests unoptimized frames that each copy large view types. Overflowing it shows up as
//! "Out of bounds memory access" and a blank window.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo:rustc-link-arg-bins=-zstack-size=4194304");
    }
}
