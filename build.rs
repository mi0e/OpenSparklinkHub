// 换图标后重新生成：在 assets 里运行 rc /fo icon.res icon.rc
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rustc-link-arg-bins={}/assets/icon.res", env!("CARGO_MANIFEST_DIR"));
}
