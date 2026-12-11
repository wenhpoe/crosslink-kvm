import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ScreenFrameEvent } from "../types";

export const SidecarWindow: React.FC = () => {
  const params = new URLSearchParams(window.location.hash.split("?")[1] ?? "");
  const hostName = params.get("hostName") ?? "主控端";

  const [frame, setFrame] = useState<ScreenFrameEvent | null>(null);
  const [fps, setFps] = useState(0);
  const [showBar, setShowBar] = useState(true);
  const imgRef = useRef<HTMLImageElement | null>(null);
  const lastMoveSentRef = useRef(0);

  useEffect(() => {
    let count = 0;
    const fpsTimer = window.setInterval(() => {
      setFps(count);
      count = 0;
    }, 1000);
    const hideTimer = window.setTimeout(() => setShowBar(false), 3200);

    const unlisten = listen<ScreenFrameEvent>("crosslink://screen-frame", (ev) => {
      if (ev.payload.quality === "sidecarhd") {
        count += 1;
        setFrame(ev.payload);
      }
    });

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        getCurrentWindow().close().catch(() => {});
      }
    };
    window.addEventListener("keydown", onKeyDown);

    return () => {
      window.clearInterval(fpsTimer);
      window.clearTimeout(hideTimer);
      window.removeEventListener("keydown", onKeyDown);
      unlisten.then((f) => f());
    };
  }, []);

  const forwardMousePos = (e: React.MouseEvent<HTMLImageElement>, force = false) => {
    if (!frame || !imgRef.current) return;
    const now = performance.now();
    if (!force && now - lastMoveSentRef.current < 16) return;
    lastMoveSentRef.current = now;
    const rect = imgRef.current.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) return;
    const norm_x = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    const norm_y = Math.min(1, Math.max(0, (e.clientY - rect.top) / rect.height));
    invoke("send_sidecar_input", {
      monitorIndex: frame.monitor_index,
      event: { MouseMoveAbs: { norm_x, norm_y } },
    }).catch(() => {});
  };

  const mapButton = (btn: number): string | null => {
    if (btn === 0) return "left";
    if (btn === 1) return "middle";
    if (btn === 2) return "right";
    return null;
  };

  return (
    <div
      style={{
        height: "100vh",
        width: "100vw",
        background: "#050608",
        position: "relative",
        display: "grid",
        placeItems: "center",
        overflow: "hidden",
      }}
      onMouseMove={(e) => {
        if (e.clientY < 32) setShowBar(true);
      }}
    >
      {/* Auto-hiding Sidecar Control Bar */}
      <div
        style={{
          position: "fixed",
          top: showBar ? 12 : -56,
          left: "50%",
          transform: "translateX(-50%)",
          zIndex: 20,
          padding: "8px 16px",
          borderRadius: 999,
          background: "rgba(18,19,23,0.92)",
          border: "1px solid rgba(234,76,29,0.6)",
          color: "#fcfbf8",
          display: "flex",
          alignItems: "center",
          gap: 14,
          fontSize: 12,
          fontFamily: "JetBrains Mono, Consolas, monospace",
          transition: "top 0.22s ease",
        }}
        onMouseLeave={() => setShowBar(false)}
      >
        <span style={{ color: "#22c55e", fontWeight: 700 }}>● CROSSLINK SIDECAR</span>
        <span>
          {hostName} · {frame ? `${frame.width}×${frame.height} · ${fps} FPS` : "等待画面"}
        </span>
        <button
          onClick={() => getCurrentWindow().close().catch(() => {})}
          style={{
            border: "none",
            background: "#ea4c1d",
            color: "#ffffff",
            borderRadius: 999,
            padding: "4px 10px",
            fontSize: 11,
            fontWeight: 700,
            cursor: "pointer",
          }}
        >
          退出借屏 (Esc)
        </button>
      </div>

      {frame ? (
        <img
          ref={imgRef}
          src={frame.data_url}
          alt="Sidecar Display"
          draggable={false}
          onContextMenu={(e) => e.preventDefault()}
          onMouseMove={forwardMousePos}
          onMouseDown={(e) => {
            forwardMousePos(e, true);
            const button = mapButton(e.button);
            if (button && frame) {
              invoke("send_sidecar_input", {
                monitorIndex: frame.monitor_index,
                event: { MouseButton: { button, pressed: true } },
              }).catch(() => {});
            }
          }}
          onMouseUp={(e) => {
            const button = mapButton(e.button);
            if (button && frame) {
              invoke("send_sidecar_input", {
                monitorIndex: frame.monitor_index,
                event: { MouseButton: { button, pressed: false } },
              }).catch(() => {});
            }
          }}
          style={{
            width: "100%",
            height: "100%",
            objectFit: "contain",
            userSelect: "none",
          }}
        />
      ) : (
        <div
          style={{
            color: "#a1a1aa",
            fontFamily: "JetBrains Mono, Consolas, monospace",
            fontSize: 13,
          }}
        >
          正在连接 {hostName} 的 Cross-OS Sidecar 扩展屏画面...（按 Esc 退出）
        </div>
      )}
    </div>
  );
};
