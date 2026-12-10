import React, { useEffect, useState } from "react";
import { motion } from "framer-motion";
import {
  Headphones,
  MonitorUp,
  PictureInPicture2,
  RotateCcw,
  Send,
  SlidersHorizontal,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";
import { ConnectedPeerInfo, PeerProfile } from "../types";
import { ToggleSwitch } from "./ToggleSwitch";

interface Props {
  peer: ConnectedPeerInfo;
  sidecarActive: boolean;
  localVirtualDisplaySupported: boolean;
  onClose: () => void;
  onSaveProfile: (deviceId: string, profile: PeerProfile) => void;
  onOpenPip: (deviceId: string, deviceName: string) => void;
  onToggleSidecar: (deviceId: string) => void;
  onHandoff: (deviceId: string) => void;
}

export const PeerControlModal: React.FC<Props> = ({
  peer,
  sidecarActive,
  localVirtualDisplaySupported,
  onClose,
  onSaveProfile,
  onOpenPip,
  onToggleSidecar,
  onHandoff,
}) => {
  const [profile, setProfile] = useState<PeerProfile>(peer.profile);

  useEffect(() => {
    setProfile(peer.profile);
  }, [peer.device_id, peer.profile]);

  const commit = (next: PeerProfile) => {
    setProfile(next);
    onSaveProfile(peer.device_id, next);
  };

  const vuPct = Math.min(100, Math.round(peer.audio_level * 100));

  return (
    <motion.div
      className="modal-backdrop"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0 }}
      onClick={onClose}
    >
      <motion.div
        className="update-modal"
        style={{ maxWidth: 500 }}
        initial={{ opacity: 0, scale: 0.94, y: 14 }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        exit={{ opacity: 0, scale: 0.95, y: 10 }}
        transition={{ type: "spring", stiffness: 440, damping: 32 }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="panel-head" style={{ marginBottom: 2 }}>
          <div>
            <div className="panel-eyebrow">
              PER-DEVICE CALIBRATION // {peer.os.toUpperCase()}
            </div>
            <h2 className="panel-title">
              <SlidersHorizontal size={15} color="var(--signal-orange)" />
              {peer.device_name}
            </h2>
            <p className="panel-desc mono" style={{ fontSize: 11.5 }}>
              {peer.ip} · {peer.screen.virtual_width}×{peer.screen.virtual_height}
              {peer.mac_address ? ` · MAC ${peer.mac_address}` : ""}
            </p>
          </div>
          <button className="key-icon-btn" title="关闭" onClick={onClose}>
            <X size={14} />
          </button>
        </div>

        {/* Section 1: Pro Ergonomics */}
        <div className="modal-section">
          <div className="modal-section-head">
            <span className="panel-eyebrow" style={{ margin: 0 }}>
              PRO ERGONOMICS // 独立指针与滚轮手感度
            </span>
            <button
              className="key-btn key-btn-sm"
              style={{ padding: "3px 8px", fontSize: 11 }}
              title="恢复默认手感度"
              onClick={() =>
                commit({
                  ...profile,
                  sensitivity: 1.0,
                })
              }
            >
              <RotateCcw size={11} /> 1.00×
            </button>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 10, margin: "8px 0 12px" }}>
            <span style={{ fontSize: 12, fontWeight: 600, minWidth: 74 }}>光标灵敏度</span>
            <input
              type="range"
              className="hardware-slider"
              min={0.3}
              max={3.0}
              step={0.05}
              value={profile.sensitivity}
              onChange={(e) => setProfile({ ...profile, sensitivity: Number(e.target.value) })}
              onMouseUp={() => onSaveProfile(peer.device_id, profile)}
              onTouchEnd={() => onSaveProfile(peer.device_id, profile)}
            />
            <span className="tag-chip mono" style={{ minWidth: 50, justifyContent: "center" }}>
              {profile.sensitivity.toFixed(2)}×
            </span>
          </div>

          <div className="switch-row" style={{ padding: "8px 0" }}>
            <div>
              <div style={{ fontWeight: 650, fontSize: 12.5 }}>反转垂直滚轮（自然滚动）</div>
              <div style={{ fontSize: 11, color: "var(--ink-secondary)" }}>
                跨 Windows ↔ macOS 自动保持上下滚动肌肉记忆一致
              </div>
            </div>
            <ToggleSwitch
              checked={profile.invert_scroll_y}
              ariaLabel="反转垂直滚轮"
              onChange={(next) => commit({ ...profile, invert_scroll_y: next })}
            />
          </div>

          <div className="switch-row" style={{ padding: "8px 0" }}>
            <div>
              <div style={{ fontWeight: 650, fontSize: 12.5 }}>反转水平滚轮</div>
              <div style={{ fontSize: 11, color: "var(--ink-secondary)" }}>
                时间轴、代码与表格横向滚动方向镜像翻转
              </div>
            </div>
            <ToggleSwitch
              checked={profile.invert_scroll_x}
              ariaLabel="反转水平滚轮"
              onChange={(next) => commit({ ...profile, invert_scroll_x: next })}
            />
          </div>

          <div className="switch-row" style={{ padding: "8px 0 0" }}>
            <div>
              <div style={{ fontWeight: 650, fontSize: 12.5 }}>
                鼠标侧键切换 macOS 桌面空间
                {peer.os === "macos" && (
                  <span className="tag-chip orange" style={{ marginLeft: 6, padding: "1px 5px" }}>
                    MAC 专属
                  </span>
                )}
              </div>
              <div style={{ fontSize: 11, color: "var(--ink-secondary)" }}>
                将前进/后退侧键映射为 Ctrl+← / Ctrl+→ 切换工作空间
              </div>
            </div>
            <ToggleSwitch
              checked={profile.side_buttons_as_spaces}
              ariaLabel="侧键切换桌面空间"
              onChange={(next) => commit({ ...profile, side_buttons_as_spaces: next })}
            />
          </div>
        </div>

        {/* Section 2: LAN Audio Bridge Per-Peer Mixer */}
        <div className="modal-section">
          <div className="modal-section-head">
            <span
              className="panel-eyebrow"
              style={{ margin: 0, display: "inline-flex", alignItems: "center", gap: 5 }}
            >
              <Headphones size={12} color="var(--signal-orange)" /> LAN AUDIO MIXER // 独立声道混音
            </span>
            <span className={`tag-chip ${peer.audio_streaming ? "ok" : ""}`}>
              {peer.audio_streaming
                ? "音频流实时接入"
                : peer.audio_supported
                ? "待开启音频聚合"
                : "对端无音频捕获设备"}
            </span>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 10, marginTop: 9 }}>
            <button
              className={`key-icon-btn ${profile.audio_muted ? "muted-active" : ""}`}
              title={profile.audio_muted ? "取消静音" : "静音此设备"}
              onClick={() => commit({ ...profile, audio_muted: !profile.audio_muted })}
            >
              {profile.audio_muted ? (
                <VolumeX size={14} color="var(--signal-orange)" />
              ) : (
                <Volume2 size={14} />
              )}
            </button>
            <input
              type="range"
              className="hardware-slider"
              min={0}
              max={1.5}
              step={0.05}
              value={profile.audio_volume}
              onChange={(e) => setProfile({ ...profile, audio_volume: Number(e.target.value) })}
              onMouseUp={() => onSaveProfile(peer.device_id, profile)}
              onTouchEnd={() => onSaveProfile(peer.device_id, profile)}
            />
            <span className="tag-chip mono" style={{ minWidth: 48, justifyContent: "center" }}>
              {Math.round(profile.audio_volume * 100)}%
            </span>
          </div>

          <div className="vu-meter-track" style={{ marginTop: 9 }}>
            <div
              className="vu-meter-fill"
              style={{
                width: `${profile.audio_muted ? 0 : vuPct}%`,
              }}
            />
          </div>
        </div>

        {/* Section 3: Live PiP, Sidecar & Handoff */}
        <div className="modal-section">
          <div className="modal-section-head" style={{ marginBottom: 9 }}>
            <span className="panel-eyebrow" style={{ margin: 0 }}>
              DISPLAY & HANDOFF // 随航副屏与实时接力
            </span>
            {localVirtualDisplaySupported && (
              <span className="tag-chip ok">CGVirtualDisplay</span>
            )}
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "repeat(3, 1fr)", gap: 8 }}>
            <button
              className="key-btn key-btn-sm"
              onClick={() => {
                onOpenPip(peer.device_id, peer.device_name);
                onClose();
              }}
            >
              <PictureInPicture2 size={13} />
              画中画 PiP
            </button>

            <button
              className={`key-btn key-btn-sm ${sidecarActive ? "key-btn-orange" : ""}`}
              onClick={() => onToggleSidecar(peer.device_id)}
            >
              <MonitorUp size={13} />
              {sidecarActive ? "关闭副屏" : "随航副屏"}
            </button>

            <button
              className="key-btn key-btn-sm"
              onClick={() => {
                onHandoff(peer.device_id);
                onClose();
              }}
            >
              <Send size={13} />
              Handoff
            </button>
          </div>
        </div>
      </motion.div>
    </motion.div>
  );
};
