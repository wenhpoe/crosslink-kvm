# CrossLink KVM 跨平台工程踩坑与稳定性沉淀

本文档系统复盘 CrossLink KVM 从 `v0.1.0` 迭代到 `v0.3.4` 期间在 Windows、macOS、Linux 底层系统 API、网络延迟与 Tauri/WebView2 并发模型中踩过的关键工程难题与最终架构级解法，供后续维护者避坑与延续设计约束。

---

## 1. Windows 平台底层稳定性沉淀

### 1.1 反复切屏后光标卡死右上角 / 主控光标消失（`v0.2.3`）
- **根因**：早期仅依赖 `WH_MOUSE_LL` 计算鼠标位移，并在业务线程中直接调用 `SetCursorPos` 回弹锚点；高刷新率鼠标事件与跨线程 `SetCursorPos` 竞态，导致回弹偏移被误当成真实位移，反复触发边缘切换甚至隐藏光标未恢复。
- **解法**：
  1. 主控远控期间全面升级为 **Win32 Raw Input（`WM_INPUT`）** 直接读取硬件相对位移 `(dx, dy)`，与屏幕光标位置完全解耦。
  2. 所有锚点回弹（`WM_APP_WARP_ANCHOR`）与退出复位（`WM_APP_EXIT_WARP`）统一通过 `PostMessageW` 投递回钩子消息线程串行执行，彻底消除跨线程竞态；且进入远控时先原子置 `captured = true` 再执行回弹。

### 1.2 点击「贴图」或「被控 → 主控」拖贴图导致 Windows 彻底卡死（`v0.3.1` & `v0.3.4`）
- **根因 A（WebView2 STA 死锁）**：在同步 `#[tauri::command] fn`（运行在主 UI 线程）中直接创建新 `WebviewWindow` 会阻塞 Windows STA 消息泵，与 WebView2 COM 初始化相互等待形成死锁。
- **根因 B（同标签 `close()` + `build()` 死锁 + 并发双发竞态）**：
  - 早期所有悬浮贴图使用固定标签 `pin-{pin_id}`；被控端拖动时，8ms `crosslink-pin-drag` 线程与主控发来的 `PinEdgeProbe` 并发读取 `store.pins.lock().get()`（未原子移除），向主控连发两条相同 `pin_id` 的 `PinImage`！
  - 主控收到第 2 条时执行 `existing.close()`（在 WebView2 上是异步 `WM_CLOSE`），紧接着立即调用 `WebviewWindowBuilder::new(app, "pin-{pin_id}", ...).build()`，触发 WebView2 / Tao 窗口注册表硬死锁；且 `OpenPin` 同步跑在 `EngineEvent` 广播循环中导致整个事件总线卡死。
- **解法（架构铁律）**：
  1. 所有涉及窗口创建/销毁的 Tauri 命令必须为 `async fn`；后台事件触发 `open_pin_window` 必须走 `tokio::task::spawn_blocking`，绝不在 `EngineEvent` 主循环或主线程同步建窗。
  2. 每个贴图窗口使用单调递增全局唯一标签 `pin-<id>-<seq>`，永不复写正在关闭中的标签；建窗完成后校验 `store.pins` 所有权防止竞态孤儿窗口；关闭窗口采用「立即 `hide()` + 延迟 `45ms` 异步 `close()`」；`CloseRequested` 按精确 `rec.window_label == label` 清理。
  3. `trigger_pin_edge_handoff` 必须在 `store.pins` 互斥锁内**原子 `.remove(pin_id)`**，保证并发触发时至多一方胜出。

### 1.3 返回主控端瞬间误反弹 & 误重捕（`v0.3.4`）
- **根因**：`WindowsCaptureHandle::exit_remote_mode` 曾无条件清空 `local_left_down = false`；当用户按住左键从被控拖贴图/文件回主控时，钩子误以为左键已松开，立刻把刚回入的光标又弹回被控端，或让主控 OLE 捕获条误重捕传入的拖拽。
- **解法**：`exit_remote_mode` 通过 `is_left_button_down()` 保留真实物理左键状态写入 `local_left_down`，同步置 `drag_catch_suppressed = phys_left_down` 直到物理左键真正释放；并结合引擎全局 `last_switch_ms` 冷却（`220ms`/`180ms`）与 `20px` 回入边距彻底根治反弹。

### 1.4 透明 Overlay 抢焦闪烁与小贴图右键菜单裁切（`v0.2.1` & `v0.3.2`）
- **解法**：Windows `#overlay` 使用 `WS_EX_NOACTIVATE` 非激活置顶展示，防止切屏光门抢走当前应用输入焦点；贴图右键菜单与多设备选择器改用 Tauri OS 原生 `win.popup_menu(&menu)` + `app.on_menu_event` 分发，彻底脱离窗口边界裁切限制。

---

## 2. macOS 平台底层稳定性沉淀

### 2.1 应用提示「已损坏」及更新后 TCC 辅助功能持续显示未授权（`v0.2.2`）
- **根因**：未签名或每次构建 CDHash 变更的 `.app` 会导致 macOS Gatekeeper 拦截及 TCC 数据库中的旧授权条目失效（UI 开关仍显示勾选，但 `AXIsProcessTrusted()` 返回 `false`）。
- **启动与更新**保留系统授权。缺少辅助功能时，每个版本至多请求一次原生授权提示。手动修复先检查当前授权，跳过已授权应用，保留已有的完整签名，重置前再次检查授权。Tauri 更新包的签名只用于校验更新文件。跨版本保持 macOS 应用身份需要稳定的 Developer ID Application 签名和一致的应用标识，临时签名无法保证该行为。
- **运行期间**主控等待 Mac 被控端报告权限后再允许切入。权限通知因控制队列满而未发送时，下次检测重新尝试。已接管的设备撤销授权时收回焦点，恢复授权后保持本机焦点，等待用户再次移入。
- **会话恢复**在角色切换、暂停及停止时原子替换配置文件。退出只释放运行资源。升级旧配置时按设备和运行标识检查最近的本地脱敏记录，区分托盘退出和主动停止。无法确认时保持停止。

### 2.2 macOS 作为主控端无法过渡到 Windows（`v0.2.8` & `v0.3.3`）
- **根因汇总**：
  1. 非 root 桌面应用使用 `kCGHIDEventTap` 在 macOS Sonoma/Sequoia 上容易被系统限流或静默挂起。
  2. 早期全屏检测通过遍历顶层窗口矩形对比屏幕尺寸判断，导致开启「自动隐藏菜单栏」或窗口最大化时被误判为全屏而拦截边缘穿越。
  3. Retina 缩放屏触控板惯性减速停在边缘存在 `1–2px` 亚像素误差，且部分设备相对位移字段仅在整型或浮点字段之一有值。
- **解法**：
  1. 优先创建会话级 `kCGSessionEventTap`（失败才回退 `kCGHIDEventTap`），并新增 30ms 守护线程自动重启用被系统暂停的 Tap 且在光标静止于边缘时补发 `LocalMouseMove`（左键按下时不补发）。
  2. 全屏检测优先读取 Accessibility 原生 `AXFullScreen` 属性，精准区分真正全屏空间与普通最大化窗口；一键修复同步请求 `CGRequestListenEventAccess`。
  3. 边缘容差提升至 `2px`，双路读取 `Double` / `Integer` 相对位移，并通过 `CGEventSourceSetLocalEventsSuppressionInterval(0.0)` 消除 `CGWarpMouseCursorPosition` 默认带来的 `250ms` 硬件事件抑制。

### 2.3 macOS 被控端跨屏拖贴图断连 & 快速拖文件漏检（`v0.3.3` & `v0.3.4`）
- **根因 A**：`CGEventSourceButtonState(HID_SYSTEM_STATE, Left)` 只反映本机物理硬件按键，无法感知主控通过 `CGEventPost` 注入的左键按下，导致被控端贴图拖动 50ms 后自动断开。
  - **解法**：`is_left_button_down()` 同时检查 `COMBINED_SESSION_STATE || HID_SYSTEM_STATE`。
- **根因 B**：`MacClientFileDragWatcher` 早期在 `down && !was_down` 时调用 `PasteboardSynchronize(pb)` 清基线，若 Finder 在 25ms 轮询间隔内起拖，变更标志 `K_PASTEBOARD_MODIFIED` 会被直接吞掉。
  - **解法**：改在鼠标**释放瞬间**以及**空闲每 250ms** 同步剪贴板基线，按下起拖瞬间不再吞掉变更标志。

### 2.4 macOS WKWebView 标签页纯黑空白（`v0.2.7`）
- **教训**：WKWebView 对复杂嵌套 `backdrop-filter` / `overflow` 合成层及特定 CSS 动画存在 GPU 纹理丢失风险；修复时精简合成层并为根视图包裹 `ErrorBoundary`，避免单组件异常导致整窗黑屏。

---

## 3. 网络延迟、双向拖放与内存治理沉淀

### 3.1 消除局域网 Wi-Fi 偶发 `200ms+` 延迟尖峰（`v0.2.6`）
- **根因**：Apple Silicon / 现代 Wi-Fi 网卡在无频繁下行包时会快速进入 802.11 DTIM 省电休眠（周期 100–200ms），且纯 TCP 丢包重传与剪贴板/文件消息共用连接会造成队头阻塞。
- **解法**：
  1. 鼠标高频相对位移与音频走独立加密 UDP 快车道；
  2. 当主控焦点落在某个对端时，UDP 快车道自动启用 `90ms` 41 字节加密微心跳保活网卡不入睡（焦点离开自动降频省电），同时计算 EWMA 线级真实 RTT；
  3. 被控端控制分发器实现 0 `.await` 零队头阻塞，且 `ClipboardImage` 大图自动分流至 `BulkTransfer`。

### 3.2 双向跨屏拖文件「被控 → 主控」提前落盘陷阱（`v0.3.4`）
- **根因**：主控鼠标在被控端起拖文件回主控 → 主控收到 `FileDragStart` 后向被控发 `ControlMessage::Leave` → 被控 `Leave` 调用 `injector.release_all()` 释放了虚拟左键 → 被控文件监听误以为用户松手，25ms 后发回一个合成 `ControlMessage::FileDragDrop` → 主控立刻把文件掉在边缘！
- **解法**：在 `IncomingFileDrag` 上记录 `watch_local_lbutton: bool`；当主控接管焦点且 `is_left_button_down()` 仍为 `true` 时，直接忽略来自被控端的合成 `FileDragDrop`，由主控自己的 30Hz 追踪器在用户真正松开物理左键时精准落盘。

### 3.3 长期运行零内存泄漏设计原则（`v0.2.5` & `v0.3.1`）
- 绝不在后台轮询线程中反复编码无损 PNG：剪贴板监听先比对轻量哈希/序列号，变动时才解码。
- 所有缓存结构必须设置明确硬上限：`ClipboardVault`（`60/80` 条、原始 PNG `≤ 24 MiB` / `6` 张、单条文本 `≤ 256 KiB`）、悬浮贴图（`MAX_OPEN_PINS = 10`）、音频回调零堆分配、`#snip` 三层 Canvas 池化复用零 React 重渲染。
