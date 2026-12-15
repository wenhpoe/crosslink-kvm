# CrossLink KVM

<p align="center">
  <strong>跨平台局域网键鼠共享（Software KVM）· 双向跨屏拖放 · 跨机自由截图贴图 · 画中画与借屏</strong><br/>
  基于 <strong>Rust + Tauri v2 + React / TypeScript</strong> 构建，零云端依赖、端到端加密、开箱即用。
</p>

- **官方网站 / 下载页**：https://wenhpoe.github.io/crosslink-kvm/
- **最新版本（Releases）**：https://github.com/wenhpoe/crosslink-kvm/releases/latest
- **支持平台**：Windows 10/11 (`x64`) · macOS Universal (`Apple Silicon + Intel`) · Linux (`AppImage` / `.deb` / `.rpm`，X11 & Wayland)
- **当前版本**：`v0.3.15`（内置签名 OTA 自动更新）

---

## 文档导航

| 文档 | 内容说明 |
| :--- | :--- |
| [系统架构与多窗口设计](docs/ARCHITECTURE.md) | 7 个 Rust Crate 分层架构、控制、文件与桌面画面分流、8 类 Tauri 窗口生命周期与性能/内存预算 |
| [加密通信协议与状态机](docs/PROTOCOL.md) | X25519 + HKDF-SHA256 + ChaCha20-Poly1305 握手与双向 PIN 认证、UDP 快车道防重放、跨屏与拖放时序 |
| [用户使用与权限排障手册](docs/USER_GUIDE.md) | Windows / macOS / Linux 安装与权限配置、键位映射、跨屏拖文件与贴图操作指南、常见问题排查 |
| [跨平台工程踩坑与稳定性沉淀](docs/ENGINEERING_NOTES.md) | macOS 事件钩子/TCC/全屏检测、Windows Raw Input 与 WebView2 防死锁、Wi-Fi 防抖、双向拖拽边界处理 |
| [发版与运维 SOP](docs/RELEASE.md) | 多文件版本同步清单、Tauri 签名密钥管理、三平台 CI/Release 流水线与 GitHub Pages 官网联动 |
| [版本变更日志](CHANGELOG.md) | 从 `v0.1.0` 到 `v0.3.15` 的完整演进记录 |

---

## 核心特性

### 1. 无缝多屏空间拓扑与超低延迟操控
- **5×3 虚拟多屏空间拓扑仪**：支持鼠标拖拽排布本机与多台设备（左/右/上/下及多机串联），主控端与被控端双向实时同步布局与当前焦点。
- **[Windows 无屏模式](docs/USER_GUIDE.md#用主控屏幕操作已登录的-windows-工作机)**：两端更新后，鼠标移向工作机即可在主控上全屏操作它的桌面（支持 1–4 块双/多扩展屏 1:1 同步映射），沿外侧原路移回即可返回。工作机需先登录 Windows 并允许桌面共享（可开启「重启自动授权」实现开机/重连免手动），暂不支持锁屏登录界面。
- **局域网传输通道**：
  - **无屏桌面画面通道**：单独建立加密连接，首帧绘制且窗口可见后才切换键鼠。
  - **加密 UDP 快车道**（与控制端口同端口复用）：承载高频相对鼠标位移和延迟探测，内置 RFC 6479 64-bit 滑动防重放窗口与抗 Wi-Fi 802.11 DTIM 休眠微心跳，消除 100–200ms 偶发无线延迟尖峰。
  - **TCP 控制通道（`TCP_NODELAY`）**：承载键盘事件、焦点切换、剪贴板小包、拖拽信令与贴图落点同步。
  - **独立 `BulkTransfer` 加密流**：承载大文件分块（`256 KiB` + SHA-256 校验）、大尺寸 PNG 截图与视频帧，绝不阻塞鼠标移动。
- **端到端强加密**：纯 Rust 实现 **X25519 临时 ECDH + HKDF-SHA256 + ChaCha20-Poly1305 AEAD + 6 位 PIN 双向 HMAC 认证**，TCP 与 UDP 使用独立派生密钥与方向前缀。

### 2. 双向跨屏拖「文件」与精准落盘（主控 ⇄ 被控）
- **真正跨屏幕拖拽文件**：无论从 **主控 → 被控** 还是 **被控 → 主控**，按住鼠标左键将任意文件或文件夹拖过共享边缘，即可把光标与文件一起丝滑带入另一台电脑。
- **实时探测目标位置并精准落盘**：
  - 拖到打开的 **资源管理器 / Finder 窗口** 内松手 → 直接写入该文件夹路径；
  - 拖到 **系统桌面** 松手 → 直接写入桌面目录；
  - 拖到 **聊天/浏览器/编辑器等应用窗口** 上松手 → 自动激活窗口、写入文件剪贴板并辅助粘贴；
  - 兜底落入可自定义的接收目录（默认 `Downloads/CrossLink`），双屏实时显示悬浮跟随卡片与落盘结果确认。

### 3. 跨机自由截图、基础标注与双向跨屏悬浮贴图
- **120fps GPU 三层自由截图（默认 `Ctrl + Alt + A`，支持随时热修改）**：在当前鼠标所在的任意一台电脑上直接唤起截屏，内置矩形、椭圆、箭头、画笔、马赛克、文字标注与撤销，支持一键复制、保存 PNG、本地贴图或一键推至对端屏幕。
- **可跨屏幕自由拖动的悬浮置顶贴图（Sticky Pin）**：
  - 支持滚轮居中缩放（`25%–400%`）、`Ctrl/Shift + 滚轮` 调透明度（`20%–100%`）、90° 旋转、双击/Esc 关闭与系统原生右键菜单（不随小图裁切）；
  - 直接按住贴图拖过屏幕边缘即可**双向无缝过渡到另一台电脑**，支持不松手「主控 → 被控 → 主控」连续折返与多机接力。

### 4. 跨平台生产力工具箱
- **剪贴板同步 & 时光机（Clipboard Vault）**：防回环同步文本、PNG 图片与文件，本地持久化历史（支持置顶、搜索与一键回贴），严格控制内存 PNG 预算（`≤ 24 MiB`）杜绝长期运行内存溢出。
- **跨系统按键逻辑与独立手感调校**：默认「按目标系统键位」（操作 Mac 按 Mac 逻辑，操作 Windows 按 Windows 逻辑），可选「互换 Ctrl/Cmd」或「物理 Mac 键位」；每台设备独立配置灵敏度、滚轮反转（默认关闭）、侧键切换 macOS 桌面空间。
- **画中画与借屏扩展**：支持独立悬浮画中画（PiP）与跨系统 Sidecar 借屏扩展。
- **效率联动**：Handoff 快捷接力（`Ctrl + Alt + B` 一键在对方浏览器打开链接或发送文本）、声呐寻标（`Ctrl + Alt + F`）、全网一键锁屏（`Ctrl + Alt + L`）、局域网 Wake-on-LAN 远程唤醒、全屏防误触、深浅双主题与系统托盘常驻。

---

## 全局快捷键速查

| 快捷键 | 功能 | 说明 |
| :--- | :--- | :--- |
| `Ctrl + Alt + Esc` | **紧急释放焦点** | 底层钩子级防卡死保护，立即归还所有键鼠控制权至本机并释放卡键 |
| `Ctrl + Alt + A` | **自由截图与贴图** | 默认快捷键，可在「精工调校」中随时自定义，对当前鼠标所在电脑生效 |
| `Ctrl + Alt + V` | **剪贴板时光机** | 唤出 / 收起快速历史剪贴板浮窗 |
| `Ctrl + Alt + B` | **Handoff 快捷接力** | 将当前剪贴板 URL 或文本瞬时接力到对端设备打开 |
| `Ctrl + Alt + F` | **声呐光标寻标** | 在当前活跃光标所在屏幕触发高亮声呐波纹定位 |
| `Ctrl + Alt + L` | **全网一键锁屏** | 同步锁定本机及所有已连接设备的桌面 |

---

## 仓库目录结构

```text
crosslink/
├── crates/
│   ├── protocol/      # 跨平台二进制协议、Control/Bulk 消息枚举与 Win/macOS/Linux 物理键码映射
│   ├── net/           # X25519+ChaCha20-Poly1305 加密、UDP 快车道、局域网发现、分块文件传输与 WoL
│   ├── input/         # Win32 Raw Input/OLE、macOS CGEventTap/Drag Pasteboard、Linux X11/Wayland uinput
│   ├── clipboard/     # 防回环剪贴板监听与读写（文本 / PNG / 文件列表）
│   ├── capture/       # 画中画、Sidecar 抓屏与原分辨率区域截图捕获
│   └── engine/        # 核心 KVM 状态机、2D 拓扑、跨屏拖放协调、剪贴板时光机与端到端集成测试
├── src-tauri/         # Tauri v2 桌面宿主、8 类窗口管理、系统原生托盘/右键菜单与 IPC 命令
├── src/               # React 19 + TypeScript 控制台与 7 个专用功能子窗口
├── website/           # 产品官网源码（自动拉取最新 GitHub Release 并部署至 GitHub Pages）
├── docs/              # 完整架构、协议、用户手册、工程踩坑与发版文档
└── .github/workflows/ # 三平台 CI（ci.yml）、签名发版（release.yml）与官网部署（pages.yml）
```

---

## 快速开发与构建

### 环境要求
- **Rust**：`stable` 工具链（通过 `rustup` 安装）
- **Node.js**：`22+` 与 **pnpm** `11+`
- **Linux 额外依赖**：
  ```bash
  sudo apt-get install -y \
    libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev \
    patchelf libx11-dev libxtst-dev
  ```

### 本地开发与测试
```bash
# 安装前端依赖
pnpm install

# 启动桌面端热重载开发环境
pnpm tauri dev

# 前端类型检查与生产构建
pnpm build

# 运行 Rust 单元测试、桌面日志测试与端到端集成测试
cargo test --workspace

# 构建当前平台 Release 安装包
pnpm tauri build
```

### 网络端口与系统权限概要
- **网络端口**：主控端默认监听 `TCP 24800`（控制流 + 文件流）与 `UDP 24800`（加密低延迟快车道），局域网自动发现广播使用 `UDP 24801`。
- **macOS**：首次运行需在「系统设置 → 隐私与安全性」中授予 **辅助功能**（被控/主控必需）与 **输入监控**（主控捕获建议）；更新后若系统重新要求授权，请核对当前应用的辅助功能开关。应用重启会恢复上次的主控、被控或暂停状态，主动停止后保持停止。详见[使用与权限排障手册](docs/USER_GUIDE.md)。
- **Windows**：如需操作管理员权限窗口（任务管理器、UAC 等），请以管理员身份运行 CrossLink。
- **Linux (Wayland)**：使用 `/dev/uinput` 注入键鼠需配置 `input` 用户组与 udev 规则，详见 [USER_GUIDE.md](docs/USER_GUIDE.md)。

---

## 开源协议

本项目基于 [MIT License](Cargo.toml) 开源。
