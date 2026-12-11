import React, { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion } from "framer-motion";
import { Edge, OverlayEffectEvent } from "../types";

interface PortalPulse {
  id: number;
  edge: Edge;
  normalized_pos: number;
  target_name: string;
  incoming: boolean;
}

interface SonarPulse {
  id: number;
  norm_x: number;
  norm_y: number;
  label: string;
}

interface ToastState {
  id: number;
  from_device: string;
  kind: string;
  preview: string;
}

interface DragBadgeState {
  visible: boolean;
  summary: string;
  progress_pct: number;
}

export const OverlayWindow: React.FC = () => {
  const [portal, setPortal] = useState<PortalPulse | null>(null);
  const [sonar, setSonar] = useState<SonarPulse | null>(null);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [dragBadge, setDragBadge] = useState<DragBadgeState>({
    visible: false,
    summary: "",
    progress_pct: 0,
  });

  useEffect(() => {
    document.documentElement.setAttribute("data-transparent-window", "true");
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
    document.body.style.overflow = "hidden";
    const rootEl = document.getElementById("root");
    if (rootEl) {
      rootEl.style.background = "transparent";
    }

    let seq = 1;
    const timers: number[] = [];
    const unlisten = listen<OverlayEffectEvent>("crosslink://overlay", (ev) => {
      const p = ev.payload;
      const id = ++seq;
      if (p.effect === "edge_portal") {
        setPortal({
          id,
          edge: p.edge,
          normalized_pos: p.normalized_pos,
          target_name: p.target_name,
          incoming: p.incoming,
        });
        timers.push(
          window.setTimeout(() => {
            setPortal((cur) => (cur?.id === id ? null : cur));
          }, 850)
        );
      } else if (p.effect === "cursor_sonar") {
        setSonar({ id, norm_x: p.norm_x, norm_y: p.norm_y, label: p.label });
        timers.push(
          window.setTimeout(() => {
            setSonar((cur) => (cur?.id === id ? null : cur));
          }, 1250)
        );
      } else if (p.effect === "drag_badge") {
        setDragBadge({
          visible: p.visible,
          summary: p.summary,
          progress_pct: p.progress_pct,
        });
      } else if (p.effect === "handoff_toast") {
        setToast({
          id,
          from_device: p.from_device,
          kind: p.kind,
          preview: p.preview,
        });
        timers.push(
          window.setTimeout(() => {
            setToast((cur) => (cur?.id === id ? null : cur));
          }, 2300)
        );
      }
    });

    return () => {
      timers.forEach((t) => window.clearTimeout(t));
      unlisten.then((fn) => fn());
    };
  }, []);

  const portalStyle = (p: PortalPulse): React.CSSProperties => {
    const pct = `${Math.round(p.normalized_pos * 100)}%`;
    const color = p.incoming ? "#22c55e" : "#ea4c1d";
    const base: React.CSSProperties = {
      position: "fixed",
      pointerEvents: "none",
      borderRadius: 999,
      background: `linear-gradient(180deg, transparent, ${color}, transparent)`,
      boxShadow: `0 0 28px 6px ${color}`,
    };
    if (p.edge === "left") {
      return { ...base, left: 0, top: pct, width: 7, height: 220, transform: "translateY(-50%)" };
    }
    if (p.edge === "right") {
      return { ...base, right: 0, top: pct, width: 7, height: 220, transform: "translateY(-50%)" };
    }
    const hGrad = `linear-gradient(90deg, transparent, ${color}, transparent)`;
    if (p.edge === "top") {
      return {
        ...base,
        background: hGrad,
        top: 0,
        left: pct,
        height: 7,
        width: 240,
        transform: "translateX(-50%)",
      };
    }
    return {
      ...base,
      background: hGrad,
      bottom: 0,
      left: pct,
      height: 7,
      width: 240,
      transform: "translateX(-50%)",
    };
  };

  return (
    <div
      style={{
        position: "fixed",
        inset: 0,
        pointerEvents: "none",
        background: "transparent",
        overflow: "hidden",
      }}
    >
      {/* Edge Portal Glow Strip */}
      <AnimatePresence>
        {portal && (
          <motion.div
            key={portal.id}
            style={portalStyle(portal)}
            initial={{ opacity: 0, scale: 0.6 }}
            animate={{ opacity: [0, 1, 0.85, 0], scale: [0.6, 1.08, 1.0, 0.9] }}
            exit={{ opacity: 0 }}
            transition={{ duration: 0.8, ease: "easeOut" }}
          />
        )}
      </AnimatePresence>

      {/* Cursor Sonar Concentric Radar Rings */}
      <AnimatePresence>
        {sonar && (
          <div
            key={sonar.id}
            style={{
              position: "fixed",
              left: `${sonar.norm_x * 100}%`,
              top: `${sonar.norm_y * 100}%`,
              transform: "translate(-50%, -50%)",
              pointerEvents: "none",
            }}
          >
            {[0, 0.16, 0.32].map((delay, idx) => (
              <motion.div
                key={idx}
                initial={{ width: 18, height: 18, opacity: 0.95 }}
                animate={{ width: 170, height: 170, opacity: 0 }}
                transition={{ duration: 0.95, delay, ease: [0.16, 1, 0.3, 1] }}
                style={{
                  position: "absolute",
                  left: "50%",
                  top: "50%",
                  transform: "translate(-50%, -50%)",
                  borderRadius: "50%",
                  border: `2.5px solid ${idx === 0 ? "#ea4c1d" : "#22c55e"}`,
                  boxShadow:
                    idx === 0
                      ? "0 0 18px rgba(234,76,29,0.7)"
                      : "0 0 14px rgba(34,197,94,0.5)",
                }}
              />
            ))}
            <motion.div
              initial={{ opacity: 0, y: 12 }}
              animate={{ opacity: [0, 1, 1, 0], y: [12, 26, 26, 20] }}
              transition={{ duration: 1.15 }}
              style={{
                position: "absolute",
                left: "50%",
                top: 16,
                transform: "translateX(-50%)",
                padding: "4px 10px",
                borderRadius: 999,
                background: "rgba(18,19,22,0.92)",
                border: "1px solid rgba(234,76,29,0.65)",
                color: "#fcfbf8",
                fontSize: 11,
                fontFamily: "JetBrains Mono, Consolas, monospace",
                whiteSpace: "nowrap",
              }}
            >
              ● {sonar.label}
            </motion.div>
          </div>
        )}
      </AnimatePresence>

      {/* Cross-Screen File Drag Floating Badge */}
      <AnimatePresence>
        {dragBadge.visible && (
          <motion.div
            initial={{ opacity: 0, y: -18, x: "-50%" }}
            animate={{ opacity: 1, y: 0, x: "-50%" }}
            exit={{ opacity: 0, y: -18, x: "-50%" }}
            style={{
              position: "fixed",
              top: 22,
              left: "50%",
              minWidth: 320,
              padding: "10px 16px",
              borderRadius: 14,
              background: "rgba(18,19,23,0.93)",
              border: "1.5px solid rgba(234,76,29,0.8)",
              boxShadow: "0 14px 36px rgba(0,0,0,0.45)",
              color: "#fcfbf8",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
              <span style={{ fontSize: 12.5, fontWeight: 700 }}>{dragBadge.summary}</span>
              <span
                style={{
                  fontFamily: "JetBrains Mono, Consolas, monospace",
                  fontSize: 11,
                  color: "#f97316",
                  fontWeight: 700,
                }}
              >
                {dragBadge.progress_pct}%
              </span>
            </div>
            <div
              style={{
                marginTop: 7,
                height: 4,
                borderRadius: 99,
                background: "rgba(255,255,255,0.12)",
                overflow: "hidden",
              }}
            >
              <div
                style={{
                  width: `${dragBadge.progress_pct}%`,
                  height: "100%",
                  background: "linear-gradient(90deg, #ea4c1d, #22c55e)",
                  transition: "width 0.16s ease-out",
                }}
              />
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Cross-OS Handoff Toast */}
      <AnimatePresence>
        {toast && (
          <motion.div
            key={toast.id}
            initial={{ opacity: 0, y: -22, x: "-50%" }}
            animate={{ opacity: 1, y: 0, x: "-50%" }}
            exit={{ opacity: 0, y: -22, x: "-50%" }}
            style={{
              position: "fixed",
              top: 24,
              left: "50%",
              padding: "10px 18px",
              borderRadius: 999,
              background: "rgba(18,19,23,0.95)",
              border: "1.5px solid rgba(34,197,94,0.7)",
              boxShadow: "0 14px 34px rgba(0,0,0,0.45)",
              color: "#fcfbf8",
              display: "flex",
              alignItems: "center",
              gap: 10,
              maxWidth: 520,
            }}
          >
            <span style={{ color: "#22c55e", fontWeight: 800, fontSize: 12 }}>⚡ HANDOFF</span>
            <span style={{ fontSize: 12.5, fontWeight: 600, whiteSpace: "nowrap" }}>
              来自 {toast.from_device}
            </span>
            <span
              style={{
                fontSize: 11.5,
                color: "#a1a1aa",
                overflow: "hidden",
                textOverflow: "ellipsis",
                whiteSpace: "nowrap",
              }}
            >
              {toast.preview}
            </span>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
};
