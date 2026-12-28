//! Declares the `loom` cfg so the model checks of `gen_queue` compile without an unexpected-cfg warning.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(loom)");
}
