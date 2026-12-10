import React, { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ScreenFrameEvent } from "../types";

export const PipWindow: React.FC = () => {
  const params = new URLSearchParams(window.location.hash.split("?")[1] ?? "");
  const deviceId = params.get("deviceId") ?? "";
  const deviceName = params.get("name") ?? "远端屏幕";

  const [frame, setFrame] = useState<ScreenFrameEvent | null>(null);
  const [fps, setFps] = useState(0);

  useEffect(() => {
    let count = 0;
    const timer = window.setInterval(() => {
      setFps(count);
      count = 0;
    }, 1000);

    const unlisten = listen<ScreenFrameEvent>("crosslink://screen-frame", (ev) => {
      if (ev.payload.device_id === deviceId) {
        count += 1;
        setFrame(ev.payload);
      }
    });

    const onBeforeUnload = () => {
      if (deviceId) {
        invoke("stop_peer_pip", { deviceId }).catch(() => {});
      }
    };
    window.addEventListener("beforeunload", onBeforeUnload);

    return () => {
      window.clearInterval(timer);
      window.removeEventListener("beforeunload", onBeforeUnload);
      unlisten.then((f) => f());
      if (deviceId) {
        invoke("stop_peer_pip", { deviceId }).catch(() => {});
      }
    };
  }, [deviceId]);

  return (
    <div
      style={{
        height: "100vh",
        width: "100vw",
        background: "#0b0c0f",
        display: "flex",
        flexDirection: "column",
        overflow: "hidden",
        color: "#f2f0eb",
      }}
    >
      <div
        style={{
          padding: "6px 12px",
          background: "#15171d",
          borderBottom: "1px solid rgba(255,255,255,0.08)",
          display: "flex",
          justifyContent: "space-between",
          alignItems: "center",
          fontSize: 11.5,
          fontFamily: "JetBrains Mono, Consolas, monospace",
        }}
      >
        <span>
          <span style={{ color: "#22c55e" }}>● LIVE PiP</span> · {deviceName}
        </span>
        <span style={{ color: "#a1a1aa" }}>
          {frame ? `${frame.width}×${frame.height} · ${fps} FPS` : "等待首帧画面..."}
        </span>
      </div>
      <div
        style={{
          flex: 1,
          display: "grid",
          placeItems: "center",
          overflow: "hidden",
        }}
      >
        {frame ? (
          <img
            src={frame.data_url}
            alt={deviceName}
            style={{
              maxWidth: "100%",
              maxHeight: "100%",
              objectFit: "contain",
              userSelect: "none",
              pointerEvents: "none",
            }}
          />
        ) : (
          <div style={{ color: "#71717a", fontSize: 13 }}>正在建立加密实时预览画面...</div>
        )}
      </div>
    </div>
  );
};
