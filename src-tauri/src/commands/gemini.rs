use std::os::windows::process::CommandExt;
use std::process::Command;

#[tauri::command]
pub async fn gemini_connector(action: String, client: String) -> Result<String, String> {
    if client != "antigravity" || !matches!(action.as_str(), "connect" | "disconnect" | "status")
    {
        return Err("未知的客户端或操作".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        if crate::privilege::current_process_is_elevated().unwrap_or(true) {
            return Err("请在普通用户模式下管理 Gemini 配对".to_owned());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let root = exe.parent().ok_or("找不到安装目录")?;
        let output = Command::new(root.join("runtime/python/python.exe"))
            .args(["-I", "-B"])
            .arg(root.join("gemini/connector.py"))
            .args([action, client])
            .creation_flags(0x08000000)
            .output()
            .map_err(|e| e.to_string())?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }).await.map_err(|e| e.to_string())?
}
