import React from "react";

interface PinKeycapsProps {
  pin: string;
}

export const PinKeycaps: React.FC<PinKeycapsProps> = ({ pin }) => {
  const digits = (pin || "").padEnd(6, "•").slice(0, 6).split("");

  return (
    <div className="pin-drum-housing">
      {digits.map((ch, idx) => (
        <div key={idx} className="pin-flap">
          <span
            key={`${idx}-${ch}`}
            className="pin-digit-flip"
            style={{ animationDelay: `${idx * 35}ms` }}
          >
            {ch}
          </span>
        </div>
      ))}
    </div>
  );
};
