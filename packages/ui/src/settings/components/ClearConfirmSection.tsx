import { ConfirmDialog } from "./ConfirmDialog";

type ClearConfirmSectionProps = {
  headingId: string;
  descriptionId: string;
  buttonId: string;
  titleId: string;
  label: string;
  description: string;
  confirmTitle: string;
  confirmDescription: string;
  disabled: boolean;
  busy: boolean;
  confirming: boolean;
  onConfirmingChange: (confirming: boolean) => void;
  onConfirm: () => void;
};

/** Danger zone and its confirmation dialog for clearing one settings collection. */
export function ClearConfirmSection({
  headingId,
  descriptionId,
  buttonId,
  titleId,
  label,
  description,
  confirmTitle,
  confirmDescription,
  disabled,
  busy,
  confirming,
  onConfirmingChange,
  onConfirm,
}: ClearConfirmSectionProps) {
  return (
    <>
      <section className="user-danger-zone" aria-labelledby={headingId}>
        <div>
          <h2 id={headingId}>{label}</h2>
          <p id={descriptionId}>{description}</p>
        </div>
        <button
          className="danger-button"
          id={buttonId}
          aria-describedby={descriptionId}
          disabled={disabled}
          onClick={() => onConfirmingChange(true)}
        >
          {label}
        </button>
      </section>
      {confirming ? (
        <ConfirmDialog
          titleId={titleId}
          title={confirmTitle}
          description={confirmDescription}
          busy={busy}
          onCancel={() => onConfirmingChange(false)}
          onConfirm={onConfirm}
        />
      ) : null}
    </>
  );
}
