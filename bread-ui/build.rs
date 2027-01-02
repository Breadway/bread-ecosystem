fn main() {
    println!(
        "cargo:ui_path={}",
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("ui")
            .display()
    );
    println!("cargo:rerun-if-changed=ui");
}
