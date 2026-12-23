// 换图标后重新生成：在 assets 里运行 rc /fo icon.res icon.rc
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rustc-link-arg-bins={}/assets/icon.res", env!("CARGO_MANIFEST_DIR"));
    // 只有检查更新时才加载网络组件，不拖慢启动
    println!("cargo:rustc-link-arg-bins=/DELAYLOAD:urlmon.dll");
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
}
