import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import { Copy, Download, RotateCw, Send, X } from "lucide-react";

interface SnipPeerTarget {
  device_id: string;
  device_name: string;
  is_host: boolean;
}

interface PinClientData {
  pin_id: string;
  origin_device_name: string;
  logical_width: number;
  logical_height: number;
  scale: number;
  opacity: number;
  data_url: string;
  carry_mode: boolean;
  peers: SnipPeerTarget[];
}

interface PinMenuActionPayload {
  action: "copy" | "save" | "rotate" | "reset" | "move" | "mirror" | "close" | "close_all";
  device_id?: string | null;
}

function parsePinId(): string {
  const hash = window.location.hash;
  const qIdx = hash.indexOf("?");
  if (qIdx < 0) return "";
  const params = new URLSearchParams(hash.slice(qIdx + 1));
  return params.get("id") || "";
}

export const PinWindow: React.FC = () => {
  const pinId = useMemo(parsePinId, []);
  const [data, setData] = useState<PinClientData | null>(null);
  const [scale, setScale] = useState<number>(1.0);
  const [opacity, setOpacity] = useState<number>(1.0);
  const [carryMode, setCarryMode] = useState<boolean>(false);
  const [anchorFlash, setAnchorFlash] = useState<boolean>(false);
  const [hovered, setHovered] = useState<boolean>(false);
  const [hudText, setHudText] = useState<string | null>(null);

  const hudTimerRef = useRef<number | null>(null);
  const wheelRafRef = useRef<number | null>(null);
  const scaleRef = useRef(scale);
  const opacityRef = useRef(opacity);
  scaleRef.current = scale;
  opacityRef.current = opacity;

  const actionsRef = useRef<{
    copy: () => Promise<void>;
    save: () => Promise<void>;
    rotate: () => Promise<void>;
    reset: () => Promise<void>;
    beam: (deviceId: string | null, closeLocal: boolean) => Promise<void>;
    close: () => void;
    closeAll: () => void;
  } | null>(null);

  const flashHud = useCallback((text: string) => {
    setHudText(text);
    if (hudTimerRef.current !== null) {
      window.clearTimeout(hudTimerRef.current);
    }
    hudTimerRef.current = window.setTimeout(() => {
      setHudText(null);
      hudTimerRef.current = null;
    }, 1100);
  }, []);

  // Subscribe to backend Pin events FIRST, then load Pin data so an early `pin-anchored` event
  // arriving during WebView mount can never be missed.
  useEffect(() => {
    if (!pinId) return;
    let active = true;
    let unlistenAnchorFn: (() => void) | null = null;
    let unlistenActionFn: (() => void) | null = null;

    const init = async () => {
      try {
        const [uAnchor, uAction] = await Promise.all([
          listen("crosslink://pin-anchored", () => {
            if (!active) return;
            setCarryMode(false);
            setAnchorFlash(true);
            window.setTimeout(() => setAnchorFlash(false), 550);
          }),
          listen<PinMenuActionPayload>("crosslink://pin-action", (event) => {
            const a = actionsRef.current;
            if (!a) return;
            const { action, device_id } = event.payload;
            if (action === "copy") void a.copy();
            else if (action === "save") void a.save();
            else if (action === "rotate") void a.rotate();
            else if (action === "reset") void a.reset();
            else if (action === "move") void a.beam(device_id ?? null, true);
            else if (action === "mirror") void a.beam(device_id ?? null, false);
            else if (action === "close") a.close();
            else if (action === "close_all") a.closeAll();
          }),
        ]);
        if (!active) {
          uAnchor();
          uAction();
          return;
        }
        unlistenAnchorFn = uAnchor;
        unlistenActionFn = uAction;

        const res = await invoke<PinClientData>("get_pin_data", { pinId });
        if (!active) return;
        setData(res);
        setScale(res.scale);
        setOpacity(res.opacity);
        setCarryMode(res.carry_mode);
      } catch {
        // Ignore if window was closed or handed off mid-mount
      }
    };
    void init();

    return () => {
      active = false;
      if (unlistenAnchorFn) unlistenAnchorFn();
      if (unlistenActionFn) unlistenActionFn();
      if (hudTimerRef.current !== null) {
        window.clearTimeout(hudTimerRef.current);
      }
      if (wheelRafRef.current !== null) {
        window.cancelAnimationFrame(wheelRafRef.current);
      }
    };
  }, [pinId]);

  const handleClose = useCallback(() => {
    if (!pinId) return;
    invoke("close_pin", { pinId }).catch(() => {});
  }, [pinId]);

  const handleCloseAll = useCallback(() => {
    invoke("close_all_pins").catch(() => {});
  }, []);

  const handleCopy = useCallback(async () => {
    if (!pinId) return;
    try {
      await invoke("copy_pin_to_clipboard", { pinId });
      flashHud("已复制到剪贴板");
    } catch {
      flashHud("复制失败");
    }
  }, [flashHud, pinId]);

  const handleSave = useCallback(async () => {
    if (!pinId) return;
    try {
      const now = new Date();
      const pad = (n: number) => String(n).padStart(2, "0");
      const defaultName = `CrossLink_Pin_${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}_${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}.png`;
      const picked = await save({
        title: "保存悬浮贴图为 PNG",
        defaultPath: defaultName,
        filters: [{ name: "PNG 图片", extensions: ["png"] }],
      });
      if (!picked) return;
      await invoke("save_pin_to_disk", { pinId, savePath: picked });
      flashHud("已保存 PNG");
    } catch {
      flashHud("保存失败");
    }
  }, [flashHud, pinId]);

  const handleRotate90 = useCallback(async () => {
    if (!pinId || !data) return;
    try {
      const img = new Image();
      await new Promise<void>((resolve, reject) => {
        img.onload = () => resolve();
        img.onerror = () => reject(new Error("image load failed"));
        img.src = data.data_url;
      });
      const off = document.createElement("canvas");
      off.width = img.naturalHeight;
      off.height = img.naturalWidth;
      const ctx = off.getContext("2d");
      if (!ctx) return;
      ctx.translate(off.width / 2, off.height / 2);
      ctx.rotate(Math.PI / 2);
      ctx.drawImage(img, -img.naturalWidth / 2, -img.naturalHeight / 2);
      const newUrl = off.toDataURL("image/png");
      const pngBase64 = newUrl.replace(/^data:image\/png;base64,/, "");
      const newW = data.logical_height;
      const newH = data.logical_width;
      await invoke("update_pin_transform", {
        pinId,
        scale: scaleRef.current,
        opacity: opacityRef.current,
        logicalWidth: newW,
        logicalHeight: newH,
        pngBase64,
      });
      setData((prev) =>
        prev
          ? {
              ...prev,
              data_url: newUrl,
              logical_width: newW,
              logical_height: newH,
            }
          : prev
      );
      flashHud("已旋转 90°");
    } catch {
      flashHud("旋转失败");
    }
  }, [data, flashHud, pinId]);

  const handleResetTransform = useCallback(async () => {
    if (!pinId) return;
    setScale(1.0);
    setOpacity(1.0);
    await invoke("update_pin_transform", {
      pinId,
      scale: 1.0,
      opacity: 1.0,
      logicalWidth: null,
      logicalHeight: null,
      pngBase64: null,
    }).catch(() => {});
    flashHud("100% · 不透明");
  }, [flashHud, pinId]);

  const handleBeamToPeer = useCallback(
    async (targetDeviceId: string | null, closeLocal: boolean) => {
      if (!pinId) return;
      try {
        const name = await invoke<string>("beam_pin_to_peer", {
          pinId,
          targetDeviceId,
          closeLocal,
        });
        if (!closeLocal) {
          flashHud(`已镜像贴到 ${name}`);
        }
      } catch {
        flashHud("推送失败");
      }
    },
    [flashHud, pinId]
  );

  actionsRef.current = {
    copy: handleCopy,
    save: handleSave,
    rotate: handleRotate90,
    reset: handleResetTransform,
    beam: handleBeamToPeer,
    close: handleClose,
    closeAll: handleCloseAll,
  };

  // Keyboard shortcuts on focused Pin window
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        if (carryMode) {
          invoke("anchor_pin_carry", { pinId }).catch(() => {});
        } else {
          handleClose();
        }
        return;
      }
      if (carryMode && (e.key === "Enter" || e.code === "Space")) {
        e.preventDefault();
        invoke("anchor_pin_carry", { pinId }).catch(() => {});
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
        e.preventDefault();
        void handleCopy();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void handleSave();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [carryMode, handleClose, handleCopy, handleSave, pinId]);

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || !pinId) return;

    if (carryMode) {
      invoke("anchor_pin_carry", { pinId }).catch(() => {});
      return;
    }

    const w = Math.max(1, window.innerWidth);
    const h = Math.max(1, window.innerHeight);
    const offsetNormX = Math.max(0.05, Math.min(0.95, e.clientX / w));
    const offsetNormY = Math.max(0.05, Math.min(0.95, e.clientY / h));
    invoke("begin_pin_drag", {
      pinId,
      offsetNormX,
      offsetNormY,
      scale: scaleRef.current,
      opacity: opacityRef.current,
    }).catch(() => {});
  };

  const handlePointerUp = () => {
    if (!pinId) return;
    invoke("end_pin_drag", { pinId }).catch(() => {});
  };

  const scheduleTransformSync = useCallback(() => {
    if (!pinId || wheelRafRef.current !== null) return;
    wheelRafRef.current = window.requestAnimationFrame(() => {
      wheelRafRef.current = null;
      invoke("update_pin_transform", {
        pinId,
        scale: scaleRef.current,
        opacity: opacityRef.current,
        logicalWidth: null,
        logicalHeight: null,
        pngBase64: null,
      }).catch(() => {});
    });
  }, [pinId]);

  const handleWheel = (e: React.WheelEvent<HTMLDivElement>) => {
    e.preventDefault();
    if (!pinId) return;
    const dir = e.deltaY < 0 ? 1 : -1;

    if (e.ctrlKey || e.metaKey || e.shiftKey) {
      const nextOp = Math.max(
        0.2,
        Math.min(1.0, Number((opacityRef.current + dir * 0.08).toFixed(2)))
      );
      opacityRef.current = nextOp;
      setOpacity(nextOp);
      flashHud(`透明度 ${Math.round(nextOp * 100)}%`);
      scheduleTransformSync();
    } else {
      const factor = dir > 0 ? 1.1 : 1 / 1.1;
      const nextScale = Math.max(
        0.25,
        Math.min(4.0, Number((scaleRef.current * factor).toFixed(3)))
      );
      scaleRef.current = nextScale;
      setScale(nextScale);
      flashHud(`${Math.round(nextScale * 100)}%`);
      scheduleTransformSync();
    }
  };

  const peers = data?.peers ?? [];

  return (
    <div
      className="pin-root"
      style={{
        cursor: carryMode ? "grabbing" : "grab",
        boxShadow: carryMode
          ? "inset 0 0 0 2px #ea4c1d"
          : anchorFlash
            ? "inset 0 0 0 2.5px #10b981"
            : hovered
              ? "inset 0 0 0 1.5px rgba(234, 76, 29, 0.85)"
              : "inset 0 0 0 1px rgba(255, 255, 255, 0.22)",
      }}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onPointerDown={handlePointerDown}
      onPointerUp={handlePointerUp}
      onDoubleClick={(e) => {
        e.stopPropagation();
        if (!carryMode) handleClose();
      }}
      onWheel={handleWheel}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        if (!pinId) return;
        if (carryMode) {
          invoke("anchor_pin_carry", { pinId }).catch(() => {});
          return;
        }
        invoke("show_pin_context_menu", { pinId }).catch(() => {});
      }}
    >
      {data?.data_url ? (
        <img
          src={data.data_url}
          alt="CrossLink Sticky Pin"
          draggable={false}
          className="pin-img"
          style={{ opacity }}
        />
      ) : (
        <div className="pin-loading">加载贴图中...</div>
      )}

      {/* Cross-screen carry mode badge */}
      {carryMode && (
        <div className="pin-carry-pill">
          <span className="snip-hint-dot" style={{ width: 6, height: 6 }} />
          <span>松开鼠标或轻点放置贴图</span>
        </div>
      )}

      {/* Brief zoom/opacity/toast HUD */}
      {hudText && !carryMode && <div className="pin-hud-pill">{hudText}</div>}

      {/* Hover mini-toolbar (top-right) */}
      {hovered && !carryMode && (
        <div
          className="pin-hover-bar"
          onPointerDown={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          {peers.length > 0 && (
            <button
              type="button"
              title={
                peers.length === 1
                  ? `一键推到 ${peers[0].device_name}（也可直接拖过屏幕边缘）`
                  : "推送贴图到对端设备"
              }
              onClick={() => {
                if (peers.length === 1) {
                  void handleBeamToPeer(peers[0].device_id, true);
                } else {
                  invoke("show_pin_peer_menu", { pinId }).catch(() => {});
                }
              }}
              className="pin-mini-btn peer"
            >
              <Send size={13} />
            </button>
          )}
          <button
            type="button"
            title="复制图片 (Ctrl+C)"
            onClick={() => void handleCopy()}
            className="pin-mini-btn"
          >
            <Copy size={13} />
          </button>
          <button
            type="button"
            title="顺时针旋转 90°"
            onClick={() => void handleRotate90()}
            className="pin-mini-btn"
          >
            <RotateCw size={13} />
          </button>
          <button
            type="button"
            title="保存为 PNG (Ctrl+S)"
            onClick={() => void handleSave()}
            className="pin-mini-btn"
          >
            <Download size={13} />
          </button>
          <button
            type="button"
            title="关闭贴图 (双击 / Esc)"
            onClick={handleClose}
            className="pin-mini-btn close"
          >
            <X size={13} />
          </button>
        </div>
      )}

      {/* Bottom-left subtle drag-across-edge hint on hover */}
      {hovered && !carryMode && peers.length > 0 && window.innerWidth >= 190 && window.innerHeight >= 76 && (
        <div className="pin-edge-hint">拖至屏幕边缘跨机展示 · 滚轮缩放</div>
      )}
    </div>
  );
};
