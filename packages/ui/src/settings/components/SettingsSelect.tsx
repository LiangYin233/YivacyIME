import type { ComponentProps } from "react";

type SettingsSelectProps = ComponentProps<"select"> & {
  width: "compact" | "fill";
};

export function SettingsSelect({ width, className, children, ...props }: SettingsSelectProps) {
  const classes = ["settings-select", `settings-select--${width}`, className].filter(Boolean).join(" ");
  return <select {...props} className={classes}>{children}</select>;
}
