import React from "react";

interface SpotlightCardProps {
  children: React.ReactNode;
  className?: string;
  delay?: number;
}

export const SpotlightCard: React.FC<SpotlightCardProps> = ({
  children,
  className = "",
  delay = 0,
}) => {
  return (
    <section
      className={`ceramic-panel panel-enter ${className}`}
      style={delay > 0 ? { animationDelay: `${Math.round(delay * 1000)}ms` } : undefined}
    >
      {children}
    </section>
  );
};
