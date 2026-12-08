use std::path::PathBuf;

fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let src_ico = PathBuf::from("icons").join("icon.ico");
    let dst_ico = out_dir.join("relay-icon.ico");
    if src_ico.is_file() {
        let _ = std::fs::copy(&src_ico, &dst_ico);
    }

    let win_attrs = tauri_build::WindowsAttributes::new().window_icon_path(&dst_ico);
    let attrs = tauri_build::Attributes::new().windows_attributes(win_attrs);
    tauri_build::try_build(attrs).expect("tauri_build failed");
}
