# CrossLink KVM 版本变更日志（Changelog）

本文档完整记录 CrossLink KVM 从 `v0.1.0` 至 `v0.3.15` 的功能演进、底层重构与稳定性修复。

---

## [v0.3.15] — 2026-12-15
### 无屏扩展屏优先与对应侧单屏共用回退、RDP 会话自检与虚拟屏体验优化
- **无屏模式「扩展屏优先 + 对应侧单屏共用」智能适配**：
  - 主控端与无屏机均为多屏时优先尝试双/多扩展屏；当无屏机仅单屏，或副屏在建连/采集/首帧超时（2.5s）/窗口展示异常时，自动回退为单屏共用：无屏在左侧即与主控最左侧屏共用，无屏在右侧即与主控最右侧屏共用（上方/下方按鼠标穿越所在屏匹配），主控其余显示器保持原桌面。
  - 单屏共用退出返回主控时，跨两屏拼缝直接平滑滑入相邻主控屏，不再跳回最外侧边缘；收到 `ScreenUpdate` 或重连后自动清除回退冷却，重新优先尝试扩展屏。
- **Windows 无屏采集与 RDP 会话诊断加固**：
  - 新增 `is_remote_desktop_session()` / `is_input_desktop_accessible()` 检测与采集失败结构化日志（`desktop.send_failed`、`desktop.recv_ended`、`desktop.present_ended`、`desktop.multi_fallback`）；被控端处于最小化/断开的 RDP 会话或锁屏安全桌面时快速失败并明确提示，DXGI 编码异常时自动降级至 GDI 采集。
  - 将 Windows 显示器枚举上限提升至 `512`（兼容高索引 `\\.\DISPLAY49+`），扩充虚拟显示器驱动识别（`GameViewer`、`RDPIDD`、`OrayIDD`、`Parsec` 等），并在被控端无屏卡片内醒目提示 RDP 风险。
- **权限配置、驱动入口与 UI 细节修复**：
  - 新增 [src-tauri/capabilities/desktop.json](src-tauri/capabilities/desktop.json) 最小权限声明，修复 `desktop` / `desktop-*` 窗口事件监听权限报错，保证无屏画布内 UIPI 告警条可靠送达。
  - 修复 [src-tauri/src/display_driver.rs](src-tauri/src/display_driver.rs) 中 PowerShell 可执行路径含非法控制字符导致的签名校验失败；已有可用显示器时将 MTT VDD 管理器收进可选折叠区，说明插显卡欺骗器或已有虚拟屏无需额外安装。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.15/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.14] — 2026-12-14
### Windows 一键管理员提权重启、远程 UIPI 提醒 & 双扩展屏无屏热插拔修复
- **修复双扩展屏 / 虚拟显示器无屏模式无法展示（误报「尚未就绪」/ `NoDisplay`）**：
  - 修复 Windows `desktop_outputs()` 仅检测 `iDevNum=0` 且要求 `EDD_GET_DEVICE_INTERFACE_NAME` 非空导致虚拟显示器（MTT VDD / IddCx）副屏或非 PnP 面板被丢弃并误判为 `NoDisplay` 的问题；支持多索引活跃面板探测与稳定适配器 ID 兜底。
  - 修复混 DPI / 动态扩展屏下 `get_screen_info()` 与 `EnumDisplayMonitors` 坐标偏差导致 `valid_screen()` 误拒的问题，直接由活跃显示器外接矩形原子计算虚拟桌面边界。
  - 新增被控端 2 秒显示器热插拔自动同步（支持 `0→1`、`1→2` 扩展屏切换与分辨率变更）：自动刷新 `local_screen` / `outputs` 并向主控发送 `ScreenUpdate`，已授权会话扩展副屏免重新授权且不再卡死在 `NoDisplay`；主控端支持显示器热插拔自动预热副屏无屏窗口、双屏冷启动防误超时，以及按具体原因（无显示输出 / 等待工作机授权 / 显示参数异常等）弹出清晰可操作提示。
- **Windows 权限状态指示与一键 UAC「以管理员身份重启」**：在被控端无屏卡片、「精工调校 → 系统驱动与安全指纹」面板及 Windows 托盘菜单新增进程权限状态徽章与一键「以管理员身份重启」入口；采用标准 Windows UAC 提权与 `--wait-pid` 无缝交接机制，确保原进程优雅释放 `24800` 端口、钩子与 WebView2 锁后由管理员实例接管并自动恢复会话与无屏自动授权，完整支持操控任务管理器等高权限窗口。
- **被控端 Windows UIPI 实时检测 & 主控/无屏顶栏告警**：普通权限 Windows 被控端在接收远程 TCP/UDP 键鼠输入时限流检测管理员前台窗口（管理员进程下 0 开销），命中 UIPI 拦截后通过向后兼容的 `ControlMessage::InputBlockedByUipi`（握手能力标记 `CLK-DS01HV5\0U1`，完全兼容旧端）实时上报主控端；主控端浮层与全屏无屏画布顶部均弹出醒目非阻塞琥珀色告警条（不受装饰特效开关影响）。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.14/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.13] — 2026-12-14
### 紧急修复无屏模式切入瞬间黑屏与切回主屏黑屏残留
- **修复切回主屏后无屏窗口残留黑屏**：修复 `v0.3.12` 中 Windows 无屏窗口先调用 `SetWindowPos(..., SWP_SHOWWINDOW)` 绕过 `window.show()` 导致 Tao 内部 `WindowFlags::VISIBLE` 保持 `false`、致使 `set_focus()` 与退出时 `hide()` 静默失效的问题；改为统一经由 `window.show()` 同步状态后再置顶定位，并增加 Win32 `ShowWindow(SW_HIDE)` 双重兜底与早退路径全量隐藏。
- **修复切入无屏 ~500ms 后画面瞬间刷黑**：修复前端在解码队列抖动/关键帧恢复 `continue` 分支后重复上报已确认 `rendered` 序号、导致引擎 `confirm_frame_for` 误判会话失效并退出渲染循环调用 `clearStage()` 刷黑的缺陷；同时提高 GPU 解码队列容忍阈值（`5 → 10`）并新增关键帧恢复单测保护。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.13/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.12] — 2026-12-14
### 双/多扩展屏无屏模式（Desktop v5）与重启自动授权
- **双屏 / 多屏无屏扩展模式（Desktop v5）**：主控与无屏 Windows 工作机均为多屏（1–4 块，支持 Virtual Display Driver 多虚拟屏）时，切入无屏机后主控全部显示器 1:1 同步变身无屏工作机的双/多扩展屏；每块屏独立 DXGI 采集、独立加密 `ChannelKind::Desktop` 通道与独立 H.264 / 无损 PNG 编码，突破单路 4096px 编码上限且副屏静止 0 带宽。
- **跨异形双屏 0ms 原生硬件光标与分段线性映射**：主控与工作机分辨率/高宽比不同时按屏分段线性映射实现中缝 0 偏移；L 型/高低错位双屏自动关闭矩形 `ClipCursor` 束缚并保留每块边缘屏的角落防误触死区；多窗口按本机屏数预热并采用无边框 `HWND_TOPMOST` 混 DPI 精准定位；完全向后兼容单屏与 `v1–v4` 旧端。
- **无屏工作机重启 / 重连自动授权**：被控端无屏卡片新增「开启重启自动授权」开关，按已通过 6 位 PIN 加密认证的主控 `device_id` 持久化可信主控列表；重启电脑、软件重开或断网重连后自动允许桌面共享，并支持开机虚拟显示器延迟挂载后的自动检测与即时授权。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.12/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.11] — 2026-12-14
### 无屏模式 0ms 原生硬件光标、实时手势同步与最小化跨屏修复
- **Windows 主控 0ms 原生硬件光标（无屏模式）**：Windows 主控切入无屏工作机后直接使用本机 OS 硬件光标（`ClipCursor` + `WM_MOUSEMOVE` 透传），原生跟手、保留系统加速与高刷新率；按内容区 `object-fit: contain` 精确映射并在中段向外推边退出，完全兼容异形屏/超宽屏。
- **实时远程 Windows 光标手势同步（Desktop v4）**：工作机侧通过 `GetCursorInfo` / `GetIconInfo` 低开销采集标准光标（I-beam 输入框、手型链接、双向缩放、十字、等待等）及自定义 RGBA 光标并走独立控制通道实时同步到主控渲染，向后兼容旧版协议。
- **加密 UDP 绝对坐标快车道（`TAG_MOUSE_ABS`）**：新增单调递增序号防乱序 UDP 绝对坐标通道与 500Hz 最新坐标合并，点击/滚轮前自动 TCP 保序同步，彻底消除高速移动排队滞后。
- **彻底修复桌面端窗口最小化后无法跨屏**：
  - 主动退出 Windows 11 EcoQoS 能效节流与后台计时器降频（`ProcessPowerThrottling`）及 macOS App Nap，提权 Win32 钩子线程，禁用隐藏 WebView2 原生遮挡冻结，无屏窗展示前自动 `unminimize()`。
  - 修复 Windows `is_foreground_fullscreen()` 对最小化后露出的无边框最大化应用/桌面工具误判为全屏游戏的问题（引入 `SHQueryUserNotificationState` 与 `WS_MAXIMIZE`/`WS_THICKFRAME`/`WS_EX_TOOLWINDOW` 精确分类）。
  - 新增 40ms Win32 钩子自愈看门狗（静默脱钩自动重装 + 边缘补发）、左键卡死状态自动清零、`WM_DISPLAYCHANGE` 分辨率热刷新与前台管理员窗口（Windows UIPI）拦截浮层提示。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.11/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.10] — 2026-12-14
### 无屏模式原画级清晰度引擎与鼠标定位修复
- **彻底修复鼠标左右跳动与定位偏移**：无屏模式改由有序 TCP 控制通道直接发送精确绝对坐标 `MouseMoveAbs`，修正 `(width - 1)` 归一化精度，并将主控坐标锁定为唯一权威光源，彻底消除 UDP 相对漂移及视频帧回拉引起的光标左右横跳。
- **1:1 原生分辨率原画与 H.264 画质拉满**：修复 macOS Retina `scale_factor` 识别，默认保留工作机 1:1 原生分辨率（最高 4K `3840×2160`），并将 H.264 调优至局域网原画参数（45–80 Mbps、`MaxQP = 18`、High Profile CABAC）。
- **真无损 PNG 静态原画 + DXGI 脏矩形局部无损补丁（Desktop v3）**：大幅运动停顿 80ms 后补发 Bit-for-Bit 无损 PNG 原画整帧（超高熵照片回退 4:4:4 `q=97`）；进入原画态后的打字、闪烁光标、悬停高亮与菜单等小区域变化（≤ 18% 面积）直接发局部无损 PNG 补丁，不再退回 4:2:0 模糊文字，且完全向后兼容 `v0.3.9` 与 `v0.3.7` 协议。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.10/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.9] — 2026-12-14
### 无屏模式硬件 H.264 远程桌面引擎与竖线修复
- **彻底修复 `v0.3.8` 整屏竖线**：修正 Windows WIC JPEG 编码器 32bpp→24bpp BGR 格式协商错位，强制校验像素格式并新增逐像素 RGB 解码校验单测。
- **GPU 零拷贝 H.264 视频流（最高 4K 60fps 原生清晰度）**：Windows 工作机基于 DXGI Desktop Duplication + D3D11 VideoProcessor (BGRA→NV12) + Media Foundation H.264 MFT（自动优先 NVENC / QuickSync / AMF 硬件编码，无硬编或异构显卡自动回退），按主控实际物理分辨率 1:1 原生传输，不再强压至 1080p。
- **动态 60fps + 静态 180ms 4:4:4 锐化补帧**：运动期走全双工滑动窗口 H.264 视频流（消除每帧 Stop-and-Wait RTT 停等），静止 180ms 后自动补发 1 帧 4:4:4 原生高清静态帧提升文字锐利度，静止期仅发极小心跳包。
- **主控端 WebCodecs 硬件解码**：`DesktopWindow.tsx` 接入 `VideoDecoder` Annex-B 硬件解码，支持动态 SPS codec 提取、断帧自动 IDR 自愈与不支持 WebCodecs 环境的自动回退，并保持对旧版 v1 协议完全向后兼容。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.9/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.8] — 2026-12-14
### 无屏模式低延迟优化
- **采集与编码加速（Windows 工作机）**：改用常驻 DXGI Desktop Duplication + WIC SIMD 原生 JPEG 编码（保留 GDI DIBSection 自动回退），跳过静态画面重复编码，并将动态帧率上限提升至 60 FPS，同时按网络耗时自适应调节画质。
- **网络与主控渲染零轮询**：桌面画面通道启用 WMM `AC_VI` 低延迟 QoS 与原地零拷贝加解密；主控端改用事件驱动二进制 IPC、`createImageBitmap` 后台解码与独立 GPU 光标图层，大幅降低画面与指针操作延迟。
- **窗口预热瞬时切入**：Windows / Linux 主控端预热隐藏无屏窗口，边缘切换无需等待 WebView 冷启动，同时保持与 `v0.3.7` 协议完全兼容。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.8/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.7] — 2026-12-12
### Windows 无屏桌面切换与工具箱调整
- 两端更新后，可在拓扑仪中为 Windows 工作机选择「无屏」。鼠标移过相邻边缘，主控全屏显示工作机桌面，沿原路移回即可返回。
- 工作机须已登录 Windows，只启用一块显示输出（可用虚拟屏），并在本次连接中允许桌面共享。断线重连需重新授权，暂不支持开机或锁屏界面登录。
- 画面就绪后才切换键鼠，连接中断时自动返回主控。按 Ctrl + Alt + Esc 可紧急返回。
- 移除局域网音频聚合和拓扑卡片实时缩略预览，保留画中画和随航副屏。

[查看无屏配置与使用说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.7/docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)

## [v0.3.6] — 2026-12-12
### macOS 权限保护与自动恢复连接
- 更新或重启后，主控端会重新监听原端口，被控端会自动连接上次的主控。主控暂时离线时每隔 3 秒重试，配对被拒绝时停止重试。
- 暂停后退出会保留暂停状态，手动停止共享后保持停止。首次升级若无法确认旧版的共享状态，请手动启动一次所需角色。
- macOS 启动时不再自动重签应用或重置辅助功能权限。手动修复会保留有效授权。控制中途撤销授权后，主控会在收到通知时收回焦点。
- 建议两端同步更新。受 macOS 临时签名限制，升级后系统仍可能要求重新授权。详见[权限排障和恢复连接说明](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.6/docs/USER_GUIDE.md#重启和更新后恢复连接)。

## [v0.3.5] — 2026-12-12
### 本地诊断与跨设备故障排查
- 新增默认开启的本地诊断日志，退出或重启后仍可查阅。覆盖连接与重连、键鼠和焦点切换、剪贴板、文件拖放、截图贴图、音频、借屏、窗口及更新等功能。
- 按时间、设备和传输编号对照两端记录。高频事件按约 10 秒汇总，Rust panic 单独记录，重启时检查上次是否异常中断。
- 日志仅保存在本机，最多保留 7 天，合计上限 100 MiB。日志不记录按键值、配对 PIN、剪贴板正文、文件路径或音视频内容。
- Windows 用户按 `Win + R`，输入 `%LOCALAPPDATA%\CrossLink\logs` 即可查看。其他系统路径见[排障手册](https://github.com/wenhpoe/crosslink-kvm/blob/v0.3.5/docs/USER_GUIDE.md#查看本地诊断日志)。

## [v0.3.4] — 2026-12-11
### 稳定性与核心修复
- **彻底根治「被控端 → 主控端」拖贴图卡死（Windows WebView2 死锁）**：
  - 为每个悬浮贴图窗口分配全局单调递增唯一标签 `pin-<id>-<seq>`，彻底杜绝同一 `pin_id` 往返拖放或并发触发时连续 `close()` + `build()` 引发的 WebView2 死锁。
  - `trigger_pin_edge_handoff` 改为在锁内原子 `.remove(pin_id)`，消除 8ms 拖动线程与 `PinEdgeProbe` 并发双发竞态。
  - `UiActionEvent::OpenPin` 改为 `tokio::task::spawn_blocking` 异步建窗，不再阻塞 `EngineEvent` 主事件分发循环。
  - `CloseRequested` 改为精确校验 `rec.window_label == label`，防止旧窗口延迟关闭误删刚重新打开的同名贴图。
  - 前端 `PinWindow.tsx` 调整为先完成 `crosslink://pin-anchored` / `pin-action` 订阅再拉取数据，消除挂载竞态。
- **全面修复双向连续来回拖放（贴图 & 文件）**：
  - Windows `exit_remote_mode` 保留真实物理左键按下状态并临时抑制主控 OLE 边缘重捕；macOS `exit_remote_mode` 重置拖拽剪贴板变更标记。
  - 引擎新增全局共享跨屏防抖时间戳 `last_switch_ms`（主控进入冷却 `220ms` / 返回冷却 `180ms`），并将回入边距从 `12px` 提升至 `20px`。
  - 主控 `RemoteInput` 边缘保活同步纳入 `carrying_pin_active`；被控端 `crosslink-pin-carry` 在光标离入边超过 `50px` 后解除同边锁定并接入 `PinEdgeProbe`，支持不松手连续折返跨屏拖贴图。
  - 修复「被控 → 主控」跨屏拖文件提前落盘：主控端在接管焦点且物理左键仍按住期间自动忽略被控端因 `Leave` 释放虚拟左键发出的合成 `FileDragDrop`。
  - 修复 macOS `MacClientFileDragWatcher` 在快速起拖（`< 25ms`）时于鼠标按下瞬间清空 `K_PASTEBOARD_MODIFIED` 标志的问题，改为释放时及空闲 250ms 定期同步基线。

---

## [v0.3.3] — 2026-12-11
### 核心修复与新能力
- **彻底修复 macOS 主控端无法过渡到 Windows**：
  - macOS 输入捕获改用标准会话级 `kCGSessionEventTap` 作为首选通道（非 root 桌面应用官方支持），并在 `macos.rs` 中新增 30ms 钩子自愈与边缘补发守护线程。
  - Retina 缩放屏边缘判定容差提升至 `2px`，并双路读取浮点/整数相对位移（`Double` + `Int` 回退）。
  - macOS 全屏防误触改用 Accessibility `AXFullScreen` 属性精准判断，彻底消除自动隐藏菜单栏或最大化窗口被误拦的问题；一键授权修复同步请求 `CGRequestListenEventAccess`（输入监控）。
- **全面打通「被控端 → 主控端」双向跨屏拖贴图与拖文件**：
  - 修复 macOS `is_left_button_down()` 同时检测 `COMBINED_SESSION_STATE || HID_SYSTEM_STATE`，解决主控注入点击在被控端拖动 50ms 断连问题。
  - 新增 `ControlMessage::EdgeDragProbe` 协议与 `ClientFileDragWatcher`（Windows 独立 OLE `IDropTarget` 捕获条 + macOS `Apple CFPasteboard drag` 监听），支持被控端向主控端跨屏拖文件并实时探测主控目标文件夹/桌面/应用窗口落盘。
  - 新增端到端测试 `e2e_v033_client_to_host_file_drag_and_edge_probe`（全量测试增至 28 项）。

---

## [v0.3.2] — 2026-12-11
### 体验优化
- **悬浮贴图右键与设备选择器改用系统原生弹出菜单**：用 Tauri `win.popup_menu(&menu)`（`show_pin_context_menu` / `show_pin_peer_menu`）替代窗口内 DOM 浮层，彻底解决低矮/狭长截图贴图内右键菜单被窗口裁切显示不全的问题，并同步响应深浅主题。

---

## [v0.3.1] — 2026-12-11
### 性能与防卡死重构
- **120fps GPU 三层截图引擎**：将 `#snip` 截屏界面重构为底图层 + 静态标注层 + 动态预览层零 React 重渲染架构，显著降低高分屏拖拽框选与绘制标注时的卡顿。
- **消除 Windows WebView2 STA 死锁**：将所有 Snip/Pin Tauri 命令改为 `async fn`，预池化复用隐藏 `#snip` 窗口并延迟异步销毁关闭的 Pin 窗口，修复点击「贴图」后界面无响应的问题。

---

## [v0.3.0] — 2026-12-11
### 重磅新功能
- **跨设备自由截图、基础标注与悬浮贴图系统**：
  - 新增全局热键（默认 `Ctrl + Alt + A`，支持设置页热修改不重启生效），在当前鼠标所在的任意设备上触发自由框选截屏。
  - 支持基础标注工具（矩形、椭圆、箭头、画笔、马赛克、文字、撤销）与复制到剪贴板、保存 PNG、本机贴图、一键推至对端。
  - 新增置顶悬浮贴图窗口（`#pin`）：滚轮缩放、`Ctrl/Shift+滚轮` 调透明度、90° 旋转、拖拽至屏幕边缘无缝过渡到相邻设备（`BulkMessage::PinImage` + `ControlMessage::PinCarryDrop`），并支持多机经由主控端中继（Client A → Host → Client B）。

---

## [v0.2.8] — 2026-12-11
### 跨平台键位与体验调优
- **全新跨系统键位引擎（`CrossOsKeyMode`）**：默认设为 `TargetNative`（操作 Mac 遵循 Mac 键位，操作 Windows 遵循 Windows 键位），保留 `SwapCtrlMeta` 与 `PhysicalMac` 两种可选模式，支持 `CapsLock`、`FlagsChanged` 左右修饰键独立位检测。
- **反转垂直滚轮默认关闭**：全系统组合默认将 `PeerProfile.invert_scroll_y` 设为 `false`，尊重用户原始滚轮习惯，可在单机精工面板按需开启。

---

## [v0.2.7] — 2026-12-11
### macOS WKWebView 渲染修复
- 修复 macOS 版本切换至「传输与剪贴板」或「精工调校」标签页时 WKWebView 渲染黑屏/空白的问题，引入 `ErrorBoundary` 兜底与渲染层兼容修复。

---

## [v0.2.6] — 2026-12-11
### Wi-Fi 延迟尖峰消除
- 优化加密 UDP 快车道与抗 802.11 DTIM 休眠微心跳策略（操控焦点落在对端时自动切为 `90ms` 活跃心跳，空闲降频），辅以 EWMA 线级 RTT 测量与零队头阻塞客户端分发器，消除局域网 Wi-Fi 下偶发 `200ms+` 延迟抖动。

---

## [v0.2.5] — 2026-12-11
### 性能与防内存溢出全面加固
- 消除剪贴板高频 PNG 轮询造成的 CPU 占用飙升。
- 为剪贴板时光机引入严格 RAM 预算（原始 PNG 内存上限 `24 MiB` / 最多 6 张，自动保留 ~4KB JPEG 缩略图；单条文本上限 `256 KiB`；快照截断至 512 字符防 IPC 膨胀）。
- macOS 截屏升级为原生 `CGDisplayCreateImage`；音频回调改为零堆分配；IPC 事件改为按可见窗口精准投递（`emit_to`）。

---

## [v0.2.4] — 2026-12-11
### 跨屏文件拖放精准落盘
- 新增对端落点实时探测（Windows COM `IShellWindows` / 句柄探测打开的资源管理器目录、macOS AppleScript/AX 探测 Finder 目录、桌面识别与应用窗口识别）。
- 双屏新增跟随鼠标的 Drop Ghost 悬浮预览卡片与落盘结果确认通知（`FileDragTargetUpdate` / `FileDragResult`）。

---

## [v0.2.3] — 2026-12-10
### Windows 稳定性核心升级
- Windows 主控端输入捕获升级为 **Win32 Raw Input（`WM_INPUT`）**，消除反复切屏后光标卡死在被控端右上角或主控端光标消失的问题。
- 将光标锚点回弹与退出复位移至钩子消息线程执行（`WM_APP_WARP_ANCHOR` / `WM_APP_EXIT_WARP`），彻底避免跨线程竞态。

---

## [v0.2.2] — 2026-12-10
### macOS 签名与权限自愈
- 启用 macOS 应用包 Ad-Hoc 签名（`signingIdentity: "-"`），修复 macOS 提示「已损坏」及系统更新后 TCC 辅助功能权限失效问题。
- 新增启动自动检测并按版本自愈修复、前端「一键修复辅助功能权限」按钮，以及主控端基于 `PermissionStatus` 的未授权拦截保护（防止鼠标进入未授权被控端后无法控制）。

---

## [v0.2.1] — 2026-12-10
### 视觉 HUD 与全屏防误触修复
- 修复透明叠加层 `#overlay` 首次切换闪烁黑屏/白屏的问题，Windows 端改为 `WS_EX_NOACTIVATE` 非抢焦展示。
- 增强全屏防误触与 macOS 辅助功能引导弹窗。

---

## [v0.2.0] — 2026-12-10
### 突破性生产力功能大版本
- **光学定位 HUD**：跨屏穿越光门动效（Edge Portal）与 `Ctrl + Alt + F` 声呐光标寻标。
- **专业人体工学**：单设备独立灵敏度、滚轮反转、侧键切换 macOS 桌面空间、全屏防误触与修饰键门控。
- **局域网音频聚合（LAN Audio Bridge）**：被控端系统音频经加密 UDP 实时回传至主控端混音播放。
- **剪贴板时光机（Clipboard Vault）**：`Ctrl + Alt + V` 全局快速搜索与一键回贴。
- **Handoff 快捷接力**：`Ctrl + Alt + B` 一键跨机打开网页/发送文本。
- **实时预览与 Sidecar 借屏**：OLED 缩略监控、独立画中画（PiP）与跨平台扩展屏模式。
- **全网一键锁屏（`Ctrl + Alt + L`）与 Wake-on-LAN 远程唤醒**。
- 同步上线 [Braun × Teenage Engineering 风格产品官网](https://wenhpoe.github.io/crosslink-kvm/)（GitHub Pages 自动部署，动态同步最新 Release）。

---

## [v0.1.2] — 2026-12-10
- 引入 **加密 UDP 超低延迟鼠标快车道** 与首版 **主控 → 被控跨屏文件拖拽**（Windows OLE `IDropTarget` + macOS Drag Pasteboard）。

## [v0.1.1] — 2026-12-10
- 支持在拓扑画布中直接拖拽调整设备位置（包含主控端节点），主控与被控双向同步虚拟拓扑，修复握手帧解析与 macOS 注入兼容性。

## [v0.1.0] — 2026-12-10
- CrossLink KVM 首个跨平台正式版：Rust + Tauri v2 + React/TypeScript、工业精密极简设计风格（含深浅主题切换）、X25519 + ChaCha20-Poly1305 端到端加密、双向剪贴板与独立通道大文件传输、系统托盘与签名 OTA 自动更新。
