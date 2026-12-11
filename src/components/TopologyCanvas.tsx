import React, { useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { motion } from "framer-motion";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Eye,
  GripHorizontal,
  Headphones,
  MonitorUp,
  PictureInPicture2,
  Send,
  SlidersHorizontal,
  Sparkles,
  Unplug,
  Wifi,
  Zap,
} from "lucide-react";
import { EngineSnapshot, ScreenFrameEvent, TopologyDeviceSnapshot } from "../types";

interface Props {
  snapshot: EngineSnapshot;
  onMovePeer: (deviceId: string, x: number, y: number) => void;
  onDisconnectPeer: (deviceId: string) => void;
  onSendFilesToPeer: (deviceId: string) => void;
  onConfigurePeer: (deviceId: string) => void;
  onOpenPip: (deviceId: string, deviceName: string) => void;
  onToggleSidecar: (deviceId: string) => void;
  onToggleLivePeek: (enabled: boolean) => void;
}

const COLS = [-2, -1, 0, 1, 2];
const ROWS = [-1, 0, 1];

interface DragState {
  device: TopologyDeviceSnapshot;
  startX: number;
  startY: number;
  x: number;
  y: number;
  moved: boolean;
}

function osLabel(os: string): string {
  switch (os) {
    case "windows":
      return "WIN";
    case "macos":
      return "MAC";
    case "linux":
      return "LNX";
    default:
      return "SYS";
  }
}

function cellCenterPercent(x: number, y: number): { cx: number; cy: number } {
  const colIdx = COLS.indexOf(x);
  const rowIdx = ROWS.indexOf(y);
  return {
    cx: ((colIdx + 0.5) / COLS.length) * 100,
    cy: ((rowIdx + 0.5) / ROWS.length) * 100,
  };
}

export const TopologyCanvas: React.FC<Props> = ({
  snapshot,
  onMovePeer,
  onDisconnectPeer,
  onSendFilesToPeer,
  onConfigurePeer,
  onOpenPip,
  onToggleSidecar,
  onToggleLivePeek,
}) => {
  const [drag, setDrag] = useState<DragState | null>(null);
  const [hoverCell, setHoverCell] = useState<{ x: number; y: number } | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [liveThumbs, setLiveThumbs] = useState<Record<string, string>>({});

  const [demoMode, setDemoMode] = useState(false);
  const [demoDevices, setDemoDevices] = useState<TopologyDeviceSnapshot[]>([]);
  const [demoFocusId, setDemoFocusId] = useState<string>("");

  // Listen to live OLED screen thumbnails when Live OLED Peek is enabled (skip updates while hidden)
  useEffect(() => {
    if (!snapshot.config.live_oled_peek_enabled) {
      setLiveThumbs({});
      return;
    }
    const unlisten = listen<ScreenFrameEvent>("crosslink://screen-frame", (event) => {
      if (document.hidden) return;
      if (event.payload.quality === "oledthumb" || event.payload.quality === "piplive") {
        setLiveThumbs((prev) => ({
          ...prev,
          [event.payload.device_id]: event.payload.data_url,
        }));
      }
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, [snapshot.config.live_oled_peek_enabled]);

  // Prune stale thumbnail strings for disconnected peers so WebView heap never accumulates them.
  useEffect(() => {
    const activeIds = new Set(snapshot.peers.map((p) => p.device_id));
    setLiveThumbs((prev) => {
      const keys = Object.keys(prev);
      if (keys.every((k) => activeIds.has(k))) return prev;
      const next: Record<string, string> = {};
      for (const k of keys) {
        if (activeIds.has(k)) next[k] = prev[k];
      }
      return next;
    });
  }, [snapshot.peers]);

  const hasRealPeers = snapshot.topology_devices.length > 1;
  const isShowingDemo = !hasRealPeers && demoMode;

  const toggleDemo = () => {
    if (!demoMode) {
      const localDev: TopologyDeviceSnapshot = snapshot.topology_devices[0] ?? {
        device_id: snapshot.local_device_id,
        device_name: snapshot.local_device_name,
        os: snapshot.local_os,
        ip: snapshot.local_ip,
        fingerprint: snapshot.local_fingerprint,
        screen: snapshot.local_screen,
        grid_x: 0,
        grid_y: 0,
        is_host: true,
        rtt_ms: null,
      };
      setDemoDevices([
        { ...localDev, grid_x: 0, grid_y: 0, is_host: true },
        {
          device_id: "__demo_mac__",
          device_name: "MacBook Pro 16",
          os: "macos",
          ip: "192.168.1.42",
          fingerprint: "DEMO-MAC1-9A2F",
          screen: {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 3456,
            virtual_height: 2234,
            monitors: [],
          },
          grid_x: 1,
          grid_y: 0,
          is_host: false,
          rtt_ms: 1,
        },
        {
          device_id: "__demo_linux__",
          device_name: "Ubuntu Studio",
          os: "linux",
          ip: "192.168.1.88",
          fingerprint: "DEMO-LNX2-7C4E",
          screen: {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 2560,
            virtual_height: 1440,
            monitors: [],
          },
          grid_x: -1,
          grid_y: 0,
          is_host: false,
          rtt_ms: 2,
        },
      ]);
      setDemoFocusId(localDev.device_id);
      setDemoMode(true);
    } else {
      setDemoMode(false);
    }
    setSelectedId(null);
  };

  const devices: TopologyDeviceSnapshot[] = isShowingDemo
    ? demoDevices
    : snapshot.topology_devices.length > 0
    ? snapshot.topology_devices
    : [
        {
          device_id: snapshot.local_device_id,
          device_name: snapshot.local_device_name,
          os: snapshot.local_os,
          ip: snapshot.local_ip,
          fingerprint: snapshot.local_fingerprint,
          screen: snapshot.local_screen,
          grid_x: 0,
          grid_y: 0,
          is_host: snapshot.role !== "client",
          rtt_ms: null,
        },
      ];

  const activeFocusId = isShowingDemo ? demoFocusId : snapshot.active_focus_device_id;

  const moveDeviceTo = (deviceId: string, tx: number, ty: number) => {
    const moving = devices.find((d) => d.device_id === deviceId);
    if (!moving || (moving.grid_x === tx && moving.grid_y === ty)) return;

    if (isShowingDemo) {
      setDemoDevices((prev) => {
        const cur = prev.find((d) => d.device_id === deviceId);
        if (!cur) return prev;
        const occupant = prev.find(
          (d) => d.device_id !== deviceId && d.grid_x === tx && d.grid_y === ty
        );
        return prev.map((d) => {
          if (d.device_id === deviceId) return { ...d, grid_x: tx, grid_y: ty };
          if (occupant && d.device_id === occupant.device_id) {
            return { ...d, grid_x: cur.grid_x, grid_y: cur.grid_y };
          }
          return d;
        });
      });
      return;
    }

    onMovePeer(deviceId, tx, ty);
  };

  // Pure Pointer-Event drag engine (100% immune to Tauri native file dragDropEnabled conflicts!)
  useEffect(() => {
    if (!drag) return;

    const findSlotUnderPointer = (clientX: number, clientY: number) => {
      const els = document.elementsFromPoint(clientX, clientY);
      for (const el of els) {
        const slot = (el as HTMLElement).closest?.("[data-grid-x]") as HTMLElement | null;
        if (slot) {
          const gx = Number(slot.dataset.gridX);
          const gy = Number(slot.dataset.gridY);
          if (!Number.isNaN(gx) && !Number.isNaN(gy)) {
            return { x: gx, y: gy };
          }
        }
      }
      return null;
    };

    const handleMove = (e: PointerEvent) => {
      const dist = Math.hypot(e.clientX - drag.startX, e.clientY - drag.startY);
      const moved = drag.moved || dist > 6;
      setDrag((prev) => (prev ? { ...prev, x: e.clientX, y: e.clientY, moved } : null));
      if (moved) {
        setHoverCell(findSlotUnderPointer(e.clientX, e.clientY));
      }
    };

    const handleUp = (e: PointerEvent) => {
      if (drag.moved) {
        const target = findSlotUnderPointer(e.clientX, e.clientY);
        if (target) {
          moveDeviceTo(drag.device.device_id, target.x, target.y);
        }
        setSelectedId(null);
      } else {
        // Short click: in Demo mode cycle focus; in real mode select/swap for 1-click placement
        if (isShowingDemo) {
          setDemoFocusId(drag.device.device_id);
        } else if (selectedId && selectedId !== drag.device.device_id) {
          moveDeviceTo(selectedId, drag.device.grid_x, drag.device.grid_y);
          setSelectedId(null);
        } else {
          setSelectedId((prev) =>
            prev === drag.device.device_id ? null : drag.device.device_id
          );
        }
      }
      setDrag(null);
      setHoverCell(null);
    };

    window.addEventListener("pointermove", handleMove);
    window.addEventListener("pointerup", handleUp);
    window.addEventListener("pointercancel", handleUp);
    return () => {
      window.removeEventListener("pointermove", handleMove);
      window.removeEventListener("pointerup", handleUp);
      window.removeEventListener("pointercancel", handleUp);
    };
  }, [drag, isShowingDemo, selectedId, devices]);

  const deviceAt = (x: number, y: number): TopologyDeviceSnapshot | undefined =>
    devices.find((d) => d.grid_x === x && d.grid_y === y);

  const hostDevice = devices.find((d) => d.is_host) ?? devices[0];

  const beams = useMemo(() => {
    const list: Array<{
      key: string;
      x1: number;
      y1: number;
      x2: number;
      y2: number;
      active: boolean;
    }> = [];

    for (let i = 0; i < devices.length; i++) {
      for (let j = i + 1; j < devices.length; j++) {
        const a = devices[i];
        const b = devices[j];
        if (Math.abs(a.grid_x - b.grid_x) + Math.abs(a.grid_y - b.grid_y) === 1) {
          const p1 = cellCenterPercent(a.grid_x, a.grid_y);
          const p2 = cellCenterPercent(b.grid_x, b.grid_y);
          list.push({
            key: `${a.device_id}-${b.device_id}`,
            x1: p1.cx,
            y1: p1.cy,
            x2: p2.cx,
            y2: p2.cy,
            active: a.device_id === activeFocusId || b.device_id === activeFocusId,
          });
        }
      }
    }
    return list;
  }, [devices, activeFocusId]);

  const activeFocusLabel =
    devices.find((d) => d.device_id === activeFocusId)?.device_name ??
    snapshot.active_focus_device_name;

  const isInteracting = Boolean(drag?.moved || selectedId);

  return (
    <motion.section
      initial={{ opacity: 0, y: 12 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.36, ease: [0.22, 1, 0.36, 1] }}
      className="oled-chassis-frame"
    >
      <div className="oled-bezel-bar">
        <div>
          <div className="panel-eyebrow">SPATIAL MATRIX // 5×3 DISPLAY BAY</div>
          <div style={{ fontSize: 13.5, fontWeight: 700, color: "var(--ink-primary)" }}>
            虚拟多屏空间拓扑仪
            <span
              style={{
                fontWeight: 500,
                fontSize: 11.5,
                color: "var(--ink-secondary)",
                marginLeft: 8,
              }}
            >
              {isShowingDemo
                ? "演示模式：按住任意屏幕直接拖动换位，轻点可切换焦点"
                : selectedId
                ? "已选中设备：点击任意空格或另一台设备即可移动/互换位置"
                : "主控/被控均可拖动排布 · 拖文件触碰连通边缘即可直接跨屏拖放"}
            </span>
          </div>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", justifyContent: "flex-end" }}>
          {!hasRealPeers && (
            <button
              className={`key-btn key-btn-sm ${demoMode ? "key-btn-orange" : ""}`}
              onClick={toggleDemo}
            >
              <Sparkles size={12.5} />
              {demoMode ? "退出演示" : "演示多屏"}
            </button>
          )}
          {hasRealPeers && snapshot.role === "host" && (
            <button
              className={`key-btn key-btn-sm ${
                snapshot.config.live_oled_peek_enabled ? "key-btn-orange" : ""
              }`}
              title="在 OLED 拓扑屏幕上实时显示对端低帧率桌面缩略图"
              onClick={() => onToggleLivePeek(!snapshot.config.live_oled_peek_enabled)}
            >
              <Eye size={12} />
              LIVE PEEK
            </button>
          )}
          {snapshot.audio_bridge_active && (
            <span className="tag-chip ok" title="局域网音频聚合已开启：多机声音实时混音输出">
              <Headphones size={11} /> AUDIO MIX
            </span>
          )}
          {snapshot.sidecar_active_peer_id && (
            <span className="tag-chip orange" title="跨系统随航副屏已激活">
              <MonitorUp size={11} /> SIDECAR
            </span>
          )}
          {snapshot.udp_fast_lane_active ? (
            <span
              className="tag-chip ok"
              title="加密 UDP Fast-Lane 已激活：250Hz 零首帧微聚合 + WMM 高优队列 + 90ms Wi-Fi 抗休眠保活"
            >
              <Zap size={11} /> UDP
            </span>
          ) : hasRealPeers ? (
            <span
              className="tag-chip orange"
              title="UDP 24800 快车道未打通（当前走 TCP 回退，Wi-Fi 丢包时易出现 200ms 延迟毛刺）。请在主控端防火墙放行 UDP 24800 端口"
            >
              <Wifi size={11} /> TCP 回退
            </span>
          ) : null}
          <span className="tag-chip ok">FOCUS · {activeFocusLabel}</span>
        </div>
      </div>

      {/* Recessed Pitch-Black OLED Screen */}
      <div className="oled-screen">
        <div className="oled-grid" />
        <div className="oled-crosshair-h" />
        <div className="oled-crosshair-v" />

        <span className="oled-corner" style={{ top: 9, left: 13 }}>
          CHACHA20-AEAD // {snapshot.local_ip}:{snapshot.config.port}
        </span>
        <span className="oled-corner" style={{ top: 9, right: 13 }}>
          {snapshot.role === "host"
            ? snapshot.udp_fast_lane_active
              ? "TX: UDP FAST-LANE"
              : "TX: HOST ACTIVE"
            : snapshot.role === "client"
            ? snapshot.udp_fast_lane_active
              ? "RX: UDP FAST-LANE"
              : "RX: CLIENT SYNCED"
            : "STANDBY"}
        </span>
        <span className="oled-corner" style={{ bottom: 8, left: 13 }}>
          LOCAL · {snapshot.local_screen.virtual_width}×{snapshot.local_screen.virtual_height}
        </span>
        <span className="oled-corner" style={{ bottom: 8, right: 13 }}>
          FAILSAFE: CTRL+ALT+ESC
        </span>

        {devices.length <= 1 && (
          <div className="oled-radar">
            <div className="oled-radar-ring" />
            <div className="oled-radar-ring" />
            <div className="oled-radar-ring" />
          </div>
        )}

        <svg className="oled-beam-svg" viewBox="0 0 100 100" preserveAspectRatio="none">
          {beams.map((b) => (
            <g key={b.key}>
              <line
                x1={b.x1}
                y1={b.y1}
                x2={b.x2}
                y2={b.y2}
                className="trace-base"
                vectorEffect="non-scaling-stroke"
              />
              <line
                x1={b.x1}
                y1={b.y1}
                x2={b.x2}
                y2={b.y2}
                className={`trace-pulse ${b.active ? "active" : ""}`}
                vectorEffect="non-scaling-stroke"
              />
            </g>
          ))}
        </svg>

        <div className="oled-stage-grid">
          {ROWS.map((y) =>
            COLS.map((x) => {
              const key = `${x},${y}`;
              const dev = deviceAt(x, y);
              const dxHost = hostDevice ? x - hostDevice.grid_x : x;
              const dyHost = hostDevice ? y - hostDevice.grid_y : y;
              const isNeighborOfHost = Math.abs(dxHost) + Math.abs(dyHost) === 1;

              const isHover = hoverCell?.x === x && hoverCell?.y === y;
              const isBeingDragged = Boolean(drag?.moved && drag.device.device_id === dev?.device_id);
              const isSelected = Boolean(dev && selectedId === dev.device_id);
              const peerInfo = dev
                ? snapshot.peers.find((p) => p.device_id === dev.device_id)
                : undefined;
              const liveThumb =
                dev && snapshot.config.live_oled_peek_enabled
                  ? liveThumbs[dev.device_id]
                  : undefined;
              const isSidecarTarget = Boolean(
                dev && snapshot.sidecar_active_peer_id === dev.device_id
              );

              const slotCls = [
                "oled-slot",
                !dev && isNeighborOfHost ? "neighbor-empty" : "",
                !dev && isInteracting ? "drag-ready" : "",
                isHover ? "drop-over" : "",
              ]
                .filter(Boolean)
                .join(" ");

              return (
                <div
                  key={key}
                  data-grid-x={x}
                  data-grid-y={y}
                  className={slotCls}
                  onClick={() => {
                    if (!dev && selectedId) {
                      moveDeviceTo(selectedId, x, y);
                      setSelectedId(null);
                    }
                  }}
                >
                  {dev ? (
                    <motion.div
                      layout
                      layoutId={`oled-dev-${dev.device_id}`}
                      transition={{ type: "spring", stiffness: 400, damping: 30 }}
                      style={{
                        width: "100%",
                        height: "100%",
                        opacity: isBeingDragged ? 0.28 : 1,
                      }}
                    >
                      <div
                        className="display-unit"
                        style={{ touchAction: "none" }}
                        onPointerDown={(e) => {
                          if (e.button !== 0) return;
                          if ((e.target as HTMLElement).closest("button")) return;
                          e.preventDefault();
                          setDrag({
                            device: dev,
                            startX: e.clientX,
                            startY: e.clientY,
                            x: e.clientX,
                            y: e.clientY,
                            moved: false,
                          });
                        }}
                      >
                        <div
                          className={`display-chassis ${dev.is_host ? "host-unit" : ""} ${
                            dev.device_id === activeFocusId ? "focused-unit" : ""
                          } ${isSelected ? "selected-unit" : ""}`}
                        >
                          {liveThumb && (
                            <>
                              <img className="display-live-bg" src={liveThumb} alt="" />
                              <div className="display-live-scrim" />
                            </>
                          )}
                          <div className="unit-row" style={{ position: "relative", zIndex: 1 }}>
                            <span
                              className="unit-title"
                              title={dev.device_name}
                              style={{ display: "inline-flex", alignItems: "center", gap: 4 }}
                            >
                              <GripHorizontal size={11} style={{ opacity: 0.45, flexShrink: 0 }} />
                              <span
                                style={{
                                  overflow: "hidden",
                                  textOverflow: "ellipsis",
                                  whiteSpace: "nowrap",
                                }}
                              >
                                {dev.device_name}
                              </span>
                            </span>
                            {dev.device_id === snapshot.local_device_id ? (
                              <span className="oled-pill orange">
                                {dev.is_host ? "主控·本机" : "被控·本机"}
                              </span>
                            ) : dev.is_host ? (
                              <span className="oled-pill orange">主控端</span>
                            ) : (
                              <span className="oled-pill">{osLabel(dev.os)}</span>
                            )}
                          </div>

                          <div
                            className="unit-row unit-meta"
                            style={{ position: "relative", zIndex: 1 }}
                          >
                            <span>
                              {osLabel(dev.os)} · {dev.screen.virtual_width}×
                              {dev.screen.virtual_height}
                            </span>
                            {!dev.is_host && dev.rtt_ms != null && (() => {
                              const isUdp = peerInfo
                                ? peerInfo.udp_fast_lane_active
                                : snapshot.udp_fast_lane_active;
                              const rttColor =
                                dev.rtt_ms <= 25
                                  ? "#22c55e"
                                  : dev.rtt_ms <= 80
                                  ? "#f59e0b"
                                  : "#ef4444";
                              return (
                                <span
                                  style={{
                                    display: "inline-flex",
                                    alignItems: "center",
                                    gap: 3,
                                    color: rttColor,
                                    fontWeight: 600,
                                  }}
                                  title={
                                    isUdp
                                      ? `加密 UDP 快车道实时往返延迟 ${dev.rtt_ms}ms`
                                      : `当前走 TCP 回退通道（延迟 ${dev.rtt_ms}ms），请检查主控端防火墙是否放行 UDP ${snapshot.config.port}`
                                  }
                                >
                                  {isUdp ? (
                                    <Zap size={9.5} color={rttColor} />
                                  ) : (
                                    <Wifi size={10} color={rttColor} />
                                  )}
                                  {isUdp ? "UDP" : "TCP"} {dev.rtt_ms}ms
                                </span>
                              );
                            })()}
                          </div>

                          <div className="unit-row" style={{ position: "relative", zIndex: 1 }}>
                            {dev.device_id === activeFocusId ? (
                              <span className="oled-pill green">FOCUS</span>
                            ) : peerInfo && !peerInfo.inject_ready ? (
                              <span
                                className="oled-pill orange"
                                title="该设备尚未授予辅助功能权限，已临时保护主控光标不切入"
                              >
                                需授权
                              </span>
                            ) : (
                              <span className="unit-meta">{dev.ip}</span>
                            )}

                            {!isShowingDemo &&
                              snapshot.role === "host" &&
                              dev.device_id !== snapshot.local_device_id && (
                                <div style={{ display: "flex", gap: 3 }}>
                                  <button
                                    className="oled-mini-btn"
                                    title="灵敏度 / 滚轮 / 独立混音控制"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onConfigurePeer(dev.device_id);
                                    }}
                                  >
                                    <SlidersHorizontal size={9.5} />
                                  </button>
                                  <button
                                    className="oled-mini-btn"
                                    title="开启画中画实时监控 (PiP)"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onOpenPip(dev.device_id, dev.device_name);
                                    }}
                                  >
                                    <PictureInPicture2 size={9.5} />
                                  </button>
                                  <button
                                    className={`oled-mini-btn ${isSidecarTarget ? "active" : ""}`}
                                    title={
                                      isSidecarTarget
                                        ? "关闭跨系统随航副屏 (Sidecar)"
                                        : "将此设备作为跨系统随航副屏 (Sidecar)"
                                    }
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onToggleSidecar(dev.device_id);
                                    }}
                                  >
                                    <MonitorUp size={9.5} />
                                  </button>
                                  <button
                                    className="oled-mini-btn"
                                    title="发送文件"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onSendFilesToPeer(dev.device_id);
                                    }}
                                  >
                                    <Send size={9.5} />
                                  </button>
                                  <button
                                    className="oled-mini-btn danger"
                                    title="断开"
                                    onClick={(e) => {
                                      e.stopPropagation();
                                      onDisconnectPeer(dev.device_id);
                                    }}
                                  >
                                    <Unplug size={9.5} />
                                  </button>
                                </div>
                              )}
                          </div>

                          {peerInfo?.audio_streaming && (
                            <div className="display-vu-track">
                              <div
                                className="display-vu-fill"
                                style={{
                                  width: `${Math.min(100, Math.round(peerInfo.audio_level * 100))}%`,
                                }}
                              />
                            </div>
                          )}
                        </div>
                        <div className="display-foot-stem" />
                        <div className="display-foot-base" />
                      </div>
                    </motion.div>
                  ) : (
                    (isNeighborOfHost || isInteracting) && (
                      <div className="oled-slot-label">
                        {dxHost === -1 && dyHost === 0 && (
                          <>
                            <ArrowLeft size={12} />
                            <span>LEFT</span>
                          </>
                        )}
                        {dxHost === 1 && dyHost === 0 && (
                          <>
                            <ArrowRight size={12} />
                            <span>RIGHT</span>
                          </>
                        )}
                        {dxHost === 0 && dyHost === -1 && (
                          <>
                            <ArrowUp size={12} />
                            <span>TOP</span>
                          </>
                        )}
                        {dxHost === 0 && dyHost === 1 && (
                          <>
                            <ArrowDown size={12} />
                            <span>BOTTOM</span>
                          </>
                        )}
                        {!isNeighborOfHost && isInteracting && <span>MOVE HERE</span>}
                      </div>
                    )
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>

      {/* Live Pointer-Tracking Floating Ghost Tile */}
      {drag?.moved && (
        <div
          className="drag-ghost-tile"
          style={{
            left: drag.x,
            top: drag.y,
          }}
        >
          <div className="unit-row">
            <span className="unit-title">{drag.device.device_name}</span>
            <span className="oled-pill orange">
              {drag.device.is_host ? "主控" : osLabel(drag.device.os)}
            </span>
          </div>
          <div className="unit-meta" style={{ marginTop: 6 }}>
            松开以吸附到高亮格位
          </div>
        </div>
      )}
    </motion.section>
  );
};
