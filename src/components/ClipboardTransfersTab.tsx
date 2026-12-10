import React, { useState } from "react";
import { motion } from "framer-motion";
import {
  ArrowDownToLine,
  ArrowUpFromLine,
  CheckCircle2,
  Files,
  FileText,
  FileUp,
  FolderOpen,
  Image as ImageIcon,
} from "lucide-react";
import { AppConfig, EngineSnapshot } from "../types";
import { SpotlightCard } from "./SpotlightCard";
import { ToggleSwitch } from "./ToggleSwitch";

interface Props {
  snapshot: EngineSnapshot;
  onUpdateConfig: (cfg: AppConfig) => void;
  onPickAndSendFiles: (targetDeviceId: string | null) => void;
  onOpenReceiveDir: () => void;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

export const ClipboardTransfersTab: React.FC<Props> = ({
  snapshot,
  onUpdateConfig,
  onPickAndSendFiles,
  onOpenReceiveDir,
}) => {
  const [selectedPeer, setSelectedPeer] = useState<string>("");
  const cfg = snapshot.config;

  const canSend =
    (snapshot.role === "host" && snapshot.peers.length > 0) ||
    (snapshot.role === "client" && snapshot.client_connected_host !== null);

  return (
    <div className="bottom-bento" style={{ alignItems: "start" }}>
      {/* Left: File Transfer Bay */}
      <SpotlightCard delay={0}>
        <div className="panel-head">
          <div>
            <div className="panel-eyebrow">BULK STREAM // SHA-256 VERIFIED</div>
            <h2 className="panel-title">独立通道文件极速互传</h2>
            <p className="panel-desc">
              独立加密数据流传输，不阻塞高频鼠标移动；支持拖放文件到任意窗口区域
            </p>
          </div>
          <button className="key-btn key-btn-sm" onClick={onOpenReceiveDir}>
            <FolderOpen size={13.5} /> 打开目录
          </button>
        </div>

        <div className="drop-bay">
          <motion.div
            className="drop-badge-icon"
            animate={{ y: [0, -4, 0] }}
            transition={{ duration: 3, repeat: Infinity, ease: "easeInOut" }}
          >
            <FileUp size={22} />
          </motion.div>
          <div style={{ fontWeight: 700, fontSize: 14, color: "var(--ink-primary)" }}>
            {canSend
              ? "选择本地文件发送，或直接拖入窗口"
              : "请先在「空间桌面」连接至少一台设备"}
          </div>

          <div
            className="input-row"
            style={{ maxWidth: 420, width: "100%", justifyContent: "center" }}
          >
            {snapshot.role === "host" && snapshot.peers.length > 0 && (
              <select
                className="styled-select"
                value={selectedPeer || snapshot.peers[0].device_id}
                onChange={(e) => setSelectedPeer(e.target.value)}
              >
                {snapshot.peers.map((p) => (
                  <option key={p.device_id} value={p.device_id}>
                    目标 · {p.device_name}
                  </option>
                ))}
              </select>
            )}
            <button
              className="key-btn key-btn-orange"
              disabled={!canSend}
              onClick={() =>
                onPickAndSendFiles(
                  snapshot.role === "host"
                    ? selectedPeer || snapshot.peers[0]?.device_id || null
                    : null
                )
              }
            >
              <FileUp size={14} /> 选择文件发送
            </button>
          </div>

          <div style={{ fontSize: 11.5, color: "var(--ink-muted)" }}>
            接收目录：<span className="mono">{cfg.receive_dir}</span>
          </div>
        </div>

        {snapshot.transfers.length > 0 && (
          <div className="list-stack" style={{ marginTop: 16 }}>
            {snapshot.transfers.map((tr) => {
              const pct =
                tr.total_bytes > 0
                  ? Math.min(100, Math.round((tr.transferred_bytes / tr.total_bytes) * 100))
                  : tr.status === "completed"
                  ? 100
                  : 0;
              return (
                <motion.div
                  key={tr.transfer_id}
                  initial={{ opacity: 0, y: 8 }}
                  animate={{ opacity: 1, y: 0 }}
                  className="tactile-row"
                  style={{ flexDirection: "column", alignItems: "stretch" }}
                >
                  <div
                    style={{
                      display: "flex",
                      justifyContent: "space-between",
                      alignItems: "center",
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                      {tr.direction === "send" ? (
                        <ArrowUpFromLine size={15} color="#ea4c1d" />
                      ) : (
                        <ArrowDownToLine size={15} color="#149954" />
                      )}
                      <span style={{ fontWeight: 650 }}>
                        {tr.direction === "send"
                          ? `发送至 ${tr.peer_name}`
                          : `接收自 ${tr.peer_name}`}
                      </span>
                      <span className="tag-chip">
                        {tr.completed_files}/{tr.total_files}
                      </span>
                    </div>
                    <div style={{ display: "flex", alignItems: "center", gap: 8, fontSize: 11.5 }}>
                      <span className="mono" style={{ color: "var(--ink-secondary)" }}>
                        {formatBytes(tr.transferred_bytes)} / {formatBytes(tr.total_bytes)}
                      </span>
                      {tr.status === "completed" && (
                        <span className="tag-chip ok">
                          <CheckCircle2 size={11.5} /> SHA-256
                        </span>
                      )}
                    </div>
                  </div>
                  {tr.current_file && tr.status === "inprogress" && (
                    <div style={{ fontSize: 11.5, color: "var(--ink-muted)" }}>
                      {tr.current_file} ({pct}%)
                    </div>
                  )}
                  <div className="meter-track">
                    <div className="meter-fill" style={{ width: `${pct}%` }} />
                  </div>
                </motion.div>
              );
            })}
          </div>
        )}
      </SpotlightCard>

      {/* Right: Clipboard Matrix + Live History */}
      <SpotlightCard delay={0.07}>
        <div className="panel-head">
          <div>
            <div className="panel-eyebrow">CLIPBOARD MIRROR // LOOP-FREE</div>
            <h2 className="panel-title">跨机剪贴板同步</h2>
            <p className="panel-desc">自动哈希防回环，支持文字、截图与文件 Ctrl+C / Ctrl+V</p>
          </div>
        </div>

        <div className="switch-row">
          <div>
            <div style={{ fontWeight: 650 }}>同步纯文本</div>
            <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
              任意一台设备复制文字立即双向同步
            </div>
          </div>
          <ToggleSwitch
            checked={cfg.clipboard_sync_text}
            ariaLabel="同步纯文本"
            onChange={(next) => onUpdateConfig({ ...cfg, clipboard_sync_text: next })}
          />
        </div>

        <div className="switch-row">
          <div>
            <div style={{ fontWeight: 650 }}>同步图片与截图</div>
            <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
              无损 PNG 压缩同步（单张上限 12 MB）
            </div>
          </div>
          <ToggleSwitch
            checked={cfg.clipboard_sync_image}
            ariaLabel="同步图片与截图"
            onChange={(next) => onUpdateConfig({ ...cfg, clipboard_sync_image: next })}
          />
        </div>

        <div className="switch-row">
          <div>
            <div style={{ fontWeight: 650 }}>同步复制的文件</div>
            <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
              自动拉取至目标接收目录并写入系统文件剪贴板
            </div>
          </div>
          <ToggleSwitch
            checked={cfg.clipboard_sync_files}
            ariaLabel="同步复制的文件"
            onChange={(next) => onUpdateConfig({ ...cfg, clipboard_sync_files: next })}
          />
        </div>

        <div style={{ marginTop: 18 }}>
          <div className="panel-eyebrow" style={{ marginBottom: 8 }}>
            RECENT SYNC LOG
          </div>
          {snapshot.clipboard_history.length === 0 ? (
            <div style={{ color: "var(--ink-muted)", fontSize: 12, padding: "8px 0" }}>
              暂无剪贴板同步记录，连接设备后复制任意内容即可实时呈现。
            </div>
          ) : (
            <div className="list-stack">
              {snapshot.clipboard_history.map((item, idx) => (
                <motion.div
                  key={item.id}
                  initial={{ opacity: 0, x: -6 }}
                  animate={{ opacity: 1, x: 0 }}
                  transition={{ delay: idx * 0.03 }}
                  className="tactile-row"
                >
                  <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
                    {item.kind === "text" && <FileText size={15} color="#1d64d8" />}
                    {item.kind === "image" && <ImageIcon size={15} color="#ea4c1d" />}
                    {item.kind === "files" && <Files size={15} color="#149954" />}
                    <div style={{ minWidth: 0 }}>
                      <div
                        style={{
                          fontWeight: 600,
                          whiteSpace: "nowrap",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          maxWidth: 280,
                        }}
                      >
                        {item.summary}
                      </div>
                      <div style={{ fontSize: 11, color: "var(--ink-muted)", marginTop: 2 }}>
                        {item.source_device} · {item.timestamp}
                      </div>
                    </div>
                  </div>
                  <span className="tag-chip">{formatBytes(item.size_bytes)}</span>
                </motion.div>
              ))}
            </div>
          )}
        </div>
      </SpotlightCard>
    </div>
  );
};
