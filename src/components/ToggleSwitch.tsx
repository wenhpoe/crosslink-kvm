import React from "react";

interface ToggleSwitchProps {
  checked: boolean;
  onChange: (next: boolean) => void;
  ariaLabel?: string;
}

export const ToggleSwitch: React.FC<ToggleSwitchProps> = ({
  checked,
  onChange,
  ariaLabel,
}) => {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={ariaLabel}
      className={`machined-toggle ${checked ? "checked" : ""}`}
      onClick={() => onChange(!checked)}
    >
      <span
        className="machined-thumb"
        style={{ transform: checked ? "translateX(22px)" : "translateX(0px)" }}
      >
        <span className="machined-thumb-led" />
      </span>
    </button>
  );
};
