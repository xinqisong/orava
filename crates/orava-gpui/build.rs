#[cfg(windows)]
fn main() {
    println!("cargo:rerun-if-changed=../../app/src-tauri/icons/icon.ico");
    let mut res = tauri_winres::WindowsResource::new();
    res.set_icon("../../app/src-tauri/icons/icon.ico")
        .set("ProductName", "Orava")
        .set("FileDescription", "Orava")
        .set("InternalName", "orava-gpui")
        .set("OriginalFilename", "orava-gpui.exe");
    if let Err(err) = res.compile() {
        panic!("failed to compile Windows icon resource: {err}");
    }
}

#[cfg(not(windows))]
fn main() {}
