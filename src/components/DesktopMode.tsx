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
  no_display: "仅启用工作机的一块显示器。更改显示设置后请重新连接。",
  needs_consent: "请在工作机的被控端允许本次桌面共享。",
  ready: "鼠标移向这台电脑时全屏显示桌面，沿原路移回即可返回。",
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

export function DesktopConsent({ snapshot, run }: {
  snapshot: EngineSnapshot;
  run: (fn: () => Promise<unknown>) => Promise<void>;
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
  async function change() {
    setPending(true);
    try {
      await run(() => invoke("allow_desktop", { allowed: !allowed, generation: snapshot.grant_id }));
    } finally {
      setPending(false);
    }
  }
  const driver = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/26.12.3";
  return (
    <section className="desktop-mode desktop-consent">
      <strong>无屏模式 · {desktopLabel[status]}</strong>
      <p className="panel-desc">
        {status === "no_display" || status === "unsupported" || status === "paused"
          ? guidance[status]
          : `${snapshot.desktop_virtual ? "虚拟显示器" : "当前显示器"} · ${snapshot.client_connected_host} 可在授权后查看已登录桌面。断开后需重新授权。`}
      </p>
      <div className="desktop-actions">
        <button
          className="key-btn key-btn-sm"
          disabled={pending || (!allowed && status !== "needs_consent")}
          onClick={change}
        >
          {allowed ? "撤销画面授权" : "允许本次桌面共享"}
        </button>
        <button className="key-btn key-btn-sm" onClick={() => run(() => openUrl(driver))}>
          下载管理器
        </button>
        <button className="key-btn key-btn-sm" disabled={checking} onClick={manager}>
          {checking ? "核验中…" : "选择并打开管理器"}
        </button>
      </div>
      <p className="panel-desc" role="status">
        {message || "Windows x64 · 请选择官方 VirtualDriverControl-2.0.1-x64.exe。安装和卸载在管理器中完成。"}
      </p>
    </section>
  );
}
