type ToggleProps = {
  checked: boolean;
  onChange: (checked: boolean) => void;
  id?: string;
  ariaLabel?: string;
  disabled?: boolean;
  className?: string;
};

export function Toggle({ checked, onChange, id, ariaLabel, disabled = false, className }: ToggleProps) {
  return (
    <label className={className ? `toggle ${className}` : "toggle"}>
      <input id={id} type="checkbox" aria-label={ariaLabel} checked={checked} disabled={disabled} onChange={(event) => onChange(event.target.checked)} />
      <span></span>
    </label>
  );
}
