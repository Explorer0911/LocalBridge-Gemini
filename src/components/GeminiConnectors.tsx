import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";

export function GeminiConnectors() {
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  async function manage(client: string, action: string) {
    setBusy(true);
    try {
      const result = await invoke<string>("gemini_connector", { client, action });
      setMessage(result || (action === "disconnect" ? "已撤销配对并移除配置" : "客户端配置已保存"));
    } catch (error) {
      setMessage(String(error));
    } finally {
      setBusy(false);
    }
  }
  return <section className="settings-section"><h3>Gemini 本地工具</h3>
    <div className="field">
      <span>Antigravity</span>
      <div className="inline-actions">
        {([["connect", "配对"], ["status", "检查工具"], ["disconnect", "撤销"]] as const).map(([action, label]) =>
          <button className="secondary" disabled={busy} key={action} onClick={() => void manage("antigravity", action)}>{label}</button>)}
      </div></div>
    <output style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{message}</output>
  </section>;
}
