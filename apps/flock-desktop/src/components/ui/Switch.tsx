import React from "react";
import { Switch } from "radix-ui";

interface UiSwitchProps {
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  disabled?: boolean;
  id?: string;
  ariaLabel?: string;
  size?: "sm" | "md";
}

export const UiSwitch: React.FC<UiSwitchProps> = ({
  checked,
  onCheckedChange,
  disabled = false,
  id,
  ariaLabel,
  size = "md",
}) => {
  return (
    <Switch.Root
      id={id}
      checked={checked}
      onCheckedChange={onCheckedChange}
      disabled={disabled}
      aria-label={ariaLabel}
      className={`ui-switch ${size === "sm" ? "sm" : ""}`}
    >
      <Switch.Thumb className="ui-switch-thumb" />
    </Switch.Root>
  );
};
