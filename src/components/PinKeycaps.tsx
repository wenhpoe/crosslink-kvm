import React from "react";
import { AnimatePresence, motion } from "framer-motion";

interface PinKeycapsProps {
  pin: string;
}

export const PinKeycaps: React.FC<PinKeycapsProps> = ({ pin }) => {
  const digits = pin.padEnd(6, "•").slice(0, 6).split("");

  return (
    <div className="pin-drum-housing">
      {digits.map((ch, idx) => (
        <div key={idx} className="pin-flap">
          <AnimatePresence mode="popLayout" initial={false}>
            <motion.span
              key={`${idx}-${ch}`}
              initial={{ opacity: 0, rotateX: -85, y: -5 }}
              animate={{ opacity: 1, rotateX: 0, y: 0 }}
              exit={{ opacity: 0, rotateX: 85, y: 5 }}
              transition={{
                duration: 0.3,
                delay: idx * 0.04,
                ease: [0.22, 1, 0.36, 1],
              }}
              style={{ display: "inline-block" }}
            >
              {ch}
            </motion.span>
          </AnimatePresence>
        </div>
      ))}
    </div>
  );
};
