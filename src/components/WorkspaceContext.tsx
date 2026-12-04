import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";

type Scope = "workspace" | "directory" | "gitChanges";
type Density = "full" | "outline";

type Bundle = {
  markdown: string;
  summary: string;
  fileCount: number;
  charCount: number;
  estimatedTokens: number;
  skippedFiles: number;
  truncated: boolean;
  details: {
    ignoredDirectories: string[];
    ignoredFiles: number;
    sensitiveFiles: number;
    sensitiveDirectories: number;
    oversizedFiles: number;
    nonTextFiles: number;
    unavailableFiles: number;
    unavailableDirectories: number;
    shortenedOutlines: number;
    scanLimit: boolean;
    fileLimit: boolean;
    tokenLimit: boolean;
  };
};

function exportNotes(details: Bundle["details"]): string[] {
  return [
    details.ignoredDirectories.length > 0 && `已跳过的目录类型：${details.ignoredDirectories.join("、")}`,
    details.ignoredFiles > 0 && `忽略目录中的改动文件：${details.ignoredFiles}`,
    details.sensitiveFiles > 0 && `已过滤敏感文件：${details.sensitiveFiles}`,
    details.sensitiveDirectories > 0 && `已过滤敏感目录：${details.sensitiveDirectories}`,
    details.oversizedFiles > 0 && `超过单文件大小上限：${details.oversizedFiles}`,
    details.nonTextFiles > 0 && `二进制或非 UTF-8 文本：${details.nonTextFiles}`,
    details.unavailableFiles > 0 && `无法读取的文件：${details.unavailableFiles}`,
    details.unavailableDirectories > 0 && `无法扫描的目录：${details.unavailableDirectories}`,
    details.shortenedOutlines > 0 && `符号大纲有省略的文件：${details.shortenedOutlines}`,
    details.scanLimit && "已达到目录扫描上限",
    details.fileLimit && "已达到导出文件数上限",
    details.tokenLimit && "已达到上下文 Token 预算",
  ].filter((note): note is string => typeof note === "string");
}

export function WorkspaceContext({
  folder,
  onClose,
}: {
  folder: string;
  onClose?: () => void;
}) {
  const [scope, setScope] = useState<Scope>("workspace");
  const [density, setDensity] = useState<Density>("full");
  const [subdirectory, setSubdirectory] = useState("");
  const [bundle, setBundle] = useState<Bundle | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ text: string; error: boolean } | null>(null);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setNotice(null);
    try {
      await action();
    } catch (error) {
      setNotice({ text: String(error), error: true });
    } finally {
      setBusy(false);
    }
  }

  async function copy(text: string, label: string) {
    await navigator.clipboard.writeText(text);
    setNotice({ text: label, error: false });
  }

  return (
    <section className="wb-context" aria-label="打包上下文">
      <div className="wb-folder-row">
        <label className="field">
          <span>打包范围</span>
          <select value={scope} disabled={busy} onChange={(event) => {
            setScope(event.target.value as Scope);
            setBundle(null);
          }}>
            <option value="workspace">整个工作目录</option>
            <option value="directory">指定子目录</option>
            <option value="gitChanges">Git 未提交改动</option>
          </select>
        </label>
        {scope === "directory" && (
          <label className="field">
            <span>相对子目录</span>
            <input value={subdirectory} placeholder="例如 src/components" disabled={busy} onChange={(event) => {
              setSubdirectory(event.target.value);
              setBundle(null);
            }} />
          </label>
        )}
        <label className="field">
          <span>输出密度</span>
          <select value={density} disabled={busy} onChange={(event) => {
            setDensity(event.target.value as Density);
            setBundle(null);
          }}>
            <option value="full">完整代码（带行号）</option>
            <option value="outline">目录树和符号大纲</option>
          </select>
        </label>
      </div>
      <div className="wb-folder-row">
        <button type="button" className="primary wb-btn-sm" disabled={busy || (scope === "directory" && !subdirectory.trim())}
          onClick={() => void run(async () => {
            setBundle(null);
            setBundle(await invoke<Bundle>("gemini_web_context_bundle", {
              folder, options: { scope, density, subdirectory },
            }));
          })}>
          {busy ? "处理中…" : "生成上下文"}
        </button>
        <button type="button" className="secondary wb-btn-sm" disabled={busy} onClick={() => void run(async () => {
          const summary = bundle?.summary ?? await invoke<string>("gemini_web_context_summary", { folder });
          await copy(summary, "已复制工作区速览，可粘贴到 System Instructions");
        })}>
          复制工作区速览
        </button>
        {onClose && <button type="button" className="secondary wb-btn-sm" onClick={onClose}>关闭</button>}
      </div>
      {bundle && (
        <div className="wb-context-result">
          <p className="wb-detail">
            {bundle.fileCount.toLocaleString()} 个文件 · {bundle.charCount.toLocaleString()} 字符 · 约 {bundle.estimatedTokens.toLocaleString()} Tokens
            {bundle.skippedFiles > 0 && <> · {bundle.skippedFiles.toLocaleString()} 个文件已跳过</>}
          </p>
          {bundle.fileCount === 0 && <p className="wb-detail">此范围内没有可导出的文本文件。</p>}
          {bundle.truncated && <p className="wb-detail" role="status">部分内容未导出，可缩小范围或切换到大纲模式。</p>}
          {exportNotes(bundle.details).map((note) => <p className="wb-detail" key={note}>{note}</p>)}
          <div className="wb-folder-row">
            <button type="button" className="secondary wb-btn-sm" disabled={busy || bundle.fileCount === 0}
              onClick={() => void run(() => copy(bundle.markdown, "已复制 Markdown 上下文"))}>复制 Markdown</button>
            <button type="button" className="secondary wb-btn-sm" disabled={busy || bundle.fileCount === 0}
              onClick={() => void run(async () => {
                if (await invoke<boolean>("gemini_web_context_save", { markdown: bundle.markdown })) {
                  setNotice({ text: "已保存 Markdown", error: false });
                }
              })}>另存为 .md</button>
          </div>
        </div>
      )}
      {notice && <p className="wb-detail" role={notice.error ? "alert" : "status"}>{notice.text}</p>}
    </section>
  );
}
