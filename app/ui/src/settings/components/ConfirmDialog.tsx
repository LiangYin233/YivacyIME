import { useEffect, useRef } from "react";

type ConfirmDialogProps = {
  titleId: string;
  title: string;
  description: string;
  busy: boolean;
  onCancel: () => void;
  onConfirm: () => void;
};

/** Native modality keeps background controls out of keyboard and pointer navigation. */
export function ConfirmDialog({ titleId, title, description, busy, onCancel, onConfirm }: ConfirmDialogProps) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const submitting = useRef(false);

  useEffect(() => {
    const trigger = document.activeElement;
    dialogRef.current?.showModal();
    cancelRef.current?.focus();
    return () => {
      if (trigger instanceof HTMLElement) trigger.focus();
    };
  }, []);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const handleCancel = (event: Event) => {
      event.preventDefault();
      if (!busy) onCancel();
    };
    dialog.addEventListener("cancel", handleCancel);
    return () => dialog.removeEventListener("cancel", handleCancel);
  }, [busy, onCancel]);

  useEffect(() => {
    if (!busy) submitting.current = false;
  }, [busy]);

  return (
    <dialog
      ref={dialogRef}
      className="confirm-dialog"
      aria-labelledby={titleId}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onCancel();
      }}
    >
      <div className="confirm-card">
        <h2 id={titleId}>{title}</h2>
        <p>{description}</p>
        <div className="confirm-actions">
          <button ref={cancelRef} className="secondary-button confirm-cancel" type="button" disabled={busy} onClick={onCancel}>
            取消
          </button>
          <button
            className="danger-button confirm-confirm"
            type="button"
            disabled={busy}
            onClick={() => {
              if (submitting.current) return;
              submitting.current = true;
              onConfirm();
            }}
          >
            {busy ? "正在清空…" : "确认清空"}
          </button>
        </div>
      </div>
    </dialog>
  );
}
