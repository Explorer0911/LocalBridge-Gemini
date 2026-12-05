fn main() {
    println!("cargo:rerun-if-changed=../assets/icons/webridge.ico");
    println!("cargo:rerun-if-changed=../assets/icons/webridge-tray.ico");
    tauri_build::build();
}
