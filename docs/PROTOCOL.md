# CrossLink KVM 加密通信协议与状态机

本文档详细规范 CrossLink KVM（`PROTOCOL_VERSION = 1`）的端口规划、端到端加密握手、三通道帧格式、UDP 防重放机制以及双向跨屏文件/贴图交接时序。

---

## 1. 端口与传输通道规划

| 通道 | 协议与默认端口 | 用途与特征 |
| :--- | :--- | :--- |
| **ControlInput** | `TCP 24800`（`TCP_NODELAY`） | 键盘/按钮/滚轮事件、焦点切换（`Enter`/`Leave`）、拓扑同步、剪贴板小包、拖拽信令、贴图落点与权限状态 |
| **BulkTransfer** | `TCP 24800`（独立连接） | 文件分块流（`256 KiB` + SHA-256）、大图剪贴板（`ClipboardImageBulk`）、悬浮贴图 PNG（`PinImage`）、画中画与随航视频帧（`ScreenFrame`） |
| **UDP Fast-Lane** | `UDP 24800`（同端口复用） | 高频相对鼠标位移（`TAG_MOUSE_REL`）、抗 Wi-Fi DTIM 微心跳与线级 RTT 探测（`TAG_UDP_PING`/`PONG`） |
| **LAN Discovery** | `UDP 24801`（局域网广播） | `DiscoveryBeacon` 局域网自动发现广播（广播设备名、OS、角色、端口、指纹与分辨率） |
| **Wake-on-LAN** | `UDP 9`（局域网广播） | 标准 102 字节 WoL 魔术包（`6×0xFF + 16×MAC`） |

---

## 2. 端到端加密握手与双向 PIN 认证

每条 TCP 连接（`ControlInput` 与 `BulkTransfer` 均独立握手）建立后，通过 4 步明文长度前缀帧完成 **X25519 临时密钥协商 + 6 位 PIN 双向 HMAC 身份认证**，随后立即切换为全帧 ChaCha20-Poly1305 AEAD 加密信道。

```mermaid
sequenceDiagram
    participant C as Client (被控端)
    participant S as Host (主控端)

    Note over C: 生成临时 X25519 密钥对 + 32B client_nonce
    C->>S: HandshakeClientHello (version, channel, identity, screen, client_pub, client_nonce)
    Note over S: 生成临时 X25519 密钥对 + 32B server_nonce<br/>shared = X25519(server_sk, client_pub)<br/>transcript = SHA256("crosslink-v1-transcript" || pubs || nonces)<br/>server_proof = HMAC-SHA256(shared||PIN, "crosslink-auth-proof-v1:server" || transcript)
    S->>C: HandshakeServerHello (version, identity, screen, server_pub, server_nonce, server_proof)
    Note over C: 计算 shared 与 transcript<br/>常量时间校验 server_proof（验证主控持有同一 PIN）<br/>client_proof = HMAC-SHA256(shared||PIN, "crosslink-auth-proof-v1:client" || transcript)
    C->>S: HandshakeClientFinish (client_proof)
    Note over S: 常量时间校验 client_proof（拒绝错误 PIN）
    S->>C: HandshakeAck (accepted=true)
    Note over C,S: 双方通过 HKDF-SHA256 派生独立 TCP TX/RX 与 UDP TX/RX 密钥<br/>此后所有 TCP 帧与 UDP 报文均采用 ChaCha20-Poly1305 AEAD 加密
```

### HKDF-SHA256 密钥派生明细

输入材料：`IKM = shared_secret (32B) || pin.trim().as_bytes()`，`Salt = transcript (32B)`。

| HKDF Info 标签 | 长度 | 用途 |
| :--- | :--- | :--- |
| `crosslink-c2s-key-v1` / `crosslink-s2c-key-v1` | `32 B` | TCP 双向独立 ChaCha20-Poly1305 密钥 |
| `crosslink-c2s-nonce-v1` / `crosslink-s2c-nonce-v1` | `4 B` | TCP 12B Nonce 的前 4 字节前缀（后 8 字节为大端严格递增 `u64` 计数器） |
| `crosslink-udp-token-v1` | `8 B` | UDP 会话路由标识（`session_token`） |
| `crosslink-udp-c2s-key-v1` / `crosslink-udp-s2c-key-v1` | `32 B` | UDP 快车道双向独立 ChaCha20-Poly1305 密钥 |
| `crosslink-udp-c2s-nonce-v1` / `crosslink-udp-s2c-nonce-v1` | `4 B` | UDP 12B Nonce 前缀（后 8 字节为报头显式大端 `seq: u64`） |

> **设备指纹**：`SHA-256(device_id)` 前 8 字节大写十六进制，格式化为 `XXXX-XXXX-XXXX-XXXX`。

---

## 3. TCP 帧格式与消息类型

### 3.1 TCP 帧封装
- **线缆格式**：`[u32_be length][payload bytes]`，`MAX_FRAME_SIZE = 32 MiB`。
- **握手阶段**：`payload` 为 `bincode` 序列化的握手结构体。
- **加密阶段**：`payload` 为 `ChaCha20Poly1305(nonce = prefix || counter_be, bincode(Message))`（含 16 字节 Poly1305 认证标签），任意篡改或截断直接触发 `DecryptFailed` 并断开。

### 3.2 `ControlMessage` 核心枚举摘要

| 类别 | 消息变体 | 说明 |
| :--- | :--- | :--- |
| **拓扑与焦点** | `ScreenUpdate`、`TopologySync`、`RequestMoveDevice`、`Enter`、`Leave` | 同步虚拟多屏几何、设备网格坐标、活跃焦点及边界入点（`edge`, `normalized_pos`） |
| **实时输入** | `Input(InputEvent)`、`SidecarInput` | 相对/绝对鼠标位移、5 键点击、二维滚轮、统一逻辑键码、`ReleaseAll` |
| **双向文件拖拽** | `FileDragStart`、`FileDragDrop`、`FileDragCancel`、`FileDragTargetUpdate`、`FileDragResult`、`EdgeDragProbe` | 双向跨屏拖放生命周期、实时目标目录/窗口反馈、落盘结果回执与边缘拖拽探针 |
| **剪贴板与文件** | `ClipboardSync`、`RequestFileTransfer` | 带 `seq` 与 `content_hash` 的文本/小图/文件要约同步 |
| **截图与悬浮贴图** | `SnipStart`、`PinCarryDrop` | 在焦点对端唤起 `#snip` 截屏；释放左键锚定跨屏携带中的贴图 |
| **生产力与监控** | `PeerInfo`、`PermissionStatus`、`LockScreen`、`HandoffOpen`、`ScreenStreamControl`、`SidecarControl`、`SonarPing`、`Ping`/`Pong`、`Disconnect` | 能力宣告、权限就绪上报、一键锁屏、Handoff、视频流开关与心跳 |

### 3.3 `BulkMessage` 核心枚举摘要

| 消息变体 | 说明 |
| :--- | :--- |
| `FileHeader` / `FileChunk` / `FileFinish` / `TransferComplete` / `TransferCancel` | 流式文件传输（`FILE_CHUNK_SIZE = 256 KiB`），每文件末尾校验完整 SHA-256，支持 `SaveOnly` / `SetClipboard` / `CrossScreenDrop` 三种落盘语义 |
| `ClipboardImageBulk` | 超过内联阈值的剪贴板 PNG 旁路分流，防止阻塞 TCP 控制流 |
| `ScreenFrame` | `PipLive` / `SidecarHd` JPEG 画面帧 |
| `PinImage` | 悬浮贴图完整 PNG 传输，支持 `carry_mode`、入边坐标与 `target_device_id` 多机中继（Client A → Host → Client B） |

---

### 3.4 已登录 Windows 的无屏桌面通道

双方在 v1 握手 nonce 中声明 CLK-DS01 前缀，保留 192 位随机数。前缀由原握手证明覆盖，只表示协议支持。原有枚举序号不变，旧端不接收新消息。工作机对本次连接单独授权，断开即失效。

- 工作机通过 DesktopStatus 报告可用性。主控触边后用 DesktopStream 请求本次画面。工作机通过相同端口另建 Desktop 加密连接，双方使用本次请求的随机值及新握手摘要按方向验证证明。文件、PiP 和 Sidecar 保留原有路径。
- 每个 DesktopFrame 带宽高、归一化指针坐标和 JPEG。发送方等待确认后再发下一帧，主控只保留最新帧。画面宽度上限 1920、编码大小上限 8 MiB。预览窗口先完成解码与绘制，再由宿主确认可见，最后输入路由复核相邻设备、连接与授权后才接管。
- 准备阶段最多等待 5 秒，接管后若 2 秒内收不到有效帧或绘制确认则收回焦点。取消时关闭该窗口并停止该流，旧窗口、旧控制连接和已失效请求的消息不得再次切入。断线恢复不自动切换焦点。

## 4. 加密 UDP 快车道格式与防重放

### 4.1 数据报结构（MTU 安全，`≤ 1500 B`）

```text
+--------------------+--------------------+---------------------------------------+------------------+
| session_token (8B) |   seq_be (8B)      | AEAD Ciphertext: [tag: 1B][body...]   | Poly1305 Tag(16B)|
+--------------------+--------------------+---------------------------------------+------------------+
  <---- 16B 明文头 ---->                    <--- Nonce = nonce_prefix(4B) || seq_be(8B) --->
```

### 4.2 载荷标签（`tag`）

| Tag | 名称 | 载荷内容 |
| :--- | :--- | :--- |
| `0x01` | `TAG_REGISTER` | 客户端注册 UDP 源地址至主控端 |
| `0x02` | `TAG_REGISTER_ACK` | 主控端确认注册，激活 UDP 快车道 |
| `0x03` | `TAG_MOUSE_REL` | `dx: i32_be + dy: i32_be`（整包仅 `41 B`） |
| `0x04` | 保留 | 兼容协议 v1，收到后忽略 |
| `0x05` / `0x06` | `TAG_UDP_PING` / `TAG_UDP_PONG` | `sent_us: u64_be`（整包 `41 B`），驱动 EWMA RTT 计算并防止 Wi-Fi 802.11 DTIM 休眠 |

### 4.3 防重放与乱序容忍（RFC 6479）
- 每个对端维护 `ReplayWindow { max_seq: u64, bitmap: u64 }`（64 包滑动窗口）。
- **两阶段校验**：解密前快速丢弃 `seq == 0`、落后超过 64 包或位图已置位的重放包；**仅在 AEAD 认证标签校验通过后**才提交更新 `max_seq` 与 `bitmap`，杜绝伪造大序列号 DoS 攻击。

---

## 5. 关键跨屏交互时序

### 5.1 被控端 → 主控端跨屏拖贴图（含连续折返防死锁）

```mermaid
sequenceDiagram
    participant H as Host (主控端)
    participant C as Client (被控端)

    Note over H,C: 主控光标位于被控端，用户按住左键拖动贴图抵近共享边缘
    H->>C: ControlMessage::EdgeDragProbe (保持焦点在 Client，不提前切回)
    Note over C: trigger_pin_edge_handoff 在锁内原子 .remove(pin_id)<br/>并发拖动线程与 PinEdgeProbe 仅一方胜出，杜绝双发！<br/>立即隐藏原贴图窗口，45ms 后异步销毁
    C->>H: BulkMessage::PinImage (pin_id, entry_edge, carry_mode=true, png_bytes)
    Note over H: handle_host_received_pin:<br/>1. 切回 Local 焦点，打点 last_switch_ms<br/>2. 发送 Leave 给 Client，调用 exit_remote_mode(rx, ry)<br/>   (Windows 保留物理左键按下态 + 抑制 OLE 重捕)<br/>3. spawn_blocking 分配全局唯一标签 pin-<id>-<seq> 建窗
    H->>C: ControlMessage::Leave
    Note over H: crosslink-pin-carry 60Hz 跟随物理光标<br/>- 松开左键 -> 锚定并发送 pin-anchored<br/>- 若离边 >50px 后折返触边 (>320ms) -> 无缝交接回 Client
```

### 5.2 被控端 → 主控端跨屏拖文件精准落盘

```mermaid
sequenceDiagram
    participant H as Host (主控端)
    participant C as Client (被控端)

    Note over H,C: 用户在被控端拖动文件至共享边缘（用主控鼠标或被控本机鼠标均可）
    H->>C: ControlMessage::EdgeDragProbe (若由主控鼠操控)
    Note over C: WinClientFileDragWatcher (OLE) 或 MacClientFileDragWatcher (Drag PB)<br/>捕获路径并发送 Escape 取消本地拖拽动画
    C->>H: ControlMessage::FileDragStart (transfer_id, files, total_bytes, edge, norm)
    C->>H: BulkMessage::FileHeader / FileChunk* / FileFinish (drop_behavior=CrossScreenDrop)
    Note over H: 若主控正控制该被控：切回焦点至主控，标记 watch_local_lbutton=true<br/>向被控发送 Leave 并启动 30Hz Drop Ghost 与目标探测
    H->>C: ControlMessage::Leave
    Note over C: Leave 触发 injector.release_all()，被控 watcher 可能发出合成 FileDragDrop
    C-->>H: ControlMessage::FileDragDrop (合成释放)
    Note over H: 若 watch_local_lbutton=true 且主控物理左键仍按下 -> 自动忽略合成包！
    loop 光标在主控屏幕上移动选择文件夹/桌面/应用窗口
        H->>C: ControlMessage::FileDragTargetUpdate (DropTargetInfo)
    end
    Note over H: 用户真正松开主控左键 -> deliver_cross_screen_drop<br/>(写入打开的资源管理器/Finder目录 或 桌面 或 应用粘贴 或 接收目录)
    H->>C: ControlMessage::FileDragResult (success, target_kind, destination_label, path)
```
