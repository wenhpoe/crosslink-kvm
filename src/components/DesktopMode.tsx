import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useState } from "react";
import type { ConnectedPeerInfo, DesktopStatus, EngineSnapshot, PeerProfile } from "../types";
import "./desktop-mode.css";

export const desktopLabel: Record<DesktopStatus, string> = {
  unsupported: "需升级",
  no_display: "检查显示器",
  needs_consent: "待授权",
  ready: "桌面就绪",
  paused: "已暂停",
};

const guidance: Record<DesktopStatus, string> = {
  unsupported: "请在两台电脑上使用支持无屏模式的版本。",
  no_display: "请确认工作机已启用 1–4 块有效显示器（可插 HDMI/DP 显卡欺骗器，或启用虚拟显示器驱动，开启后将自动检测就绪）。",
  needs_consent: "请在工作机的被控端允许本次桌面共享。",
  ready: "鼠标移向这台电脑时显示工作机桌面：优先双/多扩展屏；若仅单屏或扩展屏不可用，则与对应侧（左/右）的主控屏幕共用，沿边缘移回即可返回。",
  paused: "工作机已暂停共享，恢复后再试。",
};

export function DesktopMode({ peer, profile, commit }: {
  peer: ConnectedPeerInfo;
  profile: PeerProfile;
  commit: (profile: PeerProfile) => void;
}) {
  if (peer.os !== "windows") return null;
  return (
    <div className="modal-section desktop-mode">
      <div className="modal-section-head">
        <strong>显示模式</strong>
        <div className="desktop-actions">
          {(["normal", "headless"] as const).map(mode => (
            <button
              className="key-btn key-btn-sm"
              aria-pressed={profile.display_mode === mode}
              key={mode}
              onClick={() => commit({ ...profile, display_mode: mode })}
            >
              {mode === "normal" ? "普通" : "无屏"}
            </button>
          ))}
        </div>
      </div>
      {profile.display_mode === "headless" && (
        <p className="panel-desc">
          {desktopLabel[peer.desktop_status]} · {guidance[peer.desktop_status]} 仅支持已登录桌面。
          按 Ctrl + Alt + Esc 紧急返回。
        </p>
      )}
    </div>
  );
}

export function DesktopConsent({
  snapshot,
  run,
  elevatingAdmin,
  onRelaunchAsAdmin,
}: {
  snapshot: EngineSnapshot;
  run: (fn: () => Promise<unknown>) => Promise<void>;
  elevatingAdmin?: boolean;
  onRelaunchAsAdmin?: () => void;
}) {
  const [pending, setPending] = useState(false);
  const [checking, setChecking] = useState(false);
  const [message, setMessage] = useState("");
  async function manager() {
    setChecking(true);
    setMessage("");
    try {
      const opened = await invoke<boolean>("open_display_manager");
      if (opened) setMessage("请在管理器中确认安装或维护。调整显示器后重新连接。");
    } catch (error) {
      setMessage(String(error));
    } finally {
      setChecking(false);
    }
  }
  const status = snapshot.desktop_status;
  if (snapshot.role !== "client" || snapshot.local_os !== "windows" || !snapshot.client_connected_host) return null;
  const allowed = snapshot.desktop_allowed;
  const autoAllowed = snapshot.desktop_auto_allowed;
  const isElevated = Boolean(snapshot.diagnostics?.is_elevated);
  const rdpWarning = snapshot.diagnostics?.warnings?.find((w) => w.includes("RDP")) ?? null;
  async function change() {
    setPending(true);
    try {
      await run(() => invoke("allow_desktop", { allowed: !allowed, generation: snapshot.grant_id }));
    } finally {
      setPending(false);
    }
  }
  async function toggleAutoAllow() {
    setPending(true);
    try {
      await run(() =>
        invoke("set_desktop_auto_allow", {
          enabled: !autoAllowed,
          generation: snapshot.grant_id,
        }),
      );
    } finally {
      setPending(false);
    }
  }
  const monitorCount = snapshot.local_screen.monitors.length;
  const displayDesc =
    monitorCount > 1
      ? `${monitorCount} 块${snapshot.desktop_virtual ? "虚拟" : ""}扩展显示器`
      : snapshot.desktop_virtual
        ? "虚拟显示器"
        : "当前显示器";
  const consentHint = autoAllowed
    ? allowed
      ? `${displayDesc} · 已开启重启/重连自动授权，重启或重连 ${snapshot.client_connected_host} 时将自动允许桌面共享。`
      : `${displayDesc} · 已记住对 ${snapshot.client_connected_host} 的重启/重连自动授权，当前已手动暂停本次共享。`
    : `${displayDesc} · ${snapshot.client_connected_host} 可在授权后查看已登录桌面（优先多扩展屏，仅单屏时与主控对应侧屏幕共用）。断开后需重新授权，或开启「自动授权」实现重启免手动。`;
  const driver = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/26.12.3";
  const driverTools = (
    <div className="desktop-driver-tools">
      <div className="desktop-actions">
        <button className="key-btn key-btn-sm" onClick={() => run(() => openUrl(driver))}>
          下载管理器
        </button>
        <button className="key-btn key-btn-sm" disabled={checking} onClick={manager}>
          {checking ? "核验中…" : "选择并打开管理器"}
        </button>
      </div>
      <p className="panel-desc" role="status">
        {message || "可选工具（仅无物理屏且无显卡欺骗器、或需额外软件扩展屏时使用）：Windows x64 官方 VirtualDriverControl-2.0.1-x64.exe。"}
      </p>
    </div>
  );
  return (
    <section className="desktop-mode desktop-consent">
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
        <strong>无屏模式 · {desktopLabel[status]}</strong>
        <span className={`tag-chip ${isElevated ? "ok" : "orange"}`}>
          {isElevated ? "管理员权限" : "普通权限"}
        </span>
      </div>
      <p className="panel-desc">
        {status === "no_display" || status === "unsupported" || status === "paused"
          ? guidance[status]
          : consentHint}
      </p>
      {!isElevated && (
        <p className="panel-desc" style={{ color: "var(--signal-orange)" }}>
          当前为普通权限：点击任务管理器等管理员窗口时 Windows UIPI 会拦截远程键鼠，建议以管理员身份重启。
        </p>
      )}
      {rdpWarning && (
        <p className="panel-desc" style={{ color: "var(--signal-orange)" }}>
          {rdpWarning}
        </p>
      )}
      <div className="desktop-actions">
        <button
          className="key-btn key-btn-sm"
          disabled={pending || (!allowed && status !== "needs_consent")}
          onClick={change}
        >
          {allowed ? "撤销画面授权" : "允许本次桌面共享"}
        </button>
        <button
          className="key-btn key-btn-sm"
          aria-pressed={autoAllowed}
          disabled={pending || status === "unsupported"}
          onClick={toggleAutoAllow}
          title="仅对当前已通过 PIN 验证的主控端生效；重启或重连后自动授予无屏桌面共享权限"
        >
          {autoAllowed ? "重启自动授权：已开" : "开启重启自动授权"}
        </button>
        {!isElevated && onRelaunchAsAdmin && (
          <button
            className="key-btn key-btn-orange key-btn-sm"
            disabled={elevatingAdmin}
            onClick={onRelaunchAsAdmin}
            title="通过系统 UAC 授权以管理员身份重启，重启后可操控任务管理器等高权限窗口"
          >
            {elevatingAdmin ? "等待 UAC 确认…" : "以管理员身份重启"}
          </button>
        )}
      </div>
      {status === "no_display" ? (
        driverTools
      ) : (
        <details className="desktop-driver-details">
          <summary>虚拟显示器驱动（可选 · 已有显示器或显卡欺骗器无需安装）</summary>
          {driverTools}
        </details>
      )}
    </section>
  );
}
