import React, { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { relaunch } from "@tauri-apps/plugin-process";
import { AnimatePresence, motion } from "framer-motion";
import {
  ArrowDownCircle,
  Check,
  Clipboard,
  Clock,
  Copy,
  Crosshair,
  Eye,
  FileUp,
  FolderOpen,
  Headphones,
  Laptop,
  Link2,
  Lock,
  Monitor,
  Moon,
  Pause,
  Play,
  Power,
  PowerOff,
  Radio,
  RefreshCw,
  Scissors,
  Send,
  ShieldAlert,
  Sliders,
  Sun,
  Volume2,
  VolumeX,
  Wifi,
  Wrench,
  X,
  Zap,
} from "lucide-react";
import { AppConfig, EngineSnapshot, PeerProfile, TransferProgress } from "./types";
import { TopologyCanvas } from "./components/TopologyCanvas";
import { ClipboardTransfersTab } from "./components/ClipboardTransfersTab";
import { SettingsTab } from "./components/SettingsTab";
import { PeerControlModal } from "./components/PeerControlModal";
import { SpotlightCard } from "./components/SpotlightCard";
import { PinKeycaps } from "./components/PinKeycaps";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { useAutoUpdater } from "./hooks/useAutoUpdater";

type TabKey = "topology" | "clipboard" | "settings";

const TABS: Array<{ key: TabKey; label: string; icon: React.ReactNode }> = [
  { key: "topology", label: "空间桌面", icon: <Monitor size={14.5} /> },
  { key: "clipboard", label: "传输与剪贴板", icon: <Clipboard size={14.5} /> },
  { key: "settings", label: "精工调校", icon: <Sliders size={14.5} /> },
];

export const App: React.FC = () => {
  const [snapshot, setSnapshot] = useState<EngineSnapshot | null>(null);
  const [activeTab, setActiveTab] = useState<TabKey>("topology");
  const [theme, setTheme] = useState<"light" | "dark">(() => {
    const saved = window.localStorage.getItem("crosslink-theme");
    return saved === "dark" ? "dark" : "light";
  });
  const [hostAddrInput, setHostAddrInput] = useState("");
  const [clientPinInput, setClientPinInput] = useState("");
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [toastMsg, setToastMsg] = useState<string | null>(null);
  const [activePeerModalId, setActivePeerModalId] = useState<string | null>(null);
  const [copiedPin, setCopiedPin] = useState(false);
  const [isDraggingFiles, setIsDraggingFiles] = useState(false);
  const [spinningRefresh, setSpinningRefresh] = useState(false);
  const [repairingPerms, setRepairingPerms] = useState(false);
  const [busyTool, setBusyTool] = useState<string | null>(null);
  const [liveAudioVols, setLiveAudioVols] = useState<Record<string, number>>({});
  const bodyRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
  }, [activeTab]);

  const handleRepairMacAccessibility = async (forceResign = true) => {
    setErrorMsg(null);
    setRepairingPerms(true);
    try {
      const msg = await invoke<string>("repair_macos_accessibility", { forceResign });
      showToast(msg);
      refresh();
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setRepairingPerms(false);
    }
  };

  const showToast = (msg: string) => {
    setToastMsg(msg);
    window.setTimeout(() => {
      setToastMsg((prev) => (prev === msg ? null : prev));
    }, 3200);
  };

  const updater = useAutoUpdater(snapshot?.config.auto_check_updates ?? true);

  // Sync theme to document attribute, localStorage, and native Windows/macOS window chrome
  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    window.localStorage.setItem("crosslink-theme", theme);
    invoke("set_window_theme", { theme }).catch(() => {});
  }, [theme]);

  const refresh = async () => {
    try {
      const snap = await invoke<EngineSnapshot>("get_snapshot");
      setSnapshot(snap);
      setHostAddrInput((prev) => prev || snap.config.last_host_addr || "");
      setClientPinInput((prev) => prev || snap.config.pin || "");
      if (snap.config.theme === "dark" || snap.config.theme === "light") {
        setTheme(snap.config.theme);
      }
    } catch (e) {
      setErrorMsg(String(e));
    }
  };

  useEffect(() => {
    refresh();

    const unlistenSnap = listen<EngineSnapshot>("crosslink://snapshot", (event) => {
      setSnapshot(event.payload);
    });

    const unlistenMainFocus = listen("crosslink://main-focus", () => {
      refresh();
    });

    const unlistenSnipErr = listen<string>("crosslink://snip-error", (event) => {
      setErrorMsg(event.payload);
    });

    const unlistenTransfer = listen<TransferProgress>("crosslink://transfer", (event) => {
      setSnapshot((prev) => {
        if (!prev) return prev;
        const others = prev.transfers.filter(
          (t) => t.transfer_id !== event.payload.transfer_id
        );
        return { ...prev, transfers: [event.payload, ...others].slice(0, 24) };
      });
    });

    const unlistenDrop = getCurrentWebview().onDragDropEvent(async (event) => {
      if (event.payload.type === "enter") {
        setIsDraggingFiles(true);
      } else if (event.payload.type === "leave") {
        setIsDraggingFiles(false);
      } else if (event.payload.type === "drop") {
        setIsDraggingFiles(false);
        if (event.payload.paths.length > 0) {
          try {
            await invoke("send_files", {
              targetDeviceId: null,
              paths: event.payload.paths,
            });
            setActiveTab("clipboard");
          } catch (err) {
            setErrorMsg(String(err));
          }
        }
      }
    });

    return () => {
      unlistenSnap.then((fn) => fn());
      unlistenMainFocus.then((fn) => fn());
      unlistenSnipErr.then((fn) => fn());
      unlistenTransfer.then((fn) => fn());
      unlistenDrop.then((fn) => fn());
    };
  }, []);

  const runAction = async (fn: () => Promise<EngineSnapshot | unknown>) => {
    setErrorMsg(null);
    try {
      const res = await fn();
      if (res && typeof res === "object" && "role" in res) {
        setSnapshot(res as EngineSnapshot);
      }
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleToggleTheme = () => {
    const next: "light" | "dark" = theme === "light" ? "dark" : "light";
    setTheme(next);
    if (snapshot) {
      runAction(() =>
        invoke("update_config", { config: { ...snapshot.config, theme: next } })
      );
    }
  };

  const normalizeHostAddr = (raw: string): string => {
    const trimmed = raw.trim();
    if (!trimmed) return "";
    return trimmed.includes(":") ? trimmed : `${trimmed}:${snapshot?.config.port ?? 24800}`;
  };

  const handlePickAndSendFiles = async (targetDeviceId: string | null) => {
    setErrorMsg(null);
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        title: "选择要发送到局域网设备的文件",
      });
      if (!selected) return;
      const paths = Array.isArray(selected) ? selected : [selected];
      if (paths.length === 0) return;
      await invoke("send_files", { targetDeviceId, paths });
      setActiveTab("clipboard");
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleTriggerHandoff = async (targetDeviceId: string | null) => {
    if (busyTool === "handoff") return;
    setErrorMsg(null);
    setBusyTool("handoff");
    try {
      const msg = await invoke<string>("trigger_handoff", { targetDeviceId });
      showToast(msg);
    } catch (err) {
      setErrorMsg(String(err));
    } finally {
      setBusyTool((cur) => (cur === "handoff" ? null : cur));
    }
  };

  const handleToggleSidecar = async (peerId: string) => {
    setErrorMsg(null);
    try {
      if (snapshot?.sidecar_active_peer_id === peerId) {
        const snap = await invoke<EngineSnapshot>("stop_sidecar");
        setSnapshot(snap);
        showToast("已关闭跨系统随航副屏");
      } else {
        const msg = await invoke<string>("start_sidecar", {
          peerId,
          width: 1920,
          height: 1080,
          fps: 24,
        });
        showToast(msg);
        refresh();
      }
    } catch (err) {
      setErrorMsg(String(err));
    }
  };

  const handleUpdatePeerProfile = (deviceId: string, profile: PeerProfile) => {
    runAction(() => invoke("update_peer_profile", { deviceId, profile }));
  };

  if (!snapshot) {
    return (
      <div
        style={{
          display: "grid",
          placeItems: "center",
          height: "100vh",
          background: "var(--chassis)",
          color: "var(--ink-secondary)",
          fontWeight: 600,
        }}
      >
        正在初始化 CrossLink CL-01...
      </div>
    );
  }

  const discoveredHosts = snapshot.discovered.filter((d) => d.role === "host");
  const isOnline = snapshot.role !== "stopped" && !snapshot.paused;
  const canSendFiles =
    (snapshot.role === "host" && snapshot.peers.length > 0) ||
    (snapshot.role === "client" && snapshot.client_connected_host !== null);
  const connectedPeerIds = new Set(snapshot.peers.map((p) => p.device_id));
  const offlineRememberedPeers = (snapshot.config.remembered_peers ?? []).filter(
    (rp) => rp.device_id !== snapshot.local_device_id && !connectedPeerIds.has(rp.device_id)
  );
  const modalPeer = activePeerModalId
    ? snapshot.peers.find((p) => p.device_id === activePeerModalId) ?? null
    : null;

  return (
    <>
      <div className="chassis-bg" />
      <div className="chassis-grain" />

      {/* Live Cross-Screen File Drag HUD Banner */}
      <AnimatePresence>
        {snapshot.active_file_drag && (
          <motion.div
            className="cross-drag-hud"
            initial={{ opacity: 0, y: -24, x: "-50%" }}
            animate={{ opacity: 1, y: 0, x: "-50%" }}
            exit={{ opacity: 0, y: -24, x: "-50%" }}
            transition={{ type: "spring", stiffness: 460, damping: 32 }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 9 }}>
              <span className="cross-drag-led" />
              <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                <div style={{ fontSize: 12.5, fontWeight: 700, color: "#fcfbf8" }}>
                  {snapshot.active_file_drag.direction === "outgoing"
                    ? `正在向 ${snapshot.active_file_drag.peer_name} 跨屏拖入 ${snapshot.active_file_drag.file_count} 个文件`
                    : `正在接收来自 ${snapshot.active_file_drag.peer_name} 的跨屏拖入（${snapshot.active_file_drag.file_count} 个文件）`}
                </div>
                <div style={{ fontSize: 11, color: "#a1a1aa" }}>
                  {snapshot.active_file_drag.summary}
                  {snapshot.active_file_drag.target_label
                    ? ` · 目标：${
                        snapshot.active_file_drag.target_kind === "directory"
                          ? "📁 "
                          : snapshot.active_file_drag.target_kind === "desktop"
                          ? "🖥️ "
                          : snapshot.active_file_drag.target_kind === "app_window"
                          ? "📋 "
                          : ""
                      }${snapshot.active_file_drag.target_label}`
                    : " · 松开鼠标即可直接放入桌面、打开的文件夹或当前窗口"}
                </div>
              </div>
              <span className="oled-pill orange" style={{ marginLeft: 6 }}>
                {snapshot.active_file_drag.total_bytes > 0
                  ? `${Math.min(
                      100,
                      Math.round(
                        (snapshot.active_file_drag.transferred_bytes /
                          snapshot.active_file_drag.total_bytes) *
                          100
                      )
                    )}%`
                  : "准备中"}
              </span>
            </div>
            <div className="cross-drag-track">
              <div
                className="cross-drag-fill"
                style={{
                  width: `${
                    snapshot.active_file_drag.total_bytes > 0
                      ? Math.min(
                          100,
                          Math.round(
                            (snapshot.active_file_drag.transferred_bytes /
                              snapshot.active_file_drag.total_bytes) *
                              100
                          )
                        )
                      : 15
                  }%`,
                }}
              />
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Floating Hardware Alert Pill */}
      <AnimatePresence>
        {errorMsg && (
          <motion.div
            className="floating-alert"
            initial={{ opacity: 0, y: -22, x: "-50%" }}
            animate={{ opacity: 1, y: 0, x: "-50%" }}
            exit={{ opacity: 0, y: -22, x: "-50%" }}
            transition={{ type: "spring", stiffness: 460, damping: 32 }}
          >
            <span
              style={{
                width: 7,
                height: 7,
                borderRadius: "50%",
                background: "#ea4c1d",
                boxShadow: "0 0 8px #ea4c1d",
              }}
            />
            <span>{errorMsg}</span>
            <button
              style={{
                border: "none",
                background: "transparent",
                color: "#a1a1aa",
                cursor: "pointer",
                display: "grid",
                placeItems: "center",
                padding: 2,
              }}
              onClick={() => setErrorMsg(null)}
            >
              <X size={13} />
            </button>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Floating Hardware Feedback Toast */}
      <AnimatePresence>
        {toastMsg && !errorMsg && (
          <motion.div
            className="floating-toast"
            initial={{ opacity: 0, y: -22, x: "-50%" }}
            animate={{ opacity: 1, y: 0, x: "-50%" }}
            exit={{ opacity: 0, y: -22, x: "-50%" }}
            transition={{ type: "spring", stiffness: 460, damping: 32 }}
          >
            <span
              style={{
                width: 7,
                height: 7,
                borderRadius: "50%",
                background: "#22c55e",
                boxShadow: "0 0 8px #22c55e",
              }}
            />
            <span>{toastMsg}</span>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Per-Peer Ergonomics / Audio Mixer / Sidecar Control Modal */}
      <AnimatePresence>
        {modalPeer && (
          <PeerControlModal
            peer={modalPeer}
            sidecarActive={snapshot.sidecar_active_peer_id === modalPeer.device_id}
            localVirtualDisplaySupported={snapshot.local_virtual_display_supported}
            onClose={() => setActivePeerModalId(null)}
            onSaveProfile={handleUpdatePeerProfile}
            onOpenPip={(deviceId, deviceName) =>
              runAction(() => invoke("open_pip_window", { deviceId, deviceName }))
            }
            onToggleSidecar={handleToggleSidecar}
            onHandoff={(deviceId) => handleTriggerHandoff(deviceId)}
          />
        )}
      </AnimatePresence>

      {/* Auto-Update Confirmation & Download Progress Modal */}
      <AnimatePresence>
        {updater.modalOpen && updater.availableUpdate && (
          <motion.div
            className="modal-backdrop"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            onClick={() => {
              if (updater.status !== "downloading" && updater.status !== "installing") {
                updater.setModalOpen(false);
              }
            }}
          >
            <motion.div
              className="update-modal"
              initial={{ opacity: 0, scale: 0.94, y: 12 }}
              animate={{ opacity: 1, scale: 1, y: 0 }}
              exit={{ opacity: 0, scale: 0.95, y: 10 }}
              transition={{ type: "spring", stiffness: 420, damping: 30 }}
              onClick={(e) => e.stopPropagation()}
            >
              <div className="panel-head" style={{ marginBottom: 0 }}>
                <div>
                  <div className="panel-eyebrow">NEW RELEASE READY</div>
                  <h2 className="panel-title">
                    发现新版本 v{updater.availableUpdate.version}
                  </h2>
                  <p className="panel-desc">
                    当前版本 v{updater.currentVersion} → 目标版本 v
                    {updater.availableUpdate.version}
                  </p>
                </div>
                <span className="tag-chip orange">SIGNED OTA</span>
              </div>

              <div className="release-notes-box">
                {updater.availableUpdate.body?.trim() ||
                  "包含性能优化、体验打磨与跨平台兼容性改进。"}
              </div>

              {(updater.status === "downloading" || updater.status === "installing") && (
                <div>
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      fontSize: 12,
                      color: "var(--ink-secondary)",
                    }}
                  >
                    <span>
                      {updater.status === "installing"
                        ? "正在验证数字签名并安装，即将自动重启..."
                        : "正在下载签名更新包..."}
                    </span>
                    <span className="mono">{updater.downloadProgress}%</span>
                  </div>
                  <div className="meter-track">
                    <div
                      className="meter-fill"
                      style={{ width: `${updater.downloadProgress}%` }}
                    />
                  </div>
                </div>
              )}

              {updater.error && (
                <div className="warn-callout">
                  <span>{updater.error}</span>
                </div>
              )}

              <div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
                <button
                  className="key-btn key-btn-sm"
                  disabled={
                    updater.status === "downloading" || updater.status === "installing"
                  }
                  onClick={() => updater.setModalOpen(false)}
                >
                  稍后再说
                </button>
                <button
                  className="key-btn key-btn-orange key-btn-sm"
                  disabled={
                    updater.status === "downloading" || updater.status === "installing"
                  }
                  onClick={() => updater.installUpdate()}
                >
                  <ArrowDownCircle size={13.5} />
                  {updater.status === "downloading"
                    ? `下载中 ${updater.downloadProgress}%`
                    : updater.status === "installing"
                    ? "安装重启中..."
                    : "立即下载并重启更新"}
                </button>
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Fullscreen Aluminum Drag Drop Curtain */}
      <AnimatePresence>
        {isDraggingFiles && (
          <motion.div
            className="drag-curtain"
            initial={{ opacity: 0, scale: 0.985 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={{ opacity: 0, scale: 0.985 }}
            transition={{ duration: 0.16 }}
          >
            <motion.div
              className="drop-badge-icon"
              animate={{ scale: [1, 1.08, 1] }}
              transition={{ duration: 1.1, repeat: Infinity }}
            >
              <FileUp size={24} />
            </motion.div>
            <div style={{ fontSize: 18, fontWeight: 750, color: "var(--ink-primary)" }}>
              松开即可通过加密独立通道发送文件
            </div>
            <div style={{ fontSize: 12.5, color: "var(--ink-secondary)" }}>
              256 KiB 分块流式传输 · 自动 SHA-256 完整性校验
            </div>
          </motion.div>
        )}
      </AnimatePresence>

      <div className="console-shell">
        {/* Top Floating Instrument Header */}
        <header className="instrument-header">
          <div className="brand-stamp">
            <motion.div className="brand-emblem" whileHover={{ y: -1 }} whileTap={{ y: 1.5 }}>
              <Link2 size={18} />
              <span className="brand-emblem-dot" />
            </motion.div>
            <div className="brand-title-wrap">
              <h1>
                CrossLink <span className="model-tag">v{updater.currentVersion}</span>
              </h1>
              <span className="sub">Precision Spatial KVM Console</span>
            </div>
          </div>

          <nav className="capsule-nav">
            {TABS.map((tab) => {
              const active = activeTab === tab.key;
              return (
                <button
                  key={tab.key}
                  className={`capsule-tab ${active ? "active" : ""}`}
                  onClick={() => setActiveTab(tab.key)}
                >
                  {active && (
                    <motion.div
                      layoutId="capsule-pill"
                      className="capsule-active-pill"
                      transition={{ type: "spring", stiffness: 480, damping: 34 }}
                    />
                  )}
                  {tab.icon}
                  <span>{tab.label}</span>
                  {tab.key === "topology" && snapshot.peers.length > 0 && (
                    <span className="capsule-count">{snapshot.peers.length}</span>
                  )}
                  {tab.key === "clipboard" && snapshot.transfers.length > 0 && (
                    <span className="capsule-count">{snapshot.transfers.length}</span>
                  )}
                </button>
              );
            })}
          </nav>

          <div className="header-right">
            {updater.status === "available" && updater.availableUpdate && (
              <motion.button
                initial={{ opacity: 0, scale: 0.9 }}
                animate={{ opacity: 1, scale: 1 }}
                className="key-btn key-btn-orange key-btn-sm"
                onClick={() => updater.setModalOpen(true)}
              >
                <ArrowDownCircle size={13} /> v{updater.availableUpdate.version}
              </motion.button>
            )}

            <div className="status-module">
              <span
                className={`hw-led ${
                  snapshot.paused ? "paused" : snapshot.role
                } ${isOnline ? "pulse" : ""}`}
                style={{
                  color: snapshot.paused
                    ? "#d99100"
                    : snapshot.role === "host"
                    ? "#149954"
                    : snapshot.role === "client"
                    ? "#1d64d8"
                    : "#a8a29e",
                }}
              />
              <span>
                {snapshot.paused
                  ? "已暂停"
                  : snapshot.role === "host"
                  ? `主控 · ${snapshot.peers.length} 台`
                  : snapshot.role === "client"
                  ? "被控在线"
                  : "待机"}
              </span>
            </div>

            {snapshot.role !== "stopped" && (
              <>
                <button
                  className="key-btn key-btn-sm"
                  onClick={() =>
                    runAction(() => invoke("set_paused", { paused: !snapshot.paused }))
                  }
                >
                  {snapshot.paused ? <Play size={12.5} /> : <Pause size={12.5} />}
                  {snapshot.paused ? "恢复" : "暂停"}
                </button>
                {snapshot.role === "host" && (
                  <button
                    className="key-btn key-btn-sm"
                    title="强制把焦点拉回本机 (Ctrl+Alt+Esc)"
                    onClick={() => runAction(() => invoke("force_release_focus"))}
                  >
                    <ShieldAlert size={12.5} /> 释放
                  </button>
                )}
                <button
                  className="key-btn key-btn-dark key-btn-sm"
                  onClick={() => runAction(() => invoke("stop_session"))}
                >
                  <PowerOff size={12.5} /> 停止
                </button>
              </>
            )}

            {/* Global Flagship Quick Hardware Keys */}
            <button
              className="key-icon-btn"
              title={`自由截图、标注与跨屏贴图 (${snapshot.config.snip_hotkey || "Ctrl+Alt+A"})`}
              onClick={() => runAction(() => invoke("trigger_snip"))}
            >
              <Scissors size={13.5} />
            </button>
            <button
              className="key-icon-btn"
              title="跨机剪贴板时光机悬浮窗 (Ctrl+Alt+V)"
              onClick={() => runAction(() => invoke("open_clipboard_vault_popup"))}
            >
              <Clock size={13.5} />
            </button>
            <button
              className="key-icon-btn"
              title="声呐光环寻找鼠标位置 (Ctrl+Alt+F)"
              onClick={() => runAction(() => invoke("trigger_cursor_sonar"))}
            >
              <Crosshair size={13.5} />
            </button>
            {canSendFiles && (
              <>
                <button
                  className="key-icon-btn"
                  title="Handoff 一键瞬移当前网页/文本至对端 (Ctrl+Alt+B)"
                  onClick={() => handleTriggerHandoff(null)}
                >
                  <Send size={13.5} />
                </button>
                <button
                  className="key-icon-btn"
                  title="全网联动锁屏 (Ctrl+Alt+L)"
                  onClick={() => runAction(() => invoke("sync_lock_all"))}
                >
                  <Lock size={13.5} />
                </button>
              </>
            )}

            {/* Tactile Light/Dark Hardware Theme Switch */}
            <button
              className="key-icon-btn"
              title={theme === "light" ? "切换深色钛灰模式" : "切换浅色暖铝模式"}
              onClick={handleToggleTheme}
            >
              <span key={theme} className="theme-icon-swap" style={{ display: "inline-flex" }}>
                {theme === "light" ? <Moon size={14} /> : <Sun size={14} color="#f25729" />}
              </span>
            </button>
          </div>
        </header>

        {/* Scrollable Bento Console Body (zero AnimatePresence mode="wait" deadlock on macOS WKWebView) */}
        <main className="console-body" ref={bodyRef}>
          <ErrorBoundary scope={activeTab.toUpperCase()} resetKey={activeTab}>
            {activeTab === "topology" && (
              <div key="view-topology" className="bento-container tab-stage">
                {(!snapshot.diagnostics.inject_ready || !snapshot.diagnostics.capture_ready) && (
                  <div
                    className="warn-callout"
                    style={{
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 12,
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 9 }}>
                      <ShieldAlert size={16} color="#ea4c1d" style={{ flexShrink: 0 }} />
                      <span>
                        <strong>系统辅助功能权限未生效：</strong>
                        {snapshot.local_os === "macos"
                          ? "点击右侧「一键修复签名并授权」将自动完成整包封签、清理隔离属性、重置旧版 TCC 并唤起授权窗口；勾选开关后若未立即消失，点「重启生效」即可。"
                          : snapshot.diagnostics.warnings[0] || "请授予系统底层输入捕获与注入权限。"}
                      </span>
                    </div>
                    {snapshot.local_os === "macos" && (
                      <div style={{ display: "flex", gap: 6, flexShrink: 0 }}>
                        <button
                          className="key-btn key-btn-orange key-btn-sm"
                          style={{ whiteSpace: "nowrap" }}
                          disabled={repairingPerms}
                          onClick={() => handleRepairMacAccessibility(true)}
                        >
                          <Wrench size={12.5} />
                          {repairingPerms ? "修复中..." : "一键修复签名并授权"}
                        </button>
                        <button
                          className="key-btn key-btn-sm"
                          style={{ whiteSpace: "nowrap" }}
                          title="勾选辅助功能开关后点击重启使授权立即生效"
                          onClick={() => relaunch().catch(() => {})}
                        >
                          <RefreshCw size={12} /> 重启生效
                        </button>
                      </div>
                    )}
                  </div>
                )}

                <div className="hero-bento">
                  <TopologyCanvas
                    snapshot={snapshot}
                    onMovePeer={(deviceId, x, y) =>
                      runAction(() => invoke("set_peer_position", { deviceId, x, y }))
                    }
                    onDisconnectPeer={(deviceId) =>
                      runAction(() => invoke("disconnect_peer", { deviceId }))
                    }
                    onSendFilesToPeer={(deviceId) => handlePickAndSendFiles(deviceId)}
                    onConfigurePeer={(deviceId) => setActivePeerModalId(deviceId)}
                    onOpenPip={(deviceId, deviceName) =>
                      runAction(() => invoke("open_pip_window", { deviceId, deviceName }))
                    }
                    onToggleSidecar={handleToggleSidecar}
                    onToggleLivePeek={(enabled) =>
                      runAction(() => invoke("set_live_oled_peek_enabled", { enabled }))
                    }
                  />

                  <div className="side-deck">
                    <SpotlightCard delay={0.04}>
                      <div className="panel-head" style={{ marginBottom: 12 }}>
                        <div>
                          <div className="panel-eyebrow">OPERATION MODE</div>
                          <h2 className="panel-title">机械模式切换与安全配对</h2>
                        </div>
                        <span className="tag-chip mono">
                          {snapshot.local_ip}:{snapshot.config.port}
                        </span>
                      </div>

                      <div className="rocker-group">
                        <button
                          className={`rocker-key ${
                            snapshot.role === "host" ? "active-host" : ""
                          }`}
                          onClick={() => runAction(() => invoke("start_host"))}
                        >
                          <span className="rocker-led" />
                          <Radio size={16} />
                          <span>主控端</span>
                        </button>

                        <button
                          className={`rocker-key ${
                            snapshot.role === "client" ? "active-client" : ""
                          }`}
                          onClick={() => {
                            const addr = normalizeHostAddr(hostAddrInput);
                            if (addr) {
                              runAction(() =>
                                invoke("start_client", {
                                  hostAddr: addr,
                                  pin: clientPinInput.trim() || snapshot.config.pin,
                                })
                              );
                            } else {
                              setErrorMsg("请先在下方填写主控端 IP，或点击局域网发现列表一键连接");
                            }
                          }}
                        >
                          <span className="rocker-led" />
                          <Laptop size={16} />
                          <span>被控端</span>
                        </button>

                        <button
                          className={`rocker-key ${
                            snapshot.role === "stopped" ? "active" : ""
                          }`}
                          onClick={() => runAction(() => invoke("stop_session"))}
                        >
                          <span className="rocker-led" />
                          <PowerOff size={16} />
                          <span>待机</span>
                        </button>
                      </div>

                      <div style={{ marginTop: 15 }}>
                        <div
                          style={{
                            display: "flex",
                            alignItems: "center",
                            justifyContent: "space-between",
                            marginBottom: 7,
                          }}
                        >
                          <span className="panel-eyebrow" style={{ margin: 0 }}>
                            6-DIGIT PAIRING PIN
                          </span>
                          <div style={{ display: "flex", gap: 6 }}>
                            <button
                              className="key-icon-btn"
                              title={copiedPin ? "已复制 PIN" : "复制 PIN"}
                              onClick={() => {
                                navigator.clipboard?.writeText(snapshot.config.pin);
                                setCopiedPin(true);
                                setTimeout(() => setCopiedPin(false), 1600);
                              }}
                            >
                              {copiedPin ? (
                                <Check size={13} color="#149954" />
                              ) : (
                                <Copy size={13} />
                              )}
                            </button>
                            <button
                              className="key-icon-btn"
                              title="刷新 6 位 PIN"
                              onClick={async () => {
                                setSpinningRefresh(true);
                                const pin = await invoke<string>("regenerate_pin");
                                setClientPinInput(pin);
                                refresh();
                                setTimeout(() => setSpinningRefresh(false), 450);
                              }}
                            >
                              <motion.span
                                animate={{ rotate: spinningRefresh ? 360 : 0 }}
                                transition={{ duration: 0.45 }}
                                style={{ display: "inline-flex" }}
                              >
                                <RefreshCw size={13} />
                              </motion.span>
                            </button>
                          </div>
                        </div>
                        <PinKeycaps pin={snapshot.config.pin} />
                      </div>
                    </SpotlightCard>

                    <SpotlightCard delay={0.08}>
                      <div className="panel-head" style={{ marginBottom: 11 }}>
                        <div>
                          <div className="panel-eyebrow">CLIENT LINK // DIRECT</div>
                          <h2 className="panel-title">快速连接主控电脑</h2>
                        </div>
                      </div>

                      <div className="list-stack">
                        <input
                          className="recess-input mono"
                          placeholder="主控 IP，例如 192.168.1.100"
                          value={hostAddrInput}
                          onChange={(e) => setHostAddrInput(e.target.value)}
                        />
                        <div className="input-row">
                          <input
                            className="recess-input mono"
                            placeholder="6 位 PIN"
                            value={clientPinInput}
                            onChange={(e) => setClientPinInput(e.target.value)}
                          />
                          <button
                            className="key-btn key-btn-orange"
                            style={{ whiteSpace: "nowrap" }}
                            onClick={() => {
                              const addr = normalizeHostAddr(hostAddrInput);
                              if (!addr) {
                                setErrorMsg("请输入主控端 IP 地址（例如 192.168.1.100）");
                                return;
                              }
                              runAction(() =>
                                invoke("start_client", {
                                  hostAddr: addr,
                                  pin: clientPinInput.trim(),
                                })
                              );
                            }}
                          >
                            连接主控
                          </button>
                        </div>
                      </div>
                    </SpotlightCard>
                  </div>
                </div>

                <div className="bottom-bento">
                  <SpotlightCard delay={0.11}>
                    <div className="panel-head" style={{ marginBottom: 12 }}>
                      <div>
                        <div className="panel-eyebrow">LAN RADAR // UDP 24801</div>
                        <h2 className="panel-title">
                          <Wifi size={15} color="#ea4c1d" /> 局域网自动发现设备
                        </h2>
                      </div>
                      <span className="tag-chip orange">
                        发现 {snapshot.discovered.length} 台
                      </span>
                    </div>

                    {discoveredHosts.length > 0 ? (
                      <div className="list-stack">
                        {discoveredHosts.map((peer) => {
                          const addr = `${peer.ip}:${peer.port}`;
                          return (
                            <div key={peer.device_id} className="tactile-row">
                              <div>
                                <div
                                  style={{
                                    fontWeight: 700,
                                    display: "flex",
                                    alignItems: "center",
                                    gap: 7,
                                  }}
                                >
                                  <span>{peer.device_name}</span>
                                  <span className="tag-chip">{peer.os.toUpperCase()}</span>
                                  <span className="tag-chip ok">主控在线</span>
                                </div>
                                <div
                                  style={{
                                    fontSize: 11.5,
                                    color: "var(--ink-secondary)",
                                    marginTop: 3,
                                  }}
                                >
                                  <span className="mono">{addr}</span> · {peer.screen_width}×
                                  {peer.screen_height} · {peer.fingerprint}
                                </div>
                              </div>
                              <button
                                className="key-btn key-btn-orange key-btn-sm"
                                onClick={() => {
                                  setHostAddrInput(addr);
                                  runAction(() =>
                                    invoke("start_client", {
                                      hostAddr: addr,
                                      pin: clientPinInput.trim() || snapshot.config.pin,
                                    })
                                  );
                                }}
                              >
                                一键连接
                              </button>
                            </div>
                          );
                        })}
                      </div>
                    ) : (
                      <div style={{ fontSize: 12.5, color: "var(--ink-muted)", lineHeight: 1.55 }}>
                        {snapshot.role === "host"
                          ? `本机正作为主控端在局域网广播（${snapshot.local_ip}:${snapshot.config.port}），另一台电脑启动后点击一键连接并输入上方 PIN 码即可。`
                          : "正在监听同网段广播；在另一台电脑开启「主控端」后将自动列在此处。"}
                      </div>
                    )}

                    {/* Offline Remembered Peers with Wake-on-LAN */}
                    {offlineRememberedPeers.length > 0 && (
                      <div style={{ marginTop: 14, paddingTop: 12, borderTop: "1px solid var(--hairline)" }}>
                        <div className="panel-eyebrow" style={{ marginBottom: 8 }}>
                          WAKE-ON-LAN // 已记忆离线设备
                        </div>
                        <div className="list-stack">
                          {offlineRememberedPeers.map((rp) => (
                            <div key={rp.device_id} className="tactile-row" style={{ padding: "8px 11px" }}>
                              <div>
                                <div style={{ fontWeight: 650, fontSize: 12.5, display: "flex", alignItems: "center", gap: 6 }}>
                                  <span>{rp.device_name}</span>
                                  <span className="tag-chip">{rp.os.toUpperCase()}</span>
                                </div>
                                <div className="mono" style={{ fontSize: 11, color: "var(--ink-muted)", marginTop: 2 }}>
                                  MAC {rp.mac_address} · {rp.last_ip}
                                </div>
                              </div>
                              <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                                <button
                                  className="key-btn key-btn-orange key-btn-sm"
                                  onClick={async () => {
                                    await runAction(() =>
                                      invoke("wake_device", {
                                        macAddress: rp.mac_address,
                                        ip: rp.last_ip,
                                      })
                                    );
                                    showToast(`已向 ${rp.device_name} (${rp.mac_address}) 发送 WoL 魔术唤醒包`);
                                  }}
                                >
                                  <Power size={12} /> WoL 唤醒
                                </button>
                                <button
                                  className="key-icon-btn"
                                  style={{ width: 26, height: 26 }}
                                  title="移除记忆设备"
                                  onClick={() =>
                                    runAction(() =>
                                      invoke("forget_remembered_peer", { deviceId: rp.device_id })
                                    )
                                  }
                                >
                                  <X size={12} />
                                </button>
                              </div>
                            </div>
                          ))}
                        </div>
                      </div>
                    )}
                  </SpotlightCard>

                  <SpotlightCard delay={0.14}>
                    <div className="panel-head" style={{ marginBottom: 12 }}>
                      <div>
                        <div className="panel-eyebrow">PRO TOOLBOX // AUDIO & CONTINUITY</div>
                        <h2 className="panel-title">音频聚合 · 实时预览 · 快捷接力</h2>
                      </div>
                      <button
                        className="key-btn key-btn-sm"
                        onClick={() => runAction(() => invoke("open_receive_dir"))}
                      >
                        <FolderOpen size={13} /> 接收目录
                      </button>
                    </div>

                    {/* Flagship 4-Key Tactile Toolbox */}
                    <div className="toolbox-grid">
                      <button
                        className={`toolbox-key ${snapshot.audio_bridge_active ? "active-green" : ""}`}
                        disabled={busyTool === "audio"}
                        onClick={async () => {
                          if (busyTool === "audio") return;
                          setBusyTool("audio");
                          try {
                            await runAction(() =>
                              invoke("set_audio_bridge_enabled", {
                                enabled: !snapshot.audio_bridge_active,
                              })
                            );
                          } finally {
                            setBusyTool((cur) => (cur === "audio" ? null : cur));
                          }
                        }}
                      >
                        <Headphones size={15} />
                        <span>音频聚合</span>
                        <span className="toolbox-state">
                          {busyTool === "audio"
                            ? "切换中…"
                            : snapshot.audio_bridge_active
                            ? "LIVE"
                            : "OFF"}
                        </span>
                      </button>

                      <button
                        className={`toolbox-key ${
                          snapshot.config.live_oled_peek_enabled ? "active-orange" : ""
                        }`}
                        disabled={snapshot.role !== "host" || busyTool === "oled"}
                        onClick={async () => {
                          if (busyTool === "oled") return;
                          setBusyTool("oled");
                          try {
                            await runAction(() =>
                              invoke("set_live_oled_peek_enabled", {
                                enabled: !snapshot.config.live_oled_peek_enabled,
                              })
                            );
                          } finally {
                            setBusyTool((cur) => (cur === "oled" ? null : cur));
                          }
                        }}
                      >
                        <Eye size={15} />
                        <span>OLED 预览</span>
                        <span className="toolbox-state">
                          {busyTool === "oled"
                            ? "切换中…"
                            : snapshot.config.live_oled_peek_enabled
                            ? "ON"
                            : "OFF"}
                        </span>
                      </button>

                      <button
                        className="toolbox-key"
                        disabled={!canSendFiles || busyTool === "handoff"}
                        onClick={() => handleTriggerHandoff(null)}
                      >
                        <Send size={15} />
                        <span>Handoff</span>
                        <span className="toolbox-state">
                          {busyTool === "handoff" ? "接力中…" : "CTRL+ALT+B"}
                        </span>
                      </button>

                      <button
                        className="toolbox-key"
                        onClick={() => runAction(() => invoke("open_clipboard_vault_popup"))}
                      >
                        <Clock size={15} />
                        <span>时光机</span>
                        <span className="toolbox-state">{snapshot.vault_items.length} 条</span>
                      </button>
                    </div>

                    {/* Inline Multi-Peer LAN Audio Mixer when active */}
                    {snapshot.audio_bridge_active && snapshot.peers.length > 0 && (
                      <div className="list-stack" style={{ marginTop: 11, marginBottom: 12 }}>
                        {snapshot.peers.map((peer) => (
                          <div key={peer.device_id} className="tactile-row" style={{ padding: "8px 11px" }}>
                            <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0, flex: 1 }}>
                              <button
                                className="key-icon-btn"
                                style={{ width: 26, height: 26, flexShrink: 0 }}
                                title={peer.profile.audio_muted ? "取消静音" : "静音"}
                                onClick={() =>
                                  handleUpdatePeerProfile(peer.device_id, {
                                    ...peer.profile,
                                    audio_muted: !peer.profile.audio_muted,
                                  })
                                }
                              >
                                {peer.profile.audio_muted ? (
                                  <VolumeX size={12.5} color="var(--signal-orange)" />
                                ) : (
                                  <Volume2 size={12.5} color="#149954" />
                                )}
                              </button>
                              <div style={{ minWidth: 0, flex: 1 }}>
                                <div
                                  style={{
                                    display: "flex",
                                    alignItems: "center",
                                    justifyContent: "space-between",
                                    fontSize: 12,
                                    fontWeight: 650,
                                  }}
                                >
                                  <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                                    {peer.device_name}
                                  </span>
                                  <span className="mono" style={{ fontSize: 10.5, color: "var(--ink-secondary)" }}>
                                    {Math.round(
                                      (liveAudioVols[peer.device_id] ?? peer.profile.audio_volume) * 100
                                    )}
                                    %
                                  </span>
                                </div>
                                <div className="vu-meter-track" style={{ marginTop: 4 }}>
                                  <div
                                    className="vu-meter-fill"
                                    style={{
                                      width: `${
                                        peer.profile.audio_muted
                                          ? 0
                                          : Math.min(100, Math.round(peer.audio_level * 100))
                                      }%`,
                                    }}
                                  />
                                </div>
                              </div>
                            </div>
                            <input
                              type="range"
                              className="hardware-slider"
                              style={{ width: 78, flex: "none" }}
                              min={0}
                              max={1.5}
                              step={0.05}
                              value={liveAudioVols[peer.device_id] ?? peer.profile.audio_volume}
                              onChange={(e) => {
                                const vol = Number(e.target.value);
                                setLiveAudioVols((prev) => ({ ...prev, [peer.device_id]: vol }));
                                invoke("set_peer_audio_gain", {
                                  deviceId: peer.device_id,
                                  volume: vol,
                                  muted: peer.profile.audio_muted,
                                }).catch(() => {});
                              }}
                              onPointerUp={(e) => {
                                const vol = Number((e.target as HTMLInputElement).value);
                                setLiveAudioVols((prev) => {
                                  const next = { ...prev };
                                  delete next[peer.device_id];
                                  return next;
                                });
                                handleUpdatePeerProfile(peer.device_id, {
                                  ...peer.profile,
                                  audio_volume: vol,
                                });
                              }}
                            />
                          </div>
                        ))}
                      </div>
                    )}

                    <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginTop: 11, marginBottom: 12 }}>
                      <span
                        className={`tag-chip ${
                          snapshot.config.clipboard_sync_text ? "ok" : ""
                        }`}
                      >
                        文本:{snapshot.config.clipboard_sync_text ? "开" : "关"}
                      </span>
                      <span
                        className={`tag-chip ${
                          snapshot.config.clipboard_sync_image ? "ok" : ""
                        }`}
                      >
                        截图:{snapshot.config.clipboard_sync_image ? "开" : "关"}
                      </span>
                      <span className="tag-chip orange">跨屏拖放:开</span>
                      {snapshot.config.fullscreen_guard_enabled && (
                        <span className="tag-chip ok">全屏防误触</span>
                      )}
                      {snapshot.udp_fast_lane_active && (
                        <span className="tag-chip ok">
                          <Zap size={10.5} /> UDP 快车道
                        </span>
                      )}
                    </div>

                    <div className="input-row">
                      <button
                        className="key-btn"
                        style={{ flex: 1 }}
                        disabled={!canSendFiles}
                        onClick={() => handlePickAndSendFiles(null)}
                      >
                        <FileUp size={14} /> 发送文件给已连设备
                      </button>
                      <button
                        className="key-btn key-btn-orange"
                        title={`全局快捷键 ${snapshot.config.snip_hotkey || "Ctrl+Alt+A"} · 支持标注与跨屏拖放贴图`}
                        onClick={() => runAction(() => invoke("trigger_snip"))}
                      >
                        <Scissors size={13.5} /> 截图贴图
                      </button>
                      <button className="key-btn" onClick={() => setActiveTab("clipboard")}>
                        时光机记录
                      </button>
                    </div>
                  </SpotlightCard>
                </div>
              </div>
            )}

            {activeTab === "clipboard" && (
              <div key="view-clipboard" className="bento-container tab-stage">
                <ClipboardTransfersTab
                  snapshot={snapshot}
                  onUpdateConfig={(cfg: AppConfig) =>
                    runAction(() => invoke("update_config", { config: cfg }))
                  }
                  onPickAndSendFiles={handlePickAndSendFiles}
                  onOpenReceiveDir={() => runAction(() => invoke("open_receive_dir"))}
                  onOpenVaultPopup={() =>
                    runAction(() => invoke("open_clipboard_vault_popup"))
                  }
                  onCopyVaultItem={(itemId) =>
                    runAction(() =>
                      invoke("paste_vault_item", { itemId, autoPaste: false })
                    )
                  }
                  onToggleVaultPin={(itemId) =>
                    runAction(() => invoke("toggle_vault_pin", { itemId }))
                  }
                  onDeleteVaultItem={(itemId) =>
                    runAction(() => invoke("delete_vault_item", { itemId }))
                  }
                  onClearVaultUnpinned={() =>
                    runAction(() => invoke("clear_vault_unpinned"))
                  }
                />
              </div>
            )}

            {activeTab === "settings" && (
              <div key="view-settings" className="tab-stage">
                <SettingsTab
                  snapshot={snapshot}
                  theme={theme}
                  updater={updater}
                  repairingPerms={repairingPerms}
                  onRepairMacAccessibility={() => handleRepairMacAccessibility(true)}
                  onRelaunchApp={() => relaunch().catch(() => {})}
                  onToggleTheme={handleToggleTheme}
                  onSaveConfig={(cfg: AppConfig) =>
                    runAction(() => invoke("update_config", { config: cfg }))
                  }
                />
              </div>
            )}
          </ErrorBoundary>
        </main>
      </div>
    </>
  );
};
