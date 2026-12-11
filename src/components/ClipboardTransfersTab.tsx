import React, { useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { motion } from "framer-motion";
import {
  ArrowDownToLine,
  ArrowUpFromLine,
  Check,
  CheckCircle2,
  Copy,
  ExternalLink,
  Files,
  FileText,
  FileUp,
  FolderOpen,
  Image as ImageIcon,
  Pin,
  Search,
  Trash2,
} from "lucide-react";
import { AppConfig, EngineSnapshot } from "../types";
import { SpotlightCard } from "./SpotlightCard";
import { ToggleSwitch } from "./ToggleSwitch";

interface Props {
  snapshot: EngineSnapshot;
  onUpdateConfig: (cfg: AppConfig) => void;
  onPickAndSendFiles: (targetDeviceId: string | null) => void;
  onOpenReceiveDir: () => void;
  onOpenVaultPopup: () => void;
  onCopyVaultItem: (itemId: string) => void;
  onToggleVaultPin: (itemId: string) => void;
  onDeleteVaultItem: (itemId: string) => void;
  onClearVaultUnpinned: () => void;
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
  onOpenVaultPopup,
  onCopyVaultItem,
  onToggleVaultPin,
  onDeleteVaultItem,
  onClearVaultUnpinned,
}) => {
  const [selectedPeer, setSelectedPeer] = useState<string>("");
  const [vaultQuery, setVaultQuery] = useState("");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const cfg = snapshot.config;

  const filteredVault = useMemo(() => {
    const q = vaultQuery.trim().toLowerCase();
    const list = snapshot.vault_items.filter((item) => {
      if (!q) return true;
      return (
        item.summary.toLowerCase().includes(q) ||
        (item.full_text && item.full_text.toLowerCase().includes(q)) ||
        item.source_device.toLowerCase().includes(q)
      );
    });
    return list.sort((a, b) => Number(b.pinned) - Number(a.pinned));
  }, [snapshot.vault_items, vaultQuery]);

  const handleCopyItem = (id: string) => {
    onCopyVaultItem(id);
    setCopiedId(id);
    window.setTimeout(() => {
      setCopiedId((prev) => (prev === id ? null : prev));
    }, 1500);
  };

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
                  {tr.status === "completed" && tr.saved_paths && tr.saved_paths.length > 0 && (
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: 8,
                        marginTop: 2,
                      }}
                    >
                      <span
                        className="mono"
                        style={{
                          fontSize: 11,
                          color: "var(--ink-secondary)",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          whiteSpace: "nowrap",
                        }}
                        title={tr.saved_paths[0]}
                      >
                        📁 {tr.saved_paths[0]}
                      </span>
                      <button
                        className="key-btn key-btn-sm"
                        style={{ flexShrink: 0, padding: "2px 8px", fontSize: 11 }}
                        onClick={() => invoke("open_local_path", { path: tr.saved_paths[0] })}
                      >
                        <FolderOpen size={11.5} /> 打开所在目录
                      </button>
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

      {/* Right: Clipboard Matrix + Unified Clipboard Vault */}
      <SpotlightCard delay={0.07}>
        <div className="panel-head">
          <div>
            <div className="panel-eyebrow">CLIPBOARD VAULT // LOOP-FREE TIMELINE</div>
            <h2 className="panel-title">跨机剪贴板同步与时光机</h2>
            <p className="panel-desc">自动哈希防回环，持久化多机历史，随时按 Ctrl+Alt+V 悬浮粘贴</p>
          </div>
          <button
            className="key-btn key-btn-orange key-btn-sm"
            title="呼出全局 Spotlight 剪贴板悬浮窗 (Ctrl+Alt+V)"
            onClick={onOpenVaultPopup}
          >
            <ExternalLink size={12.5} /> 悬浮窗
          </button>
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
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              marginBottom: 9,
              gap: 8,
            }}
          >
            <div className="panel-eyebrow" style={{ margin: 0 }}>
              UNIFIED VAULT HISTORY ({filteredVault.length}/{snapshot.vault_items.length})
            </div>
            {snapshot.vault_items.length > 0 && (
              <button
                className="key-btn key-btn-sm"
                style={{ padding: "3px 8px", fontSize: 11 }}
                onClick={onClearVaultUnpinned}
              >
                <Trash2 size={11} /> 清空未置顶
              </button>
            )}
          </div>

          <div style={{ position: "relative", marginBottom: 10 }}>
            <Search
              size={13.5}
              style={{
                position: "absolute",
                left: 11,
                top: "50%",
                transform: "translateY(-50%)",
                color: "var(--ink-muted)",
                pointerEvents: "none",
              }}
            />
            <input
              className="recess-input"
              style={{ paddingLeft: 32, paddingTop: 7, paddingBottom: 7, fontSize: 12.5 }}
              placeholder="搜索历史文字、截图来源或设备名称..."
              value={vaultQuery}
              onChange={(e) => setVaultQuery(e.target.value)}
            />
          </div>

          {filteredVault.length === 0 ? (
            <div style={{ color: "var(--ink-muted)", fontSize: 12, padding: "10px 0" }}>
              {snapshot.vault_items.length === 0
                ? "暂无剪贴板时光机记录，复制任意文字、截图或文件后将自动归档于此。"
                : "没有匹配当前关键词的剪贴板记录。"}
            </div>
          ) : (
            <div className="list-stack" style={{ maxHeight: 330, overflowY: "auto", paddingRight: 2 }}>
              {filteredVault.map((item, idx) => (
                <motion.div
                  key={item.id}
                  initial={{ opacity: 0, x: -6 }}
                  animate={{ opacity: 1, x: 0 }}
                  transition={{ delay: Math.min(idx * 0.02, 0.2) }}
                  className="tactile-row"
                  style={{
                    cursor: "pointer",
                    borderColor: item.pinned ? "rgba(234, 76, 29, 0.35)" : undefined,
                  }}
                  onClick={() => handleCopyItem(item.id)}
                >
                  <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0, flex: 1 }}>
                    {item.kind === "image" && item.image_thumb_url ? (
                      <img
                        src={item.image_thumb_url}
                        alt=""
                        className="vault-thumb-sm"
                      />
                    ) : (
                      <div className="vault-icon-box">
                        {item.kind === "text" && <FileText size={14} color="#1d64d8" />}
                        {item.kind === "image" && <ImageIcon size={14} color="#ea4c1d" />}
                        {item.kind === "files" && <Files size={14} color="#149954" />}
                      </div>
                    )}
                    <div style={{ minWidth: 0, flex: 1 }}>
                      <div
                        style={{
                          fontWeight: 600,
                          fontSize: 12.5,
                          whiteSpace: "nowrap",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                        }}
                        title={item.full_text || item.summary}
                      >
                        {item.summary}
                      </div>
                      <div style={{ fontSize: 11, color: "var(--ink-muted)", marginTop: 2 }}>
                        {item.source_device} · {item.timestamp} · {formatBytes(item.size_bytes)}
                      </div>
                    </div>
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 4, flexShrink: 0 }}>
                    <button
                      className="key-icon-btn"
                      style={{ width: 26, height: 26 }}
                      title="复制到本机剪贴板"
                      onClick={(e) => {
                        e.stopPropagation();
                        handleCopyItem(item.id);
                      }}
                    >
                      {copiedId === item.id ? (
                        <Check size={12} color="#149954" />
                      ) : (
                        <Copy size={12} />
                      )}
                    </button>
                    <button
                      className="key-icon-btn"
                      style={{
                        width: 26,
                        height: 26,
                        color: item.pinned ? "var(--signal-orange)" : undefined,
                      }}
                      title={item.pinned ? "取消置顶" : "置顶保留"}
                      onClick={(e) => {
                        e.stopPropagation();
                        onToggleVaultPin(item.id);
                      }}
                    >
                      <Pin size={12} />
                    </button>
                    <button
                      className="key-icon-btn"
                      style={{ width: 26, height: 26 }}
                      title="删除此条记录"
                      onClick={(e) => {
                        e.stopPropagation();
                        onDeleteVaultItem(item.id);
                      }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </motion.div>
              ))}
            </div>
          )}
        </div>
      </SpotlightCard>
    </div>
  );
};
