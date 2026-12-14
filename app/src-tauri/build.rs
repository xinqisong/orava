fn main() {
    // 图标属于编译期资源，替换后需要重新生成 Windows 的资源库和托盘位图。
    println!("cargo:rerun-if-changed=icons");
    tauri_build::build();
}
