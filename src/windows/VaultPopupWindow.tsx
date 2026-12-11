import React, { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { FileText, Folder, Image as ImageIcon, Pin, Search, Trash2, X } from "lucide-react";
import { EngineSnapshot, VaultItem } from "../types";

export const VaultPopupWindow: React.FC = () => {
  const [items, setItems] = useState<VaultItem[]>([]);
  const [query, setQuery] = useState("");
  const [selectedIdx, setSelectedIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const loadSnapshot = async () => {
    try {
      const snap = await invoke<EngineSnapshot>("get_snapshot");
      setItems(snap.vault_items ?? []);
    } catch {
      // ignore
    }
  };

  useEffect(() => {
    document.documentElement.setAttribute("data-transparent-window", "true");
    document.documentElement.style.background = "transparent";
    document.body.style.background = "transparent";
    const rootEl = document.getElementById("root");
    if (rootEl) {
      rootEl.style.background = "transparent";
    }
    loadSnapshot();
    inputRef.current?.focus();

    const unSnap = listen<EngineSnapshot>("crosslink://snapshot", (ev) => {
      setItems(ev.payload.vault_items ?? []);
    });
    const unFocus = listen("crosslink://vault-focus", () => {
      loadSnapshot();
      setQuery("");
      setSelectedIdx(0);
      setTimeout(() => inputRef.current?.focus(), 30);
    });
    return () => {
      unSnap.then((f) => f());
      unFocus.then((f) => f());
    };
  }, []);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return items;
    return items.filter(
      (i) =>
        i.summary.toLowerCase().includes(q) ||
        (i.full_text?.toLowerCase().includes(q) ?? false) ||
        i.source_device.toLowerCase().includes(q)
    );
  }, [items, query]);

  useEffect(() => {
    setSelectedIdx((idx) => Math.min(idx, Math.max(0, filtered.length - 1)));
  }, [filtered.length]);

  const handlePaste = async (item: VaultItem) => {
    try {
      await invoke("paste_vault_item", { itemId: item.id, autoPaste: true });
    } catch {
      // ignore
    }
  };

  const handleClose = () => {
    getCurrentWindow().hide().catch(() => {});
  };

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        handleClose();
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        setSelectedIdx((i) => Math.min(filtered.length - 1, i + 1));
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        setSelectedIdx((i) => Math.max(0, i - 1));
      } else if (e.key === "Enter" && filtered[selectedIdx]) {
        e.preventDefault();
        handlePaste(filtered[selectedIdx]);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [filtered, selectedIdx]);

  return (
    <div
      style={{
        height: "100vh",
        padding: 10,
        boxSizing: "border-box",
        background: "transparent",
      }}
    >
      <div
        style={{
          height: "100%",
          borderRadius: 18,
          background: "linear-gradient(180deg, #1d1f26 0%, #13151a 100%)",
          border: "1.5px solid rgba(255,255,255,0.14)",
          boxShadow: "0 20px 50px rgba(0,0,0,0.58)",
          color: "#f2f0eb",
          display: "flex",
          flexDirection: "column",
          overflow: "hidden",
        }}
      >
        {/* Top Search Bar (draggable) */}
        <div
          data-tauri-drag-region
          style={{
            display: "flex",
            alignItems: "center",
            gap: 10,
            padding: "13px 16px",
            borderBottom: "1px solid rgba(255,255,255,0.08)",
          }}
        >
          <Search size={16} color="#ea4c1d" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="搜索跨机剪贴板时光机（回车直接粘贴 · Esc 退出）..."
            style={{
              flex: 1,
              background: "transparent",
              border: "none",
              outline: "none",
              color: "#fcfbf8",
              fontSize: 13.5,
            }}
          />
          <span
            style={{
              fontFamily: "JetBrains Mono, Consolas, monospace",
              fontSize: 10,
              color: "#a1a1aa",
              padding: "2px 6px",
              borderRadius: 5,
              background: "rgba(255,255,255,0.07)",
            }}
          >
            {filtered.length} 条
          </span>
          <button
            onClick={handleClose}
            style={{
              border: "none",
              background: "transparent",
              color: "#a1a1aa",
              cursor: "pointer",
              display: "grid",
              placeItems: "center",
            }}
          >
            <X size={15} />
          </button>
        </div>

        {/* Scrollable Vault Feed */}
        <div style={{ flex: 1, overflowY: "auto", padding: 10, display: "flex", flexDirection: "column", gap: 6 }}>
          {filtered.length === 0 ? (
            <div style={{ textAlign: "center", padding: "64px 20px", color: "#71717a", fontSize: 13 }}>
              暂无匹配的跨机剪贴板记录
            </div>
          ) : (
            filtered.map((item, idx) => {
              const active = idx === selectedIdx;
              return (
                <div
                  key={item.id}
                  onMouseEnter={() => setSelectedIdx(idx)}
                  onClick={() => handlePaste(item)}
                  style={{
                    padding: "10px 12px",
                    borderRadius: 11,
                    cursor: "pointer",
                    background: active ? "rgba(234,76,29,0.16)" : "rgba(255,255,255,0.03)",
                    border: active
                      ? "1px solid rgba(234,76,29,0.6)"
                      : "1px solid rgba(255,255,255,0.06)",
                    display: "flex",
                    alignItems: "center",
                    gap: 11,
                  }}
                >
                  <div
                    style={{
                      width: 34,
                      height: 34,
                      borderRadius: 8,
                      background: "rgba(255,255,255,0.06)",
                      display: "grid",
                      placeItems: "center",
                      flexShrink: 0,
                      overflow: "hidden",
                    }}
                  >
                    {item.kind === "image" && item.image_thumb_url ? (
                      <img
                        src={item.image_thumb_url}
                        alt=""
                        style={{ width: "100%", height: "100%", objectFit: "cover" }}
                      />
                    ) : item.kind === "image" ? (
                      <ImageIcon size={15} color="#22c55e" />
                    ) : item.kind === "files" ? (
                      <Folder size={15} color="#f97316" />
                    ) : (
                      <FileText size={15} color="#60a5fa" />
                    )}
                  </div>

                  <div style={{ flex: 1, minWidth: 0 }}>
                    <div
                      style={{
                        fontSize: 12.5,
                        fontWeight: 600,
                        color: "#fcfbf8",
                        whiteSpace: "nowrap",
                        overflow: "hidden",
                        textOverflow: "ellipsis",
                      }}
                    >
                      {item.summary}
                    </div>
                    <div
                      style={{
                        marginTop: 3,
                        fontSize: 10.5,
                        color: "#a1a1aa",
                        fontFamily: "JetBrains Mono, Consolas, monospace",
                      }}
                    >
                      {item.source_device} · {item.timestamp}
                      {item.pinned ? " · ★ 已置顶" : ""}
                    </div>
                  </div>

                  <div style={{ display: "flex", gap: 4 }}>
                    <button
                      title={item.pinned ? "取消置顶" : "置顶常用"}
                      onClick={(e) => {
                        e.stopPropagation();
                        invoke("toggle_vault_pin", { itemId: item.id }).catch(() => {});
                      }}
                      style={{
                        border: "none",
                        background: item.pinned ? "rgba(234,76,29,0.28)" : "rgba(255,255,255,0.07)",
                        color: item.pinned ? "#ff7a52" : "#a1a1aa",
                        borderRadius: 6,
                        width: 26,
                        height: 26,
                        display: "grid",
                        placeItems: "center",
                        cursor: "pointer",
                      }}
                    >
                      <Pin size={12} />
                    </button>
                    <button
                      title="删除"
                      onClick={(e) => {
                        e.stopPropagation();
                        invoke("delete_vault_item", { itemId: item.id }).catch(() => {});
                      }}
                      style={{
                        border: "none",
                        background: "rgba(255,255,255,0.07)",
                        color: "#a1a1aa",
                        borderRadius: 6,
                        width: 26,
                        height: 26,
                        display: "grid",
                        placeItems: "center",
                        cursor: "pointer",
                      }}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </div>

        {/* Bottom Shortcut Legend */}
        <div
          style={{
            padding: "8px 14px",
            borderTop: "1px solid rgba(255,255,255,0.07)",
            display: "flex",
            justifyContent: "space-between",
            alignItems: "center",
            fontSize: 11,
            color: "#71717a",
            fontFamily: "JetBrains Mono, Consolas, monospace",
          }}
        >
          <span>↑↓ 选择 · Enter 立即粘贴 · Ctrl+Alt+V 呼出</span>
          <button
            onClick={() => invoke("clear_vault_unpinned").catch(() => {})}
            style={{
              border: "none",
              background: "transparent",
              color: "#a1a1aa",
              cursor: "pointer",
              fontSize: 11,
            }}
          >
            清空未置顶
          </button>
        </div>
      </div>
    </div>
  );
};
