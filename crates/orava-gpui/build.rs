#[cfg(windows)]
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut res = tauri_winres::WindowsResource::new();
    res.set_icon("assets/icon.ico")
        .set("ProductName", "Orava")
        .set("FileDescription", "Orava")
        .set("InternalName", "Orava")
        .set("OriginalFilename", "Orava.exe");
    if let Err(err) = res.compile() {
        panic!("failed to compile Windows icon resource: {err}");
    }
}

#[cfg(not(windows))]
fn main() {}
