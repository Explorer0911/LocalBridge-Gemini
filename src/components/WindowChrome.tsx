import { getCurrentWindow } from "@tauri-apps/api/window";
import type { MouseEvent, PropsWithChildren } from "react";
import { APP_NAME } from "../appModel";

export function WindowChrome({ children }: PropsWithChildren) {
  const startDrag = (event: MouseEvent<HTMLElement>) => {
    if (event.button !== 0) return;
    void getCurrentWindow().startDragging();
  };

  const stopDrag = (event: MouseEvent<HTMLButtonElement>) => {
    event.stopPropagation();
  };

  return (
    <div className="window-chrome">
      <header className="window-titlebar" onMouseDown={startDrag}>
        <span
          className="window-title"
          style={{ display: "inline-flex", alignItems: "center", gap: 6 }}
        >
          <svg
            width="15"
            height="15"
            viewBox="0 0 24 24"
            aria-hidden="true"
            style={{ flexShrink: 0 }}
          >
            <defs>
              <linearGradient id="gwb-gemini-grad" x1="0%" y1="100%" x2="100%" y2="0%">
                <stop offset="0%" stopColor="#1A73E8" />
                <stop offset="50%" stopColor="#7C6BF5" />
                <stop offset="100%" stopColor="#42D3FF" />
              </linearGradient>
            </defs>
            <path
              fill="url(#gwb-gemini-grad)"
              d="M12 1.5C12.9 7.1 16.9 11.1 22.5 12C16.9 12.9 12.9 16.9 12 22.5C11.1 16.9 7.1 12.9 1.5 12C7.1 11.1 11.1 7.1 12 1.5Z"
            />
          </svg>
          {APP_NAME}
        </span>
        <div className="window-controls" aria-label="窗口控制">
          <button
            type="button"
            className="window-control"
            aria-label="最小化"
            onMouseDown={stopDrag}
            onClick={() => void getCurrentWindow().minimize()}
          >
            <span aria-hidden="true">−</span>
          </button>
          <button
            type="button"
            className="window-control window-close"
            aria-label="关闭"
            onMouseDown={stopDrag}
            onClick={() => void getCurrentWindow().close()}
          >
            <span aria-hidden="true">×</span>
          </button>
        </div>
      </header>
      <div className="window-content">{children}</div>
    </div>
  );
}