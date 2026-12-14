import React, { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { AnimatePresence, motion } from "framer-motion";
import { DropTargetKind, Edge, OverlayEffectEvent } from "../types";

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
  target_label?: string | null;
  target_kind?: DropTargetKind | null;
}

interface DragCursorState {
  visible: boolean;
  norm_x: number;
  norm_y: number;
  file_count: number;
  summary: string;
  progress_pct: number;
  transfer_ready: boolean;
  dropping: boolean;
  target_kind: DropTargetKind;
  target_label: string;
  target_path?: string | null;
}

interface DragResultState {
  id: number;
  success: boolean;
  norm_x?: number | null;
  norm_y?: number | null;
  title: string;
  subtitle: string;
  destination_path?: string | null;
  target_kind: DropTargetKind;
}

function targetMeta(kind: DropTargetKind | null | undefined): {
  accent: string;
  bg: string;
  border: string;
  tag: string;
  icon: string;
} {
  switch (kind) {
    case "directory":
      return {
        accent: "#22c55e",
        bg: "rgba(34,197,94,0.14)",
        border: "rgba(34,197,94,0.65)",
        tag: "松开放入目录",
        icon: "📁",
      };
    case "desktop":
      return {
        accent: "#22c55e",
        bg: "rgba(34,197,94,0.14)",
        border: "rgba(34,197,94,0.65)",
        tag: "松开放入桌面",
        icon: "🖥️",
      };
    case "app_window":
      return {
        accent: "#38bdf8",
        bg: "rgba(56,189,248,0.14)",
        border: "rgba(56,189,248,0.65)",
        tag: "松开粘贴至窗口",
        icon: "📋",
      };
    default:
      return {
        accent: "#f97316",
        bg: "rgba(249,115,22,0.14)",
        border: "rgba(249,115,22,0.65)",
        tag: "松开存入接收目录",
        icon: "📥",
      };
  }
}

function isWarningToastKind(kind: string): boolean {
  return (
    kind.includes("UIPI") ||
    kind.includes("管理员") ||
    kind.includes("连接中断") ||
    kind.includes("显示输出") ||
    kind.includes("工作机授权") ||
    kind.includes("显示参数")
  );
}

export const OverlayWindow: React.FC = () => {
  const [portal, setPortal] = useState<PortalPulse | null>(null);
  const [sonar, setSonar] = useState<SonarPulse | null>(null);
  const [toast, setToast] = useState<ToastState | null>(null);
  const [dragResult, setDragResult] = useState<DragResultState | null>(null);
  const [dragBadge, setDragBadge] = useState<DragBadgeState>({
    visible: false,
    summary: "",
    progress_pct: 0,
    target_label: null,
    target_kind: null,
  });
  const [dragCursor, setDragCursor] = useState<DragCursorState>({
    visible: false,
    norm_x: 0.5,
    norm_y: 0.5,
    file_count: 0,
    summary: "",
    progress_pct: 0,
    transfer_ready: false,
    dropping: false,
    target_kind: "receive_dir",
    target_label: "",
    target_path: null,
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
    const timers = new Set<number>();
    const scheduleTimer = (fn: () => void, ms: number) => {
      const tid = window.setTimeout(() => {
        timers.delete(tid);
        fn();
      }, ms);
      timers.add(tid);
    };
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
        scheduleTimer(() => {
          setPortal((cur) => (cur?.id === id ? null : cur));
        }, 850);
      } else if (p.effect === "cursor_sonar") {
        setSonar({ id, norm_x: p.norm_x, norm_y: p.norm_y, label: p.label });
        scheduleTimer(() => {
          setSonar((cur) => (cur?.id === id ? null : cur));
        }, 1250);
      } else if (p.effect === "drag_badge") {
        setDragBadge({
          visible: p.visible,
          summary: p.summary,
          progress_pct: p.progress_pct,
          target_label: p.target_label ?? null,
          target_kind: p.target_kind ?? null,
        });
      } else if (p.effect === "drag_cursor") {
        setDragCursor({
          visible: p.visible,
          norm_x: p.norm_x,
          norm_y: p.norm_y,
          file_count: p.file_count,
          summary: p.summary,
          progress_pct: p.progress_pct,
          transfer_ready: p.transfer_ready,
          dropping: p.dropping,
          target_kind: p.target_kind,
          target_label: p.target_label,
          target_path: p.target_path ?? null,
        });
      } else if (p.effect === "drag_drop_result") {
        setDragResult({
          id,
          success: p.success,
          norm_x: p.norm_x ?? null,
          norm_y: p.norm_y ?? null,
          title: p.title,
          subtitle: p.subtitle,
          destination_path: p.destination_path ?? null,
          target_kind: p.target_kind,
        });
        scheduleTimer(() => {
          setDragResult((cur) => (cur?.id === id ? null : cur));
        }, 4200);
      } else if (p.effect === "handoff_toast") {
        const isWarning = isWarningToastKind(p.kind);
        setToast({
          id,
          from_device: p.from_device,
          kind: p.kind,
          preview: p.preview,
        });
        scheduleTimer(() => {
          setToast((cur) => (cur?.id === id ? null : cur));
        }, isWarning ? 5200 : 2300);
      }
    });

    return () => {
      timers.forEach((t) => window.clearTimeout(t));
      timers.clear();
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

  const cursorTargetMeta = targetMeta(dragCursor.target_kind);
  const badgeTargetMeta = targetMeta(dragBadge.target_kind);
  const flipLeft = dragCursor.norm_x > 0.72;
  const flipUp = dragCursor.norm_y > 0.76;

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

      {/* Client Cursor-Following Precision Drop Ghost */}
      <AnimatePresence>
        {dragCursor.visible && (
          <motion.div
            key="drag-cursor-ghost"
            initial={{ opacity: 0, scale: 0.88 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={{ opacity: 0, scale: 0.85 }}
            transition={{ duration: 0.16 }}
            style={{
              position: "fixed",
              left: `${dragCursor.norm_x * 100}%`,
              top: `${dragCursor.norm_y * 100}%`,
              pointerEvents: "none",
            }}
          >
            {/* Magnetic Reticle Ring centered on exact cursor tip */}
            <motion.div
              animate={{ scale: [1, 1.24, 1], opacity: [0.95, 0.55, 0.95] }}
              transition={{ duration: 1.35, repeat: Infinity, ease: "easeInOut" }}
              style={{
                position: "absolute",
                left: 0,
                top: 0,
                width: 30,
                height: 30,
                transform: "translate(-50%, -50%)",
                borderRadius: "50%",
                border: `2px solid ${cursorTargetMeta.accent}`,
                boxShadow: `0 0 16px ${cursorTargetMeta.accent}`,
              }}
            />
            <div
              style={{
                position: "absolute",
                left: 0,
                top: 0,
                width: 6,
                height: 6,
                transform: "translate(-50%, -50%)",
                borderRadius: "50%",
                background: cursorTargetMeta.accent,
                boxShadow: `0 0 8px ${cursorTargetMeta.accent}`,
              }}
            />

            {/* Floating Hardware Card beside cursor (auto-flips near screen edges) */}
            <div
              style={{
                position: "absolute",
                left: flipLeft ? -22 : 22,
                top: flipUp ? -20 : 20,
                transform: `translate(${flipLeft ? "-100%" : "0"}, ${flipUp ? "-100%" : "0"})`,
                width: 318,
                padding: "11px 13px",
                borderRadius: 14,
                background: "rgba(15, 17, 22, 0.94)",
                backdropFilter: "blur(16px)",
                WebkitBackdropFilter: "blur(16px)",
                border: `1.5px solid ${cursorTargetMeta.border}`,
                boxShadow: `0 18px 42px rgba(0,0,0,0.52), 0 0 22px ${cursorTargetMeta.bg}`,
                color: "#fcfbf8",
              }}
            >
              {/* Top Row: File stack count + summary + transfer status */}
              <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <span
                  style={{
                    minWidth: 22,
                    height: 22,
                    padding: "0 6px",
                    borderRadius: 7,
                    background: "linear-gradient(135deg, #ea4c1d, #f97316)",
                    color: "#fff",
                    fontSize: 11.5,
                    fontWeight: 800,
                    display: "inline-flex",
                    alignItems: "center",
                    justifyContent: "center",
                    fontFamily: "JetBrains Mono, Consolas, monospace",
                    flexShrink: 0,
                  }}
                >
                  {dragCursor.file_count}
                </span>
                <span
                  style={{
                    fontSize: 12.5,
                    fontWeight: 700,
                    overflow: "hidden",
                    textOverflow: "ellipsis",
                    whiteSpace: "nowrap",
                    flex: 1,
                  }}
                >
                  {dragCursor.summary || `${dragCursor.file_count} 个文件`}
                </span>
                <span
                  style={{
                    padding: "2px 7px",
                    borderRadius: 999,
                    fontSize: 10.5,
                    fontWeight: 700,
                    fontFamily: "JetBrains Mono, Consolas, monospace",
                    background: dragCursor.dropping
                      ? "rgba(249,115,22,0.2)"
                      : dragCursor.transfer_ready
                      ? "rgba(34,197,94,0.2)"
                      : "rgba(255,255,255,0.1)",
                    color: dragCursor.dropping
                      ? "#fb923c"
                      : dragCursor.transfer_ready
                      ? "#4ade80"
                      : "#f97316",
                    flexShrink: 0,
                  }}
                >
                  {dragCursor.dropping
                    ? "写入中…"
                    : dragCursor.transfer_ready
                    ? "已就绪 ✓"
                    : `${dragCursor.progress_pct}%`}
                </span>
              </div>

              {/* Live Resolved Destination Lock Strip */}
              <div
                style={{
                  marginTop: 8,
                  padding: "7px 9px",
                  borderRadius: 10,
                  background: cursorTargetMeta.bg,
                  border: `1px solid ${cursorTargetMeta.border}`,
                  display: "flex",
                  alignItems: "center",
                  gap: 8,
                }}
              >
                <span style={{ fontSize: 15, lineHeight: 1, flexShrink: 0 }}>
                  {cursorTargetMeta.icon}
                </span>
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div
                    style={{
                      fontSize: 10,
                      fontWeight: 700,
                      letterSpacing: "0.04em",
                      color: cursorTargetMeta.accent,
                      textTransform: "uppercase",
                    }}
                  >
                    {dragCursor.dropping ? "正在写入目标位置" : cursorTargetMeta.tag}
                  </div>
                  <div
                    style={{
                      marginTop: 2,
                      fontSize: 12,
                      fontWeight: 650,
                      color: "#fcfbf8",
                      fontFamily:
                        dragCursor.target_kind === "directory"
                          ? "JetBrains Mono, Consolas, monospace"
                          : "inherit",
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                      whiteSpace: "nowrap",
                    }}
                  >
                    {dragCursor.target_label || "接收目录"}
                  </div>
                </div>
              </div>

              {/* Progress Track */}
              <div
                style={{
                  marginTop: 8,
                  height: 3.5,
                  borderRadius: 99,
                  background: "rgba(255,255,255,0.12)",
                  overflow: "hidden",
                }}
              >
                <div
                  style={{
                    width: `${dragCursor.transfer_ready ? 100 : Math.max(8, dragCursor.progress_pct)}%`,
                    height: "100%",
                    background: `linear-gradient(90deg, #ea4c1d, ${cursorTargetMeta.accent})`,
                    transition: "width 0.14s ease-out",
                  }}
                />
              </div>

              <div
                style={{
                  marginTop: 6,
                  fontSize: 10.5,
                  color: "#a1a1aa",
                  display: "flex",
                  justifyContent: "space-between",
                }}
              >
                <span>
                  {dragCursor.dropping ? "正在落盘，请稍候…" : "松开左键即投放 · 移回原屏取消"}
                </span>
              </div>
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Host Top Cross-Screen File Drag Floating Badge */}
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
              minWidth: 340,
              maxWidth: 520,
              padding: "11px 16px",
              borderRadius: 14,
              background: "rgba(15,17,22,0.94)",
              border: `1.5px solid ${
                dragBadge.target_label ? badgeTargetMeta.border : "rgba(234,76,29,0.8)"
              }`,
              boxShadow: "0 16px 40px rgba(0,0,0,0.48)",
              color: "#fcfbf8",
            }}
          >
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
              <span style={{ fontSize: 12.5, fontWeight: 700 }}>{dragBadge.summary}</span>
              <span
                style={{
                  fontFamily: "JetBrains Mono, Consolas, monospace",
                  fontSize: 11,
                  color: dragBadge.progress_pct >= 100 ? "#4ade80" : "#f97316",
                  fontWeight: 700,
                }}
              >
                {dragBadge.progress_pct >= 100 ? "已就绪 ✓" : `${dragBadge.progress_pct}%`}
              </span>
            </div>
            {dragBadge.target_label && (
              <div
                style={{
                  marginTop: 6,
                  display: "flex",
                  alignItems: "center",
                  gap: 6,
                  fontSize: 11.5,
                  color: badgeTargetMeta.accent,
                  fontWeight: 600,
                }}
              >
                <span>{badgeTargetMeta.icon}</span>
                <span style={{ opacity: 0.85 }}>{badgeTargetMeta.tag}：</span>
                <span
                  style={{
                    color: "#fcfbf8",
                    fontFamily:
                      dragBadge.target_kind === "directory"
                        ? "JetBrains Mono, Consolas, monospace"
                        : "inherit",
                    overflow: "hidden",
                    textOverflow: "ellipsis",
                    whiteSpace: "nowrap",
                  }}
                >
                  {dragBadge.target_label}
                </span>
              </div>
            )}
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

      {/* Drop Success Shockwave Ripple at Exact Drop Point + Rich Confirmation Card */}
      <AnimatePresence>
        {dragResult && (
          <React.Fragment key={dragResult.id}>
            {dragResult.norm_x != null && dragResult.norm_y != null && (
              <div
                style={{
                  position: "fixed",
                  left: `${dragResult.norm_x * 100}%`,
                  top: `${dragResult.norm_y * 100}%`,
                  transform: "translate(-50%, -50%)",
                  pointerEvents: "none",
                }}
              >
                {[0, 0.14, 0.28].map((delay, idx) => (
                  <motion.div
                    key={idx}
                    initial={{ width: 20, height: 20, opacity: 0.95 }}
                    animate={{ width: 185, height: 185, opacity: 0 }}
                    transition={{ duration: 0.9, delay, ease: [0.16, 1, 0.3, 1] }}
                    style={{
                      position: "absolute",
                      left: "50%",
                      top: "50%",
                      transform: "translate(-50%, -50%)",
                      borderRadius: "50%",
                      border: `2.5px solid ${dragResult.success ? "#22c55e" : "#f59e0b"}`,
                      boxShadow: dragResult.success
                        ? "0 0 22px rgba(34,197,94,0.75)"
                        : "0 0 20px rgba(245,158,11,0.7)",
                    }}
                  />
                ))}
                <motion.div
                  initial={{ scale: 0.4, opacity: 0 }}
                  animate={{ scale: [0.4, 1.15, 1, 0.8], opacity: [0, 1, 1, 0] }}
                  transition={{ duration: 1.05 }}
                  style={{
                    position: "absolute",
                    left: "50%",
                    top: "50%",
                    transform: "translate(-50%, -50%)",
                    width: 34,
                    height: 34,
                    borderRadius: "50%",
                    background: dragResult.success ? "#22c55e" : "#f59e0b",
                    color: "#0b0d10",
                    fontWeight: 900,
                    fontSize: 18,
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "center",
                    boxShadow: dragResult.success
                      ? "0 0 24px rgba(34,197,94,0.9)"
                      : "0 0 24px rgba(245,158,11,0.85)",
                  }}
                >
                  {dragResult.success ? "✓" : "!"}
                </motion.div>
              </div>
            )}

            <motion.div
              initial={{ opacity: 0, y: -26, x: "-50%", scale: 0.94 }}
              animate={{ opacity: 1, y: 0, x: "-50%", scale: 1 }}
              exit={{ opacity: 0, y: -20, x: "-50%", scale: 0.96 }}
              transition={{ type: "spring", stiffness: 420, damping: 28 }}
              style={{
                position: "fixed",
                top: 24,
                left: "50%",
                minWidth: 340,
                maxWidth: 560,
                padding: "13px 18px 11px",
                borderRadius: 16,
                background: "rgba(15, 17, 22, 0.96)",
                backdropFilter: "blur(18px)",
                WebkitBackdropFilter: "blur(18px)",
                border: `1.5px solid ${
                  dragResult.success ? "rgba(34,197,94,0.82)" : "rgba(245,158,11,0.82)"
                }`,
                boxShadow: dragResult.success
                  ? "0 18px 46px rgba(0,0,0,0.52), 0 0 28px rgba(34,197,94,0.22)"
                  : "0 18px 46px rgba(0,0,0,0.52), 0 0 28px rgba(245,158,11,0.22)",
                color: "#fcfbf8",
              }}
            >
              <div style={{ display: "flex", alignItems: "flex-start", gap: 12 }}>
                <div
                  style={{
                    width: 30,
                    height: 30,
                    borderRadius: 10,
                    background: dragResult.success
                      ? "rgba(34,197,94,0.2)"
                      : "rgba(245,158,11,0.2)",
                    border: `1px solid ${
                      dragResult.success ? "rgba(34,197,94,0.65)" : "rgba(245,158,11,0.65)"
                    }`,
                    color: dragResult.success ? "#4ade80" : "#fbbf24",
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "center",
                    fontSize: 16,
                    fontWeight: 900,
                    flexShrink: 0,
                    marginTop: 1,
                  }}
                >
                  {dragResult.success ? "✓" : "!"}
                </div>
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div style={{ fontSize: 13.5, fontWeight: 750, color: "#fcfbf8" }}>
                    {dragResult.title}
                  </div>
                  <div style={{ fontSize: 11.5, color: "#a1a1aa", marginTop: 3 }}>
                    {dragResult.subtitle}
                  </div>
                  {dragResult.destination_path && (
                    <div
                      style={{
                        marginTop: 6,
                        padding: "4px 8px",
                        borderRadius: 7,
                        background: "rgba(255,255,255,0.06)",
                        border: "1px solid rgba(255,255,255,0.1)",
                        fontSize: 11,
                        fontFamily: "JetBrains Mono, Consolas, monospace",
                        color: dragResult.success ? "#86efac" : "#fde68a",
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                        whiteSpace: "nowrap",
                      }}
                    >
                      📁 {dragResult.destination_path}
                    </div>
                  )}
                </div>
              </div>
              <div
                style={{
                  marginTop: 10,
                  height: 2.5,
                  borderRadius: 99,
                  background: "rgba(255,255,255,0.1)",
                  overflow: "hidden",
                }}
              >
                <motion.div
                  initial={{ width: "100%" }}
                  animate={{ width: "0%" }}
                  transition={{ duration: 4.1, ease: "linear" }}
                  style={{
                    height: "100%",
                    background: dragResult.success ? "#22c55e" : "#f59e0b",
                  }}
                />
              </div>
            </motion.div>
          </React.Fragment>
        )}
      </AnimatePresence>

      {/* Cross-OS Handoff / Critical Warning Toast */}
      <AnimatePresence>
        {toast && (() => {
          const isWarning = isWarningToastKind(toast.kind);
          if (isWarning) {
            return (
              <motion.div
                key={toast.id}
                initial={{ opacity: 0, y: -22, x: "-50%" }}
                animate={{ opacity: 1, y: 0, x: "-50%" }}
                exit={{ opacity: 0, y: -22, x: "-50%" }}
                style={{
                  position: "fixed",
                  top: 24,
                  left: "50%",
                  padding: "12px 18px",
                  borderRadius: 14,
                  background: "rgba(18,19,23,0.96)",
                  border: "1.5px solid rgba(245,158,11,0.85)",
                  boxShadow: "0 16px 38px rgba(0,0,0,0.52), 0 0 22px rgba(245,158,11,0.18)",
                  color: "#fcfbf8",
                  display: "flex",
                  alignItems: "flex-start",
                  gap: 11,
                  maxWidth: 640,
                }}
              >
                <span
                  style={{
                    color: "#fbbf24",
                    fontWeight: 900,
                    fontSize: 15,
                    lineHeight: 1.2,
                    flexShrink: 0,
                  }}
                >
                  ⚠
                </span>
                <div style={{ display: "flex", flexDirection: "column", gap: 3, minWidth: 0 }}>
                  <div style={{ fontSize: 12.5, fontWeight: 750, color: "#fde68a" }}>
                    {toast.kind} · {toast.from_device}
                  </div>
                  <div style={{ fontSize: 12, color: "#e4e4e7", lineHeight: 1.45 }}>
                    {toast.preview}
                  </div>
                </div>
              </motion.div>
            );
          }
          return (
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
          );
        })()}
      </AnimatePresence>
    </div>
  );
};
