import React, { useEffect, useState } from "react";
import {
  AlertTriangle,
  ArrowDownCircle,
  CheckCircle2,
  Keyboard,
  Moon,
  RefreshCw,
  RotateCcw,
  Save,
  Scissors,
  ShieldCheck,
  Sun,
  Wrench,
} from "lucide-react";
import { AppConfig, CrossOsKeyMode, EdgeModifierGate, EngineSnapshot } from "../types";
import { AutoUpdaterState } from "../hooks/useAutoUpdater";
import { SpotlightCard } from "./SpotlightCard";
import { ToggleSwitch } from "./ToggleSwitch";

interface Props {
  snapshot: EngineSnapshot;
  theme: "light" | "dark";
  updater: AutoUpdaterState;
  repairingPerms?: boolean;
  elevatingAdmin?: boolean;
  onRepairMacAccessibility?: () => void;
  onRelaunchAsAdmin?: () => void;
  onRelaunchApp?: () => void;
  onToggleTheme: () => void;
  onSaveConfig: (cfg: AppConfig) => void;
}

const MODIFIER_CODES = new Set([
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "ShiftLeft",
  "ShiftRight",
  "MetaLeft",
  "MetaRight",
]);

function domEventToHotkeyString(e: KeyboardEvent): string | null {
  if (MODIFIER_CODES.has(e.code)) return null;
  let keyToken: string | null = null;
  if (/^Key([A-Z])$/.test(e.code)) {
    keyToken = e.code.slice(3);
  } else if (/^Digit([0-9])$/.test(e.code)) {
    keyToken = e.code.slice(5);
  } else if (/^F([1-9]|1[0-2])$/.test(e.code)) {
    keyToken = e.code;
  } else {
    const map: Record<string, string> = {
      Space: "Space",
      PrintScreen: "PrintScreen",
      Insert: "Insert",
      Delete: "Delete",
      Home: "Home",
      End: "End",
      PageUp: "PageUp",
      PageDown: "PageDown",
      ArrowUp: "Up",
      ArrowDown: "Down",
      ArrowLeft: "Left",
      ArrowRight: "Right",
      Minus: "-",
      Equal: "=",
      BracketLeft: "[",
      BracketRight: "]",
      Backslash: "\\",
      Semicolon: ";",
      Quote: "'",
      Backquote: "`",
      Comma: ",",
      Period: ".",
      Slash: "/",
    };
    keyToken = map[e.code] ?? null;
  }
  if (!keyToken) return null;

  const isStandaloneFn = /^F([1-9]|1[0-2])$/.test(keyToken) || keyToken === "PrintScreen";
  const hasMod = e.ctrlKey || e.altKey || e.shiftKey || e.metaKey;
  if (!hasMod && !isStandaloneFn) return null;

  const parts: string[] = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  if (e.metaKey) parts.push("Meta");
  parts.push(keyToken);
  return parts.join("+");
}

export const SettingsTab: React.FC<Props> = ({
  snapshot,
  theme,
  updater,
  repairingPerms = false,
  elevatingAdmin = false,
  onRepairMacAccessibility,
  onRelaunchAsAdmin,
  onRelaunchApp,
  onToggleTheme,
  onSaveConfig,
}) => {
  const [draft, setDraft] = useState<AppConfig>(snapshot.config);
  const [dirty, setDirty] = useState(false);
  const [savedNotice, setSavedNotice] = useState(false);
  const [recordingSnipKey, setRecordingSnipKey] = useState(false);
  const [hotkeyHint, setHotkeyHint] = useState<string | null>(null);

  const configSig = JSON.stringify(snapshot.config);
  useEffect(() => {
    if (!dirty) {
      setDraft(snapshot.config);
    }
  }, [configSig, dirty]);

  useEffect(() => {
    if (!recordingSnipKey) return;
    const onKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") {
        setRecordingSnipKey(false);
        setHotkeyHint(null);
        return;
      }
      if (MODIFIER_CODES.has(e.code)) return;
      const combo = domEventToHotkeyString(e);
      if (!combo) {
        setHotkeyHint("请搭配 Ctrl / Alt / Shift / Cmd 修饰键，或使用 F1–F12 功能键");
        return;
      }
      setRecordingSnipKey(false);
      setHotkeyHint(null);
      const updated: AppConfig = { ...draft, snip_hotkey: combo };
      setDraft(updated);
      setDirty(false);
      onSaveConfig(updated);
      setSavedNotice(true);
      window.setTimeout(() => setSavedNotice(false), 1800);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [draft, onSaveConfig, recordingSnipKey]);

  const updateDraft = (next: AppConfig) => {
    setDirty(true);
    setDraft(next);
  };

  const handleSave = () => {
    setDirty(false);
    onSaveConfig(draft);
    setSavedNotice(true);
    setTimeout(() => setSavedNotice(false), 1800);
  };

  const warnings = snapshot.diagnostics?.warnings ?? [];
  const logs = snapshot.logs ?? [];

  return (
    <div className="bento-container">
      <div className="bottom-bento" style={{ alignItems: "start" }}>
        {/* Left: Calibration & Preferences */}
        <SpotlightCard delay={0}>
          <div className="panel-head">
            <div>
              <div className="panel-eyebrow">CALIBRATION // PREFERENCES</div>
              <h2 className="panel-title">精工调校与边缘穿越参数</h2>
              <p className="panel-desc">微调驻留延迟、角落防误触保护区、主题与跨系统按键映射</p>
            </div>
            <button className="key-btn key-btn-orange key-btn-sm" onClick={handleSave}>
              {savedNotice ? <CheckCircle2 size={13.5} /> : <Save size={13.5} />}
              {savedNotice ? "已保存" : "保存参数"}
            </button>
          </div>

          <div className="form-grid">
            <div className="field">
              <label>本机显示名称</label>
              <input
                className="recess-input"
                value={draft.device_name}
                onChange={(e) => updateDraft({ ...draft, device_name: e.target.value })}
              />
            </div>
            <div className="field">
              <label>主控监听端口 (TCP/UDP)</label>
              <input
                className="recess-input mono"
                type="number"
                min={1024}
                max={65535}
                value={draft.port}
                onChange={(e) =>
                  updateDraft({ ...draft, port: Number(e.target.value) || 24800 })
                }
              />
            </div>
            <div className="field">
              <label>边缘驻留延迟（毫秒）</label>
              <input
                className="recess-input mono"
                type="number"
                min={0}
                max={500}
                value={draft.edge_switch_delay_ms}
                onChange={(e) =>
                  updateDraft({ ...draft, edge_switch_delay_ms: Number(e.target.value) || 0 })
                }
              />
            </div>
            <div className="field">
              <label>四角关闭按钮防误触死区（px）</label>
              <input
                className="recess-input mono"
                type="number"
                min={0}
                max={200}
                value={draft.corner_dead_zone_px}
                onChange={(e) =>
                  updateDraft({ ...draft, corner_dead_zone_px: Number(e.target.value) || 0 })
                }
              />
            </div>
            <div className="field">
              <label>边缘推动阻力阈值（px）</label>
              <input
                className="recess-input mono"
                type="number"
                min={0}
                max={200}
                value={draft.edge_barrier_threshold_px}
                onChange={(e) =>
                  updateDraft({
                    ...draft,
                    edge_barrier_threshold_px: Math.max(0, Number(e.target.value) || 0),
                  })
                }
              />
            </div>
            <div className="field">
              <label>跨屏修饰键门控</label>
              <select
                className="styled-select"
                value={draft.edge_modifier_gate}
                onChange={(e) =>
                  updateDraft({
                    ...draft,
                    edge_modifier_gate: e.target.value as EdgeModifierGate,
                  })
                }
              >
                <option value="none">自由穿越（无需按键）</option>
                <option value="ctrl">按住 Ctrl 才穿越</option>
                <option value="alt">按住 Alt / Option 才穿越</option>
                <option value="shift">按住 Shift 才穿越</option>
              </select>
            </div>
            <div className="field" style={{ gridColumn: "1 / -1" }}>
              <label>默认文件接收目录</label>
              <input
                className="recess-input mono"
                value={draft.receive_dir}
                onChange={(e) => updateDraft({ ...draft, receive_dir: e.target.value })}
              />
            </div>
          </div>

          <div style={{ marginTop: 14 }}>
            <div className="switch-row">
              <div>
                <div style={{ fontWeight: 650 }}>机身外观主题（暖铝浅色 / 钛灰深色）</div>
                <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                  当前：{theme === "light" ? "暖阳极氧化铝 · 浅色" : "深炭黑钛金 · 深色"}，同步切换系统标题栏
                </div>
              </div>
              <button className="key-btn key-btn-sm" onClick={onToggleTheme}>
                {theme === "light" ? <Moon size={13} /> : <Sun size={13} />}
                {theme === "light" ? "切至深色" : "切至浅色"}
              </button>
            </div>

            <div className="switch-row">
              <div>
                <div style={{ fontWeight: 650 }}>启动时自动检测软件更新</div>
                <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                  后台静默比对 GitHub Releases 最新签名版本
                </div>
              </div>
              <ToggleSwitch
                checked={draft.auto_check_updates}
                ariaLabel="启动时自动检测更新"
                onChange={(next) => {
                  const updated = { ...draft, auto_check_updates: next };
                  setDraft(updated);
                  onSaveConfig(updated);
                }}
              />
            </div>

            <div className="switch-row">
              <div>
                <div style={{ fontWeight: 650 }}>全屏应用防误触自动锁边（游戏 / 视频）</div>
                <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                  检测到全屏独占游戏或全屏视频时，自动屏蔽边缘穿越防止误切屏
                </div>
              </div>
              <ToggleSwitch
                checked={draft.fullscreen_guard_enabled}
                ariaLabel="全屏应用自动防护"
                onChange={(next) => updateDraft({ ...draft, fullscreen_guard_enabled: next })}
              />
            </div>

            <div className="switch-row">
              <div>
                <div style={{ fontWeight: 650 }}>跨屏光学传送门、声呐定位与悬浮进度特效</div>
                <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                  边缘穿越亮起橙绿能量光带，支持 Ctrl+Alt+F 声呐寻标与跨屏文件拖放胶囊
                </div>
              </div>
              <ToggleSwitch
                checked={draft.overlay_effects_enabled}
                ariaLabel="跨屏光学与声呐特效"
                onChange={(next) => updateDraft({ ...draft, overlay_effects_enabled: next })}
              />
            </div>

            <div className="switch-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 9 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
                <div>
                  <div style={{ fontWeight: 650 }}>跨系统键盘按键策略（Mac ↔ Windows）</div>
                  <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                    默认「遵循目标系统原生键位」：操作 Mac 按 Mac 逻辑，操作 Windows 按 Windows 逻辑
                  </div>
                </div>
                <select
                  className="styled-select"
                  style={{ minWidth: 196 }}
                  value={draft.cross_os_key_mode ?? "target_native"}
                  onChange={(e) => {
                    const mode = e.target.value as CrossOsKeyMode;
                    const updated: AppConfig = {
                      ...draft,
                      cross_os_key_mode: mode,
                      swap_ctrl_meta_for_macos: mode === "swap_ctrl_meta",
                    };
                    setDraft(updated);
                    setDirty(false);
                    onSaveConfig(updated);
                  }}
                >
                  <option value="target_native">遵循目标系统原生键位（推荐）</option>
                  <option value="swap_ctrl_meta">智能快捷键同步（Ctrl ↔ Cmd）</option>
                  <option value="physical_mac">拇指物理位置对齐（Alt ↔ Cmd）</option>
                </select>
              </div>
              <div
                className="tactile-row mono"
                style={{
                  padding: "7px 11px",
                  fontSize: 11,
                  color: "var(--ink-secondary)",
                  justifyContent: "flex-start",
                  gap: 10,
                  flexWrap: "wrap",
                }}
              >
                {(draft.cross_os_key_mode ?? "target_native") === "target_native" ? (
                  <>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Mac：</strong>
                      Ctrl→⌃Control · Win→⌘Cmd · Alt→⌥Option · CapsLock→中英切换
                    </span>
                    <span style={{ opacity: 0.45 }}>|</span>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Win：</strong>
                      Control→Ctrl · ⌘Cmd→Win · ⌥Option→Alt · CapsLock→大小写
                    </span>
                  </>
                ) : draft.cross_os_key_mode === "swap_ctrl_meta" ? (
                  <>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Mac：</strong>
                      Ctrl→⌘Cmd · Win→⌃Control · Alt→⌥Option
                    </span>
                    <span style={{ opacity: 0.45 }}>|</span>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Win：</strong>
                      ⌘Cmd→Ctrl · Control→Win · ⌥Option→Alt
                    </span>
                  </>
                ) : (
                  <>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Mac：</strong>
                      Ctrl→⌃Control · Win→⌥Option · Alt(空格旁)→⌘Cmd
                    </span>
                    <span style={{ opacity: 0.45 }}>|</span>
                    <span>
                      <strong style={{ color: "var(--ink-primary)" }}>控 Win：</strong>
                      Control→Ctrl · ⌥Option→Win · ⌘Cmd→Alt
                    </span>
                  </>
                )}
              </div>
            </div>

            <div className="switch-row" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 12 }}>
                <div>
                  <div style={{ fontWeight: 650, display: "flex", alignItems: "center", gap: 6 }}>
                    <Scissors size={13.5} color="var(--signal-orange)" />
                    全局自由截图与跨屏贴图快捷键
                  </div>
                  <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                    默认 Ctrl+Alt+A，自动在当前鼠标所在电脑触发；点击右侧按钮按下组合键即时生效
                  </div>
                </div>
                <div style={{ display: "flex", alignItems: "center", gap: 6, flexShrink: 0 }}>
                  <button
                    type="button"
                    className={`key-btn key-btn-sm mono ${
                      recordingSnipKey ? "key-btn-orange" : ""
                    }`}
                    style={{ minWidth: 126, justifyContent: "center" }}
                    onClick={() => {
                      setHotkeyHint(null);
                      setRecordingSnipKey((v) => !v);
                    }}
                  >
                    {recordingSnipKey
                      ? "请按下组合键..."
                      : draft.snip_hotkey || "已停用"}
                  </button>
                  <button
                    type="button"
                    className="key-btn key-btn-sm"
                    title="恢复默认 Ctrl+Alt+A"
                    onClick={() => {
                      setRecordingSnipKey(false);
                      setHotkeyHint(null);
                      const updated: AppConfig = { ...draft, snip_hotkey: "Ctrl+Alt+A" };
                      setDraft(updated);
                      setDirty(false);
                      onSaveConfig(updated);
                    }}
                  >
                    <RotateCcw size={12} /> 恢复默认
                  </button>
                </div>
              </div>
              {hotkeyHint && (
                <div style={{ fontSize: 11.5, color: "var(--signal-orange)", fontWeight: 600 }}>
                  {hotkeyHint}
                </div>
              )}
            </div>

            <div className="switch-row">
              <div>
                <div style={{ fontWeight: 650 }}>关闭窗口时最小化至系统托盘</div>
                <div style={{ fontSize: 11.5, color: "var(--ink-secondary)", marginTop: 2 }}>
                  后台静默运行，随时从右下角托盘唤出或退出
                </div>
              </div>
              <ToggleSwitch
                checked={draft.minimize_to_tray_on_close}
                ariaLabel="最小化到托盘"
                onChange={(next) => updateDraft({ ...draft, minimize_to_tray_on_close: next })}
              />
            </div>
          </div>
        </SpotlightCard>

        {/* Right: Auto-Updater + Diagnostics + OLED System Log */}
        <div className="side-deck">
          {/* Software Auto-Update Module */}
          <SpotlightCard delay={0.04}>
            <div className="panel-head" style={{ marginBottom: 12 }}>
              <div>
                <div className="panel-eyebrow">OTA UPDATER // GITHUB RELEASES</div>
                <h2 className="panel-title">版本与自动更新</h2>
              </div>
              <span className="tag-chip mono">v{updater.currentVersion}</span>
            </div>

            <div className="tactile-row" style={{ marginBottom: 10 }}>
              <div>
                <div style={{ fontWeight: 650, fontSize: 12.5 }}>
                  {updater.status === "checking"
                    ? "正在连接 GitHub 检测最新版本..."
                    : updater.status === "available" && updater.availableUpdate
                    ? `发现新版本 v${updater.availableUpdate.version}`
                    : updater.status === "downloading"
                    ? `正在下载更新包 (${updater.downloadProgress}%)`
                    : updater.status === "installing"
                    ? "校验签名并安装中，即将重启..."
                    : updater.status === "up-to-date"
                    ? "当前已是最新版本"
                    : updater.status === "error"
                    ? "检测更新失败"
                    : "已接入自动签名更新通道"}
                </div>
                <div style={{ fontSize: 11, color: "var(--ink-muted)", marginTop: 2 }}>
                  源：wenhpoe/crosslink-kvm
                  {updater.lastCheckedAt ? ` · 上次检测 ${updater.lastCheckedAt}` : ""}
                </div>
              </div>

              {updater.status === "available" ? (
                <button
                  className="key-btn key-btn-orange key-btn-sm"
                  onClick={() => updater.setModalOpen(true)}
                >
                  <ArrowDownCircle size={13} /> 立即更新
                </button>
              ) : (
                <button
                  className="key-btn key-btn-sm"
                  disabled={
                    updater.status === "checking" ||
                    updater.status === "downloading" ||
                    updater.status === "installing"
                  }
                  onClick={() => updater.checkForUpdate(false)}
                >
                  <RefreshCw size={12.5} /> 检查更新
                </button>
              )}
            </div>

            {(updater.status === "downloading" || updater.status === "installing") && (
              <div className="meter-track" style={{ marginBottom: 8 }}>
                <div
                  className="meter-fill"
                  style={{ width: `${updater.downloadProgress}%` }}
                />
              </div>
            )}

            {updater.error && (
              <div className="warn-callout">
                <AlertTriangle size={14} style={{ flexShrink: 0, marginTop: 1 }} />
                <span>{updater.error}</span>
              </div>
            )}
          </SpotlightCard>

          <SpotlightCard delay={0.07}>
            <div className="panel-head">
              <div>
                <div className="panel-eyebrow">DIAGNOSTICS // SECURITY</div>
                <h2 className="panel-title">系统驱动与安全指纹</h2>
              </div>
              <div style={{ display: "flex", gap: 5, flexWrap: "wrap", justifyContent: "flex-end" }}>
                <span className={`tag-chip ${snapshot.diagnostics.capture_ready ? "ok" : ""}`}>
                  捕获:{snapshot.diagnostics.capture_ready ? "OK" : "NO"}
                </span>
                <span className={`tag-chip ${snapshot.diagnostics.inject_ready ? "ok" : ""}`}>
                  注入:{snapshot.diagnostics.inject_ready ? "OK" : "NO"}
                </span>
                {snapshot.local_os === "windows" && (
                  <span className={`tag-chip ${snapshot.diagnostics.is_elevated ? "ok" : "orange"}`}>
                    {snapshot.diagnostics.is_elevated ? "管理员权限" : "普通权限"}
                  </span>
                )}
              </div>
            </div>

            <div className="list-stack" style={{ marginBottom: 12 }}>
              <div className="tactile-row">
                <span style={{ color: "var(--ink-secondary)", fontSize: 12 }}>运行平台</span>
                <span className="mono" style={{ fontWeight: 650 }}>
                  {(snapshot.diagnostics?.os ?? "unknown").toUpperCase()} ·{" "}
                  {snapshot.diagnostics?.display_server ?? "Native"}
                </span>
              </div>
              {snapshot.local_os === "windows" && (
                <div className="tactile-row">
                  <span style={{ color: "var(--ink-secondary)", fontSize: 12 }}>进程权限级别</span>
                  <span
                    style={{
                      fontWeight: 650,
                      fontSize: 12,
                      color: snapshot.diagnostics.is_elevated
                        ? "var(--signal-green)"
                        : "var(--signal-orange)",
                    }}
                  >
                    {snapshot.diagnostics.is_elevated
                      ? "管理员权限（可操控任务管理器等高权限窗口）"
                      : "普通权限（任务管理器等窗口会被 UIPI 拦截）"}
                  </span>
                </div>
              )}
              <div className="tactile-row">
                <span style={{ color: "var(--ink-secondary)", fontSize: 12 }}>设备指纹</span>
                <span className="mono" style={{ fontWeight: 650 }}>
                  {snapshot.local_fingerprint}
                </span>
              </div>
              <div className="tactile-row">
                <span style={{ color: "var(--ink-secondary)", fontSize: 12 }}>本机 MAC (WoL)</span>
                <span className="mono" style={{ fontWeight: 650 }}>
                  {snapshot.local_mac_address || "未检测到"}
                </span>
              </div>
              <div className="tactile-row">
                <span style={{ color: "var(--ink-secondary)", fontSize: 12 }}>随航副屏引擎</span>
                <span className="mono" style={{ fontWeight: 650 }}>
                  {snapshot.local_virtual_display_supported
                    ? "原生 CGVirtualDisplay"
                    : "扩展 / 屏幕流引擎"}
                </span>
              </div>
            </div>

            {warnings.length > 0 ? (
              <div className="list-stack">
                {warnings.map((w, i) => (
                  <div key={i} className="warn-callout">
                    <AlertTriangle size={15} style={{ flexShrink: 0, marginTop: 1 }} />
                    <span>{w}</span>
                  </div>
                ))}
              </div>
            ) : (
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 7,
                  color: "var(--signal-green)",
                  fontWeight: 600,
                  fontSize: 12.5,
                }}
              >
                <CheckCircle2 size={15} /> 全部系统底层权限就绪
              </div>
            )}
            {snapshot.local_os === "windows" &&
              !snapshot.diagnostics.is_elevated &&
              onRelaunchAsAdmin && (
                <div style={{ display: "flex", gap: 8, marginTop: 12 }}>
                  <button
                    className="key-btn key-btn-orange key-btn-sm"
                    style={{ flex: 1 }}
                    disabled={elevatingAdmin}
                    onClick={onRelaunchAsAdmin}
                  >
                    <ShieldCheck size={13} />
                    {elevatingAdmin ? "等待系统 UAC 确认..." : "以管理员身份重启"}
                  </button>
                </div>
              )}
            {snapshot.local_os === "macos" && onRepairMacAccessibility && (
              <div style={{ display: "flex", gap: 8, marginTop: 12 }}>
                <button
                  className="key-btn key-btn-orange key-btn-sm"
                  style={{ flex: 1 }}
                  disabled={repairingPerms}
                  onClick={onRepairMacAccessibility}
                >
                  <Wrench size={12.5} />
                  {repairingPerms ? "正在封签并重置权限..." : "一键修复 macOS 签名与权限"}
                </button>
                {onRelaunchApp && (
                  <button className="key-btn key-btn-sm" onClick={onRelaunchApp}>
                    <RefreshCw size={12} /> 重启应用
                  </button>
                )}
              </div>
            )}
          </SpotlightCard>

          <SpotlightCard delay={0.1}>
            <div className="panel-head" style={{ marginBottom: 10 }}>
              <div>
                <div className="panel-eyebrow">GLOBAL HOTKEYS // ANYTIME</div>
                <h2 className="panel-title">
                  <Keyboard size={14.5} color="var(--signal-orange)" /> 全局热键速查
                </h2>
              </div>
            </div>
            <div className="shortcut-grid">
              <div className="shortcut-item">
                <span>自由截图与跨屏贴图</span>
                <kbd>{draft.snip_hotkey || "已停用"}</kbd>
              </div>
              <div className="shortcut-item">
                <span>剪贴板时光机浮窗</span>
                <kbd>Ctrl+Alt+V</kbd>
              </div>
              <div className="shortcut-item">
                <span>Handoff 瞬移网页/文本</span>
                <kbd>Ctrl+Alt+B</kbd>
              </div>
              <div className="shortcut-item">
                <span>声呐光环寻找光标</span>
                <kbd>Ctrl+Alt+F</kbd>
              </div>
              <div className="shortcut-item">
                <span>全网联动一键锁屏</span>
                <kbd>Ctrl+Alt+L</kbd>
              </div>
              <div className="shortcut-item" style={{ gridColumn: "1 / -1" }}>
                <span>紧急把鼠标键盘焦点拉回本机</span>
                <kbd>Ctrl+Alt+Esc</kbd>
              </div>
            </div>
          </SpotlightCard>

          <SpotlightCard delay={0.13}>
            <div className="panel-head" style={{ marginBottom: 10 }}>
              <div>
                <div className="panel-eyebrow">ENGINE TELEMETRY</div>
                <h2 className="panel-title">实时运行日志</h2>
              </div>
              <span className="tag-chip">{logs.length} 条</span>
            </div>
            <div className="oled-log">
              {logs.length === 0 ? (
                <div style={{ color: "#71717a" }}>暂无运行日志</div>
              ) : (
                logs
                  .slice()
                  .reverse()
                  .map((log, i) => (
                    <div key={i}>
                      <span style={{ color: "#71717a" }}>[{log.timestamp}]</span>{" "}
                      <span
                        style={{
                          color:
                            log.level === "error"
                              ? "#f87171"
                              : log.level === "warn"
                              ? "#fbbf24"
                              : "#ea4c1d",
                          fontWeight: 650,
                        }}
                      >
                        {log.level.toUpperCase()}
                      </span>{" "}
                      <span>{log.message}</span>
                    </div>
                  ))
              )}
            </div>
          </SpotlightCard>
        </div>
      </div>
    </div>
  );
};
