type ToggleProps = {
  checked: boolean;
  onChange: (checked: boolean) => void;
  id?: string;
  className?: string;
};

export function Toggle({ checked, onChange, id, className }: ToggleProps) {
  return (
    <label className={className ? `toggle ${className}` : "toggle"}>
      <input id={id} type="checkbox" checked={checked} onChange={(event) => onChange(event.target.checked)} />
      <span></span>
    </label>
  );
}
