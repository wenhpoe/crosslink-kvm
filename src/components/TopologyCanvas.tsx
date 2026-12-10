import React, { useMemo, useState } from "react";
import { motion } from "framer-motion";
import {
  ArrowDown,
  ArrowLeft,
  ArrowRight,
  ArrowUp,
  Send,
  Sparkles,
  Unplug,
  Wifi,
} from "lucide-react";
import { ConnectedPeerInfo, EngineSnapshot } from "../types";

interface Props {
  snapshot: EngineSnapshot;
  onMovePeer: (deviceId: string, x: number, y: number) => void;
  onDisconnectPeer: (deviceId: string) => void;
  onSendFilesToPeer: (deviceId: string) => void;
}

const COLS = [-2, -1, 0, 1, 2];
const ROWS = [-1, 0, 1];

const DEMO_PEERS_INITIAL: ConnectedPeerInfo[] = [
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
    grid_pos: { x: 1, y: 0 },
    rtt_ms: 1,
    has_bulk_channel: true,
    is_focused: false,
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
    grid_pos: { x: -1, y: 0 },
    rtt_ms: 2,
    has_bulk_channel: true,
    is_focused: false,
  },
];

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
}) => {
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [hoverCell, setHoverCell] = useState<string | null>(null);
  const [demoMode, setDemoMode] = useState(false);
  const [demoPeers, setDemoPeers] = useState<ConnectedPeerInfo[]>(DEMO_PEERS_INITIAL);
  const [demoFocusId, setDemoFocusId] = useState<string>("__host__");

  const activePeers =
    snapshot.peers.length > 0 ? snapshot.peers : demoMode ? demoPeers : [];
  const isShowingDemo = snapshot.peers.length === 0 && demoMode;

  const peerAt = (x: number, y: number): ConnectedPeerInfo | undefined =>
    activePeers.find((p) => p.grid_pos.x === x && p.grid_pos.y === y);

  const hostIsFocused = isShowingDemo
    ? demoFocusId === "__host__"
    : snapshot.role === "host" &&
      snapshot.active_focus_device_id === snapshot.local_device_id;

  const handleDropOnCell = (deviceId: string, x: number, y: number) => {
    if (x === 0 && y === 0) return;
    if (isShowingDemo) {
      setDemoPeers((prev) => {
        const current = prev.find((p) => p.device_id === deviceId);
        if (!current) return prev;
        const occupant = prev.find(
          (p) => p.device_id !== deviceId && p.grid_pos.x === x && p.grid_pos.y === y
        );
        return prev.map((p) => {
          if (p.device_id === deviceId) return { ...p, grid_pos: { x, y } };
          if (occupant && p.device_id === occupant.device_id) {
            return { ...p, grid_pos: current.grid_pos };
          }
          return p;
        });
      });
      return;
    }
    onMovePeer(deviceId, x, y);
  };

  const beams = useMemo(() => {
    const nodes = [
      { id: "__host__", x: 0, y: 0, focused: hostIsFocused },
      ...activePeers.map((p) => ({
        id: p.device_id,
        x: p.grid_pos.x,
        y: p.grid_pos.y,
        focused: isShowingDemo ? demoFocusId === p.device_id : p.is_focused,
      })),
    ];

    const list: Array<{
      key: string;
      x1: number;
      y1: number;
      x2: number;
      y2: number;
      active: boolean;
    }> = [];

    for (let i = 0; i < nodes.length; i++) {
      for (let j = i + 1; j < nodes.length; j++) {
        const a = nodes[i];
        const b = nodes[j];
        if (Math.abs(a.x - b.x) + Math.abs(a.y - b.y) === 1) {
          const p1 = cellCenterPercent(a.x, a.y);
          const p2 = cellCenterPercent(b.x, b.y);
          list.push({
            key: `${a.id}-${b.id}`,
            x1: p1.cx,
            y1: p1.cy,
            x2: p2.cx,
            y2: p2.cy,
            active: a.focused || b.focused,
          });
        }
      }
    }
    return list;
  }, [activePeers, demoFocusId, hostIsFocused, isShowingDemo]);

  const activeFocusLabel = isShowingDemo
    ? demoFocusId === "__host__"
      ? snapshot.local_device_name
      : demoPeers.find((d) => d.device_id === demoFocusId)?.device_name
    : snapshot.active_focus_device_name;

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
                ? "演示模式：拖拽显示器排布位置，点击设备切换焦点"
                : "拖拽设备至本机四周磁吸位，鼠标触边无缝穿越"}
            </span>
          </div>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
          {snapshot.peers.length === 0 && (
            <button
              className={`key-btn key-btn-sm ${demoMode ? "key-btn-orange" : ""}`}
              onClick={() => setDemoMode((v) => !v)}
            >
              <Sparkles size={12.5} />
              {demoMode ? "退出演示" : "演示多屏"}
            </button>
          )}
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
            ? "TX: HOST ACTIVE"
            : snapshot.role === "client"
            ? "RX: CLIENT LINK"
            : "STANDBY"}
        </span>
        <span className="oled-corner" style={{ bottom: 8, left: 13 }}>
          ORIGIN (0,0) · {snapshot.local_screen.virtual_width}×
          {snapshot.local_screen.virtual_height}
        </span>
        <span className="oled-corner" style={{ bottom: 8, right: 13 }}>
          FAILSAFE: CTRL+ALT+ESC
        </span>

        {activePeers.length === 0 && (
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
              const isCenter = x === 0 && y === 0;
              const isNeighbor = Math.abs(x) + Math.abs(y) === 1;
              const peer = !isCenter ? peerAt(x, y) : undefined;
              const isDropOver = hoverCell === key && !isCenter;

              if (isCenter) {
                return (
                  <div key={key} className="oled-slot">
                    <motion.div
                      layout
                      className="display-unit host"
                      onClick={() => isShowingDemo && setDemoFocusId("__host__")}
                      whileHover={isShowingDemo ? { y: -2 } : undefined}
                    >
                      <div
                        className={`display-chassis host-unit ${
                          hostIsFocused ? "focused-unit" : ""
                        }`}
                      >
                        <div className="unit-row">
                          <span className="unit-title" title={snapshot.local_device_name}>
                            {snapshot.local_device_name}
                          </span>
                          <span className="oled-pill orange">本机</span>
                        </div>
                        <div className="unit-row unit-meta">
                          <span>{osLabel(snapshot.local_os)}</span>
                          <span>
                            {snapshot.local_screen.virtual_width}×
                            {snapshot.local_screen.virtual_height}
                          </span>
                        </div>
                        <div className="unit-row">
                          <span className="unit-meta">{snapshot.local_ip}</span>
                          {hostIsFocused && <span className="oled-pill green">ON</span>}
                        </div>
                      </div>
                      <div className="display-foot-stem" />
                      <div className="display-foot-base" />
                    </motion.div>
                  </div>
                );
              }

              const slotCls = [
                "oled-slot",
                !peer && isNeighbor ? "neighbor-empty" : "",
                !peer && draggingId ? "drag-ready" : "",
                isDropOver ? "drop-over" : "",
              ]
                .filter(Boolean)
                .join(" ");

              const peerFocused =
                peer && (isShowingDemo ? demoFocusId === peer.device_id : peer.is_focused);

              return (
                <div
                  key={key}
                  className={slotCls}
                  onDragOver={(e) => {
                    if (draggingId) {
                      e.preventDefault();
                      setHoverCell(key);
                    }
                  }}
                  onDragLeave={() => {
                    if (hoverCell === key) setHoverCell(null);
                  }}
                  onDrop={(e) => {
                    e.preventDefault();
                    setHoverCell(null);
                    if (draggingId) {
                      handleDropOnCell(draggingId, x, y);
                      setDraggingId(null);
                    }
                  }}
                >
                  {peer ? (
                    <motion.div
                      layout
                      layoutId={`oled-peer-${peer.device_id}`}
                      transition={{ type: "spring", stiffness: 390, damping: 30 }}
                      whileHover={{ y: -3 }}
                      style={{ width: "100%", height: "100%" }}
                    >
                      <div
                        className="display-unit"
                        draggable
                        onDragStart={() => setDraggingId(peer.device_id)}
                        onDragEnd={() => {
                          setDraggingId(null);
                          setHoverCell(null);
                        }}
                        onClick={() => isShowingDemo && setDemoFocusId(peer.device_id)}
                      >
                        <div
                          className={`display-chassis ${peerFocused ? "focused-unit" : ""}`}
                        >
                          <div className="unit-row">
                            <span className="unit-title" title={peer.device_name}>
                              {peer.device_name}
                            </span>
                            <span className="oled-pill">{osLabel(peer.os)}</span>
                          </div>

                          <div className="unit-row unit-meta">
                            <span>
                              {peer.screen.virtual_width}×{peer.screen.virtual_height}
                            </span>
                            <span style={{ display: "inline-flex", alignItems: "center", gap: 3 }}>
                              <Wifi size={10} color="#22c55e" />
                              {peer.rtt_ms != null ? `${peer.rtt_ms}ms` : "--"}
                            </span>
                          </div>

                          <div className="unit-row">
                            {peerFocused ? (
                              <span className="oled-pill green">ACTIVE</span>
                            ) : (
                              <span className="unit-meta">{peer.ip}</span>
                            )}
                            {!isShowingDemo && (
                              <div style={{ display: "flex", gap: 4 }}>
                                <button
                                  title="发送文件"
                                  style={{
                                    border: "none",
                                    background: "rgba(255,255,255,0.1)",
                                    color: "#f7f5f0",
                                    borderRadius: 5,
                                    width: 20,
                                    height: 20,
                                    display: "grid",
                                    placeItems: "center",
                                    cursor: "pointer",
                                  }}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    onSendFilesToPeer(peer.device_id);
                                  }}
                                >
                                  <Send size={10} />
                                </button>
                                <button
                                  title="断开"
                                  style={{
                                    border: "none",
                                    background: "rgba(234,76,29,0.25)",
                                    color: "#fca5a5",
                                    borderRadius: 5,
                                    width: 20,
                                    height: 20,
                                    display: "grid",
                                    placeItems: "center",
                                    cursor: "pointer",
                                  }}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    onDisconnectPeer(peer.device_id);
                                  }}
                                >
                                  <Unplug size={10} />
                                </button>
                              </div>
                            )}
                          </div>
                        </div>
                        <div className="display-foot-stem" />
                        <div className="display-foot-base" />
                      </div>
                    </motion.div>
                  ) : (
                    (isNeighbor || draggingId) && (
                      <div className="oled-slot-label">
                        {x === -1 && y === 0 && (
                          <>
                            <ArrowLeft size={12} />
                            <span>LEFT</span>
                          </>
                        )}
                        {x === 1 && y === 0 && (
                          <>
                            <ArrowRight size={12} />
                            <span>RIGHT</span>
                          </>
                        )}
                        {x === 0 && y === -1 && (
                          <>
                            <ArrowUp size={12} />
                            <span>TOP</span>
                          </>
                        )}
                        {x === 0 && y === 1 && (
                          <>
                            <ArrowDown size={12} />
                            <span>BOTTOM</span>
                          </>
                        )}
                        {!isNeighbor && draggingId && <span>DROP</span>}
                      </div>
                    )
                  )}
                </div>
              );
            })
          )}
        </div>
      </div>
    </motion.section>
  );
};
