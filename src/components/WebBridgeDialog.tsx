import { type ReactNode, useLayoutEffect, useRef } from "react";

export type WebBridgeNotice = { text: string; isError: boolean } | null;

type Props = {
  title: string;
  titleId: string;
  variant?: "sheet" | "dialog";
  closeLabel?: string;
  notice: WebBridgeNotice;
  onClose: () => void;
  children: ReactNode;
};

export function WebBridgeDialog({
  title, titleId, variant = "sheet", closeLabel = "完成", notice, onClose, children,
}: Props) {
  const ref = useRef<HTMLDialogElement>(null);

  useLayoutEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    const trigger = document.activeElement;
    dialog.showModal();
    return () => {
      dialog.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus();
    };
  }, []);

  return (
    <dialog
      ref={ref}
      className={variant === "dialog" ? "dialog wb-modal" : "sheet wb-modal wb-settings-sheet"}
      aria-labelledby={titleId}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      onClick={(event) => {
        if (event.target !== event.currentTarget) return;
        const box = event.currentTarget.getBoundingClientRect();
        if (event.clientX < box.left || event.clientX > box.right ||
            event.clientY < box.top || event.clientY > box.bottom) onClose();
      }}
    >
      <header className="wb-sheet-head">
        <h2 id={titleId}>{title}</h2>
        <button type="button" className="secondary wb-btn-sm" onClick={onClose}>{closeLabel}</button>
      </header>
      {notice && (
        <p className={notice.isError ? "wb-modal-notice error" : "wb-modal-notice"}
          role={notice.isError ? "alert" : "status"}>
          {notice.text}
        </p>
      )}
      {children}
    </dialog>
  );
}
