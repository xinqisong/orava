// Windows 正式版隐藏控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(err) = orava_lib::run() {
        eprintln!("Orava failed to start: {err:#}");
        std::process::exit(1);
    }
}
