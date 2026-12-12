# CrossLink KVM 系统架构与多窗口设计

本文档描述 CrossLink KVM（`v0.3.4`）的整体分层架构、7 个 Rust Workspace Crate 的职责边界、三通道网络数据流、Tauri v2 七类桌面窗口生命周期以及内存/性能优化预算。

---

## Windows 无屏显示与登录边界

- [VirtualDrivers 26.12.3](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/26.12.3) 的项目许可为 MIT，面向 Windows 10/11。经核对 x64 驱动包 SHA-256 为 `9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066`，INF 提供者 MikeTheTech，版本 26.12.3.103，设备 ID 为 Root\MttVDD。Windows 对 MttVDD.cat 和 MttVDD.dll 的 Authenticode 检查均返回 Valid，签名人为 SignPath Foundation。以上仅为包验证，不代表目标机器已安装或冷启动成功。
- 配套管理器 VirtualDriverControl-2.0.1-x64.exe 的发布摘要与本地下载一致，大小 111205792 字节，签名检查为 Valid（SignPath Foundation）。程序从用户主动选择的本地文件核对版本文件名、长度、SHA-256 和签名，保持只读共享句柄直至启动。管理器负责后续设备操作，本应用不自动安装或删除驱动。
- [微软 IddCx 文档](https://learn.microsoft.com/en-us/windows-hardware/drivers/display/indirect-display-driver-model-overview) 说明驱动能在会话 0 工作。[Windows 服务隔离](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services) 和 [SendInput 限制](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput) 意味着不能直接让桌面应用充当登录前控制台。
- [RealVNC Service Mode](https://help.realvnc.com/hc/en-us/articles/360002253238-Understanding-RealVNC-Server-Modes) 的厂商文档支持控制台及登录画面，依赖相应订阅。尚未获得可嵌入和分发的接口授权、被控机安装与冷启动实测证据。CrossLink 不随包分发该组件，也不把普通配对视为登录前授权。
- [TightVNC 的许可说明](https://www.tightvnc.com/licensing.php) 列出 v2 的 GPL 条件和 v4 双端加密所需的订阅。当前仓库没有获准接入的服务组件、设备身份绑定和同一控制台交接接口。未接入前，只有 Windows 用户已登录、被控端运行并允许本次连接时才可使用无屏桌面。登录前不得通过普通 KVM 通道发送凭据。

## 1. 分层架构总览

CrossLink KVM 采用 **「Rust 核心引擎 + 平台原生底层驱动 + Tauri v2 多窗口薄壳 + React 19 UI」** 架构。所有网络加密、输入捕获/注入、拓扑计算、跨屏拖放与内存预算控制均收敛在纯 Rust Workspace 内，前端只负责展示快照与发起异步指令。

```mermaid
flowchart TB
    subgraph UI["Frontend (React 19 + TypeScript · Pure CSS)"]
        WMain["#main 主控制台"]
        WOverlay["#overlay 透明点击穿透 HUD"]
        WVault["#vault 剪贴板时光机"]
        WPip["#pip 悬浮画中画"]
        WSidecar["#sidecar 借屏扩展"]
        WSnip["#snip 120fps 自由截图"]
        WPin["#pin-* 跨屏悬浮贴图"]
    end

    subgraph Tauri["src-tauri (crosslink-app · Tauri v2 Desktop Host)"]
        IPC["Async Tauri Commands + Targeted emit_to"]
        Tray["系统托盘 + OS 原生右键菜单 (popup_menu)"]
        PinMgr["SnipPinStore (全局唯一窗口标签 + 原子跨边交接)"]
        Updater["tauri-plugin-updater (签名 OTA)"]
    end

    subgraph Engine["crates/engine (crosslink-engine)"]
        FSM["KvmEngine 状态机 & 热点快路径"]
        Topo["Topology (5x3 网格 & 四角死区)"]
        DragCoord["双向跨屏文件拖拽 & 目标目录探测"]
        Vault["ClipboardVault (RAM 24MiB 预算)"]
    end

    subgraph Lower["底层能力 Crates"]
        Proto["crates/protocol<br/>消息协议 & 三平台键码表"]
        Net["crates/net<br/>X25519/ChaCha20 · TCP/UDP · 发现 · WoL"]
        Input["crates/input<br/>Win RawInput/OLE · Mac EventTap/PB · Linux X11/uinput"]
        Clip["crates/clipboard<br/>防回环文本/PNG/文件剪贴板"]
        Cap["crates/capture<br/>PiP/Sidecar 抓屏 · 原生区域截图"]
    end

    UI <--> IPC
    Tauri <--> Engine
    Engine --> Proto
    Engine --> Net
    Engine --> Input
    Engine --> Clip
    Engine --> Cap
```

---

## 2. Rust Workspace Crate 职责矩阵

| Crate | 路径 | 核心职责与关键模块 |
| :--- | :--- | :--- |
| `crosslink-protocol` | `crates/protocol/src/` | `lib.rs`：定义协议版本、默认端口、帧上限（`32 MiB`）、`ControlMessage`、`BulkMessage`、`InputEvent`、`DropTargetInfo`、`DiscoveryBeacon`。<br/>`keycode.rs`：统一逻辑键码与 Windows 扫描码、macOS Virtual KeyCode、Linux evdev 键码双向映射表，以及对称修饰键互换函数。 |
| `crosslink-net` | `crates/net/src/` | `crypto.rs`：X25519 ECDH、SHA-256 转录哈希、双向 PIN HMAC 证明、HKDF-SHA256 密钥派生、TCP 递增计数器 AEAD 与 UDP 无状态序列号 AEAD。<br/>`lib.rs`：加密长度前缀帧读写器、握手流程（`accept_handshake` / `connect_handshake`）。<br/>`udp_fast.rs`：加密 UDP 快车道、RFC 6479 64-bit 防重放窗口、抗 Wi-Fi DTIM 微心跳与 EWMA RTT。<br/>`transfer.rs`：`256 KiB` 分块流式文件收发、SHA-256 校验与路径穿越防护。<br/>`discovery.rs`：`UDP 24801` 局域网广播发现。<br/>`wol.rs`：Wake-on-LAN 魔术包构造与发送。 |
| `crosslink-input` | `crates/input/src/` | `windows.rs`：Win32 Raw Input (`WM_INPUT`) + `WH_MOUSE_LL`/`WH_KEYBOARD_LL` 钩子、`SendInput` 硬件扫描码注入、主/被控双端 OLE `IDropTarget` 边缘捕获条、COM `IShellWindows` 资源管理器目录探测。<br/>`macos.rs`：`kCGSessionEventTap` + 30ms 自愈边缘守护线程、`CGEventPost` 注入、`Apple CFPasteboard drag` 主/被控拖拽监听、`AXFullScreen` 全屏判断、TCC/codesign 自愈修复、Finder 目录探测。<br/>`linux.rs`：X11 (`x11rb` RandR/XTest/XFixes) 与 Wayland `/dev/uinput` 虚拟键鼠。 |
| `crosslink-clipboard` | `crates/clipboard/src/` | 跨平台剪贴板读写与 SHA-256 防回环去重，支持纯文本、无损 PNG 图片与文件列表（含 Windows `CF_HDROP`）。 |
| `crosslink-capture` | `crates/capture/src/` | 原生屏幕采集（macOS 使用 `CGDisplayCreateImage`，Windows/Linux 原生抓屏），支持 `PipLive`、`SidecarHd` JPEG 流与光标所在显示器无损 PNG 截屏。 |
| `crosslink-engine` | `crates/engine/src/` | `lib.rs`：核心 `KvmEngine`（Host/Client 状态机、热点原子路由、三通道调度、跨屏拖放与贴图交接）。<br/>`topology.rs`：5×3 虚拟多屏网格拓扑、邻边解析、四角防误触死区、`reentry_coords`（`20px` 回入内边距）。<br/>`config.rs`：持久化配置（`AppConfig`、`PeerProfile`、`CrossOsKeyMode`、`RememberedPeer`）。<br/>`vault.rs`：剪贴板时光机（`ClipboardVault`）及严格 RAM/磁盘预算管理。<br/>`state.rs`：面向前端的轻量 `EngineSnapshot` 与 `EngineEvent` 广播事件定义。 |
| `crosslink-app` | `src-tauri/src/lib.rs` | Tauri v2 桌面入口、系统托盘、`SnipPinStore`（唯一标签悬浮贴图生命周期管理）、OS 原生右键菜单事件分发、按可见窗口精准 IPC 路由与自动更新插件集成。 |

---

## 3. 核心并发模型与零队头阻塞设计

为避免大文件传输、剪贴板大图、画中画视频帧或 WebView 创建卡顿鼠标移动，系统将事件流拆分为相互隔离的通道与执行域：

```mermaid
flowchart LR
    subgraph InputHot["实时输入热路径（0 .await / 无锁或极短读锁）"]
        CapHook["原生输入捕获线程<br/>(Raw Input / CGEventTap / X11)"]
        Router["Host 路由线程<br/>(cached HotRemoteState + Atomic 版本号)"]
        UdpTx["加密 UDP 快车道<br/>(MouseMoveRel)"]
        CtrlTx["TCP Control try_send<br/>(Key / Button / Wheel / Enter / Leave)"]
    end

    subgraph AsyncData["异步重负载通道（绝不阻塞输入）"]
        Bulk["TCP BulkTransfer 独立流<br/>(Files / ClipboardImageBulk / PinImage / ScreenFrame)"]
        Blocking["tokio::task::spawn_blocking<br/>(截屏 / PNG 编码 / 目标目录探测 / Pin 建窗)"]
    end

    CapHook --> Router
    Router -->|"高频相对鼠标位移"| UdpTx
    Router -->|"按键 / 点击 / 滚轮 / 切屏"| CtrlTx
    Bulk -.->|"独立加密 Socket"| Blocking
```

关键隔离原则：
1. **热点缓存（`HotRemoteState`）**：主控端每次鼠标移动无需获取 `RwLock`，仅在 `hot_version` 原子递增或触碰屏幕边界时才走慢路径同步 `inner` 状态。
2. **Client 零队头阻塞分发（`dispatch_client_incoming_control`）**：被控端收到 `Input`、`Enter`、`Leave`、`Ping`、`SonarPing` 时同步就地执行（0 `.await`），剪贴板写入与文件落盘一律 `tokio::spawn` 异步化。
3. **跨屏防抖冷却（`last_switch_ms`）**：引擎维护共享原子时间戳，在任意焦点切换（正常穿越、跨屏拖文件、跨屏拖贴图）时统一打点——进入远端冷却 `220ms`、退出远端冷却 `180ms`，防止高频边界抖动来回弹跳。
4. **Targeted IPC 路由**：`src-tauri` 监听 `EngineEvent` 后仅向当前**可见**的目标窗口调用 `emit_to`（例如画中画与随航视频帧仅发往对应窗口、快照不发给 `#overlay`/`#pin`），显著降低多 WebView 场景下的序列化与主线程开销。

---

## 4. Tauri v2 八类桌面窗口体系

所有窗口共享同一份 Vite 构建产物（`dist/index.html`），在 [src/main.tsx](../src/main.tsx) 中根据 URL Hash 分发不同组件：

| 窗口标签 | URL Hash | 生命周期策略 | 窗口特征与职责 |
| :--- | :--- | :--- | :--- |
| `main` | `/` | 常驻单例（关闭时按配置隐藏至托盘） | 空间拓扑控制台、剪贴板与文件传输、精工调校与自动更新弹窗 |
| `overlay` | `#overlay` | 启动时预创建隐藏、无焦点展示、自动延迟隐藏 | 全屏透明点击穿透叠加层（`WS_EX_NOACTIVATE`），承载跨屏光门、声呐波纹、拖拽悬浮卡片与落盘确认 |
| `vault` | `#vault` | 按需创建后隐藏复用 | `Ctrl + Alt + V` 剪贴板时光机快捷搜索浮窗 |
| `desktop-<id>` | `#desktop` | 每次切入单独创建，离开时销毁 | 仅显示本次获准的工作机画面，键鼠由主控输入引擎处理 |
| `pip` | `#pip?deviceId=...` | 按需创建/关闭 | 置顶独立悬浮画中画窗口，实时观看指定对端屏幕 |
| `sidecar` | `#sidecar?...` | 按需创建/关闭 | 跨系统借屏扩展显示窗口，并回传鼠标键盘输入至主控端 |
| `snip` | `#snip` | 池化复用隐藏窗口（二次打开 `< 30ms`） | 全屏置顶 120fps 三层 Canvas 自由截图与标注工具 |
| `pin-<id>-<seq>` | `#pin?id=<id>` | **单调递增全局唯一标签**、异步 `spawn_blocking` 创建、关闭时立即隐藏并延迟 `45ms` 销毁 | 透明置顶悬浮贴图窗口，最多保留 `MAX_OPEN_PINS = 10` 张（FIFO 自动淘汰最旧贴图） |

---

## 5. 资源与防内存溢出（Anti-OOM）预算

| 资源域 | 硬上限 / 策略 | 代码位置 |
| :--- | :--- | :--- |
| 剪贴板时光机条目数 | 常规上限 `60` 条（含置顶硬上限 `80` 条） | `crates/engine/src/vault.rs` |
| 时光机内存无损 PNG 预算 | 总量 `≤ 24 MiB` 且最多保留 `6` 张原始 PNG；超出后自动释放原始字节、保留 ~4 KB JPEG 缩略图 | `crates/engine/src/vault.rs` |
| 单条文本与快照裁剪 | 内存文本上限 `256 KiB`；推送前端 `EngineSnapshot` 时文本截断至 `512` 字符 | `crates/engine/src/vault.rs` |
| 同时开启的悬浮贴图数 | `MAX_OPEN_PINS = 10`，超出自动优雅关闭最早贴图 | `src-tauri/src/lib.rs` |
| 单张截图/贴图 PNG 体积 | 解码校验硬上限 `16 MiB` | `src-tauri/src/lib.rs` |
| 协议单帧大小上限 | `MAX_FRAME_SIZE = 32 MiB`（文件按 `256 KiB` 分块传输） | `crates/protocol/src/lib.rs` |
| 实时视频流背压门控 | 仅当 `BulkTransfer` 通道剩余容量 `≥ 28` 时才采集并推帧，网络拥塞时自动丢帧保延迟 | `crates/engine/src/lib.rs` |
| 配置文件与持久化目录 | `<config_dir>/CrossLink/config.json` 与 `clipboard_vault.json` | `crates/engine/src/config.rs` |
