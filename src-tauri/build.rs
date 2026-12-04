fn main() {
    println!("cargo:rerun-if-changed=../assets/icons/gemini-web-bridge.ico");
    println!("cargo:rerun-if-changed=../assets/icons/gemini-web-bridge-tray.ico");
    tauri_build::build();
}
