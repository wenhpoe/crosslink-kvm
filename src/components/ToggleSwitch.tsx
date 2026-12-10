import React from "react";
import { motion } from "framer-motion";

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
      <motion.span
        className="machined-thumb"
        animate={{ x: checked ? 22 : 0 }}
        transition={{ type: "spring", stiffness: 520, damping: 30 }}
      >
        <span className="machined-thumb-led" />
      </motion.span>
    </button>
  );
};
