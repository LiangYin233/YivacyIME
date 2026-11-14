import type { ComponentProps } from "react";
import KeyboardArrowDownRoundedIcon from "@mui/icons-material/KeyboardArrowDownRounded";

type SettingsSelectProps = ComponentProps<"select"> & {
  width: "compact" | "wide" | "fill";
};

export function SettingsSelect({ width, className, children, ...props }: SettingsSelectProps) {
  const selectClasses = ["settings-select", className].filter(Boolean).join(" ");
  return (
    <span className={`settings-select-wrap settings-select-wrap--${width}`}>
      <select {...props} className={selectClasses}>{children}</select>
      <span className="settings-select-arrow" aria-hidden="true">
        <KeyboardArrowDownRoundedIcon fontSize="inherit" />
      </span>
    </span>
  );
}
