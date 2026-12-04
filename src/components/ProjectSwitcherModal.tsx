import { WebBridgeDialog, type WebBridgeNotice } from "./WebBridgeDialog";

import type { BridgeChannel } from "./webBridgeTypes";

type Props = {
  channel: BridgeChannel;
  currentFolder: string;
  savedFolders: string[];
  rememberFolders: boolean;
  busy: boolean;
  onSelectFolder: (path: string) => void;
  onRemoveFolder: (path: string) => void;
  onSaveFolder: (path: string) => void;
  onToggleRemember: (enabled: boolean) => void;
  onChooseOtherFolder: () => void;
  notice: WebBridgeNotice;
  onClose: () => void;
};

export function ProjectSwitcherModal({
  channel,
  currentFolder,
  savedFolders,
  rememberFolders,
  busy,
  onSelectFolder,
  onRemoveFolder,
  onSaveFolder,
  onToggleRemember,
  onChooseOtherFolder,
  notice,
  onClose,
}: Props) {
  const currentInSaved =
    Boolean(currentFolder) &&
    savedFolders.some((item) => item.toLowerCase() === currentFolder.toLowerCase());

  return (
    <WebBridgeDialog title={channel === "web" ? "切换 Web 工作目录" : "切换 AI Studio 工作目录"} titleId="wb-projects-title" variant="dialog" notice={notice} onClose={onClose}>
        {currentFolder && !currentInSaved && (
          <div className="project-list" style={{ marginTop: 0, marginBottom: 8 }}>
            <div className="project-item">
              <span className="project-path" title={currentFolder}>
                {currentFolder}
              </span>
              <div className="inline-actions" style={{ flexShrink: 0 }}>
                <button type="button" className="secondary wb-btn-sm" disabled>
                  当前
                </button>
                <button
                  type="button"
                  className="secondary wb-btn-sm"
                  disabled={busy}
                  onClick={() => onSaveFolder(currentFolder)}
                >
                  记住
                </button>
              </div>
            </div>
          </div>
        )}

        {savedFolders.length > 0 ? (
          <div className="project-list" style={{ marginTop: 0 }}>
            {savedFolders.map((item) => {
              const isCurrent =
                Boolean(currentFolder) &&
                item.toLowerCase() === currentFolder.toLowerCase();
              return (
                <div className="project-item" key={item}>
                  <span className="project-path" title={item}>
                    {item}
                  </span>
                  <div className="inline-actions" style={{ flexShrink: 0 }}>
                    <button
                      type="button"
                      className="secondary wb-btn-sm"
                      disabled={busy || isCurrent}
                      aria-current={isCurrent ? "true" : undefined}
                      onClick={() => onSelectFolder(item)}
                    >
                      {isCurrent ? "当前" : "切换"}
                    </button>
                    <button
                      type="button"
                      className="secondary wb-btn-sm"
                      disabled={busy}
                      aria-label={`移除记忆目录 ${item}`}
                      onClick={() => onRemoveFolder(item)}
                    >
                      移除
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        ) : !currentFolder ? (
          <p className="wb-muted" style={{ margin: "6px 0 0" }}>
            尚未选择任何工作目录，点击下方「选择其他文件夹」添加项目。
          </p>
        ) : null}

        <label className="wb-check" style={{ marginTop: 14 }}>
          <input
            type="checkbox"
            checked={rememberFolders}
            disabled={busy}
            onChange={(event) => onToggleRemember(event.target.checked)}
          />
          <span>自动记忆工作目录（切换新文件夹时自动加入列表）</span>
        </label>

        <div className="dialog-actions">
          <button
            type="button"
            className="secondary"
            disabled={busy}
            onClick={onChooseOtherFolder}
          >
            选择其他文件夹
          </button>
        </div>
    </WebBridgeDialog>
  );
}
