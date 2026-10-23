type ImportOverlayProps = {
  titleId: string;
  title: string;
  description: string;
  ref?: React.Ref<HTMLDivElement>;
};

export function ImportOverlay({ titleId, title, description, ref }: ImportOverlayProps) {
  return (
    <div
      ref={ref}
      className="dictionary-import-overlay"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabIndex={-1}
      onKeyDown={(event) => {
        event.preventDefault();
        event.stopPropagation();
      }}
    >
      <div className="dictionary-import-card">
        <span className="dictionary-import-spinner" aria-hidden="true" />
        <strong id={titleId}>{title}</strong>
        <p>{description}</p>
      </div>
    </div>
  );
}
