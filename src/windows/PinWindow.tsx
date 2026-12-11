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
  const [ctxMenu, setCtxMenu] = useState<{ x: number; y: number } | null>(null);
  const [peerPopover, setPeerPopover] = useState<boolean>(false);

  const hudTimerRef = useRef<number | null>(null);
  const wheelRafRef = useRef<number | null>(null);
  const scaleRef = useRef(scale);
  const opacityRef = useRef(opacity);
  scaleRef.current = scale;
  opacityRef.current = opacity;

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

  // Load Pin data from Tauri backend
  useEffect(() => {
    if (!pinId) return;
    let active = true;
    invoke<PinClientData>("get_pin_data", { pinId })
      .then((res) => {
        if (!active) return;
        setData(res);
        setScale(res.scale);
        setOpacity(res.opacity);
        setCarryMode(res.carry_mode);
      })
      .catch(() => {});

    const unlistenPromise = listen("crosslink://pin-anchored", () => {
      setCarryMode(false);
      setAnchorFlash(true);
      window.setTimeout(() => setAnchorFlash(false), 550);
    });

    return () => {
      active = false;
      unlistenPromise.then((u) => u()).catch(() => {});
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
    setCtxMenu(null);
    try {
      await invoke("copy_pin_to_clipboard", { pinId });
      flashHud("已复制到剪贴板");
    } catch {
      flashHud("复制失败");
    }
  }, [flashHud, pinId]);

  const handleSave = useCallback(async () => {
    if (!pinId) return;
    setCtxMenu(null);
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
    setCtxMenu(null);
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
    setCtxMenu(null);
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
      setCtxMenu(null);
      setPeerPopover(false);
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

  // Keyboard shortcuts on focused Pin window
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        if (ctxMenu) {
          setCtxMenu(null);
        } else if (carryMode) {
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
  }, [carryMode, ctxMenu, handleClose, handleCopy, handleSave, pinId]);

  const handlePointerDown = (e: React.PointerEvent<HTMLDivElement>) => {
    if (ctxMenu) setCtxMenu(null);
    if (peerPopover) setPeerPopover(false);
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
      onPointerLeave={() => {
        setHovered(false);
        setPeerPopover(false);
      }}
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
        const menuW = 196;
        const menuH = 260;
        const x = Math.max(4, Math.min(e.clientX, window.innerWidth - menuW - 4));
        const y = Math.max(4, Math.min(e.clientY, window.innerHeight - menuH - 4));
        setCtxMenu({ x, y });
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
      {hovered && !carryMode && !ctxMenu && (
        <div
          className="pin-hover-bar"
          onPointerDown={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          {peers.length > 0 && (
            <div style={{ position: "relative" }}>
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
                    setPeerPopover((v) => !v);
                  }
                }}
                className="pin-mini-btn peer"
              >
                <Send size={13} />
              </button>
              {peerPopover && peers.length > 1 && (
                <div className="snip-popover" style={{ top: 28, minWidth: 140 }}>
                  {peers.map((p) => (
                    <button
                      key={p.device_id}
                      type="button"
                      onClick={() => void handleBeamToPeer(p.device_id, true)}
                      className="snip-popover-item"
                    >
                      <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                        {p.device_name}
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </div>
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
      {hovered && !carryMode && !ctxMenu && peers.length > 0 && window.innerWidth >= 190 && (
        <div className="pin-edge-hint">拖至屏幕边缘跨机展示 · 滚轮缩放</div>
      )}

      {/* Right-click context menu */}
      {ctxMenu && (
        <div
          className="pin-ctx-menu"
          style={{ left: ctxMenu.x, top: ctxMenu.y }}
          onPointerDown={(e) => e.stopPropagation()}
          onDoubleClick={(e) => e.stopPropagation()}
        >
          <button type="button" onClick={() => void handleCopy()} className="pin-ctx-item">
            <span>复制图片</span>
            <span className="pin-ctx-kbd">Ctrl+C</span>
          </button>
          <button type="button" onClick={() => void handleSave()} className="pin-ctx-item">
            <span>另存为 PNG...</span>
            <span className="pin-ctx-kbd">Ctrl+S</span>
          </button>
          <button type="button" onClick={() => void handleRotate90()} className="pin-ctx-item">
            <span>顺时针旋转 90°</span>
          </button>
          <button
            type="button"
            onClick={() => void handleResetTransform()}
            className="pin-ctx-item"
          >
            <span>还原 100% 尺寸</span>
          </button>

          {peers.length > 0 && (
            <>
              <div className="pin-ctx-sep" />
              {peers.map((p) => (
                <React.Fragment key={p.device_id}>
                  <button
                    type="button"
                    onClick={() => void handleBeamToPeer(p.device_id, true)}
                    className="pin-ctx-item peer"
                  >
                    <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                      移至 {p.device_name}
                    </span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleBeamToPeer(p.device_id, false)}
                    className="pin-ctx-item mirror"
                  >
                    <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                      镜像复制到 {p.device_name}
                    </span>
                  </button>
                </React.Fragment>
              ))}
            </>
          )}

          <div className="pin-ctx-sep" />
          <button type="button" onClick={handleClose} className="pin-ctx-item danger">
            <span>关闭此贴图</span>
            <span className="pin-ctx-kbd">Esc</span>
          </button>
          <button type="button" onClick={handleCloseAll} className="pin-ctx-item">
            <span style={{ opacity: 0.72 }}>关闭全部贴图</span>
          </button>
        </div>
      )}
    </div>
  );
};
