import type { ChangeEventHandler, RefObject } from "react";
import AddOutlinedIcon from "@mui/icons-material/AddOutlined";
import { hasTauri } from "../../ipc";

/** Desktop dialog button and browser-preview file input for one importable resource. */
export function FileImportSection({ label, inputId, accept, disabled, buttonRef, onChoose, onPreviewFileSelected }: {
  label: string;
  inputId: string;
  accept: string;
  disabled: boolean;
  buttonRef: RefObject<HTMLButtonElement | null>;
  onChoose: () => void;
  onPreviewFileSelected: ChangeEventHandler<HTMLInputElement>;
}) {
  return (
    <>
      {hasTauri ? (
        <button ref={buttonRef} className="primary-button file-picker-button" type="button" disabled={disabled} onClick={onChoose}>
          <span><AddOutlinedIcon fontSize="inherit" /></span> {label}
        </button>
      ) : (
        <label className="primary-button file-picker-button" htmlFor={inputId}><span><AddOutlinedIcon fontSize="inherit" /></span> {label}</label>
      )}
      {!hasTauri ? <input id={inputId} className="file-picker-input" type="file" accept={accept} onChange={onPreviewFileSelected} /> : null}
    </>
  );
}
