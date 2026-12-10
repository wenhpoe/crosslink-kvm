# CrossLink KVM

跨平台局域网键鼠共享（Software KVM）、双向剪贴板同步与独立通道文件互传工具，基于 **Rust + Tauri v2 + React/TypeScript** 构建。

## 核心特性

- **像扩展屏一样跨机移动**：2D 虚拟屏幕拓扑画布，支持拖拽排布多台电脑（上/下/左/右及多机串联），内置边缘驻留防误触与屏幕四角保护死区（避免点窗口关闭按钮误切屏）。
- **低延迟 + 端到端加密**：
  - `TCP_NODELAY` 低延迟控制通道，采用纯 Rust **X25519 ECDH + HKDF-SHA256 + ChaCha20-Poly1305 AEAD + 6 位 PIN 双向 HMAC 认证**。
  - **双通道分离设计**：文件传输走独立 `BulkTransfer` 加密流，256 KiB 分块 + SHA-256 校验，传输大文件绝不卡顿鼠标移动。
- **跨平台原生底层支持**：
  - **Windows**：`WH_MOUSE_LL` / `WH_KEYBOARD_LL` 低级钩子 + `SendInput` 硬件扫描码注入 + 原生 `CF_HDROP` 文件剪贴板。
  - **macOS**：`CGEventTap` + `CGEventPost` + 自动 `Cmd ↔ Ctrl` 快捷键互换 + 辅助功能权限诊断。
  - **Linux**：X11（`x11rb` RandR / XTest / XFixes）+ Wayland 原生 `/dev/uinput` 虚拟键鼠注入。
- **防卡死安全设计**：内置底层钩子级紧急解锁快捷键 `Ctrl + Alt + Esc`，客户端断线或暂停时自动释放所有按键并归还本机焦点。
- **原生系统托盘**：关闭窗口自动最小化到托盘后台运行，托盘菜单支持一键暂停、紧急释放焦点与退出。

## 架构概览

```text
crosslink/
├── crates/
│   ├── protocol/    # 跨平台二进制协议 & Win/macOS/Linux 物理键码映射表
│   ├── net/         # X25519+ChaCha20-Poly1305 加密传输、UDP 局域网发现、SHA-256 分块文件传输
│   ├── input/       # Windows / macOS / Linux 原生输入捕获、注入与多屏几何查询
│   ├── clipboard/   # 防回环跨平台剪贴板同步（文本 / PNG 图片 / Windows CF_HDROP 文件）
│   └── engine/      # 核心 KVM 状态机、2D 拓扑引擎、剪贴板与文件传输协调器
├── src-tauri/       # Tauri v2 桌面宿主、原生系统托盘与 IPC 接口
└── src/             # React + TypeScript 图形界面
```

## 开发与打包

### 环境要求
- Rust `stable` (`rustup`)
- Node.js 20+ 与 `pnpm`
- Linux 打包需安装 `libwebkit2gtk-4.1-dev`、`libappindicator3-dev`、`librsvg2-dev`

### 本地开发运行
```bash
pnpm install
pnpm tauri dev
```

### 构建安装包与发布新版本
```bash
# 本地构建当前平台安装包
pnpm tauri build

# 发布跨平台 Release 并触发桌面端自动更新（GitHub Actions 自动打包上传 Windows/macOS/Linux + latest.json）
# 1. 更新 package.json 与 src-tauri/tauri.conf.json 中的版本号
# 2. 推送版本 Tag：
git tag v0.1.0
git push origin v0.1.0
```

### 自动更新说明
- 桌面端内置 Tauri v2 官方更新器（`tauri-plugin-updater`），启动时后台自动检查 `https://github.com/wenhpoe/crosslink-kvm/releases/latest/download/latest.json`，也可在「精工调校」页面手动点击检查更新并一键下载安装重启。
- GitHub 仓库需在 `Settings -> Secrets and variables -> Actions` 中配置 `TAURI_SIGNING_PRIVATE_KEY`（用于对安装包生成 `.sig` 签名与 `latest.json`）。

### 运行测试
```bash
cargo test --workspace --exclude crosslink-app
```

## 平台权限说明

- **防火墙**：主控端默认监听 `TCP 24800`（加密控制与文件流），局域网自动发现使用 `UDP 24801`。
- **Windows**：如需操作以管理员权限运行的窗口（如任务管理器、UAC 弹窗），请右键“以管理员身份运行” CrossLink。
- **macOS**：首次运行需在「系统设置 → 隐私与安全性 → 辅助功能」中允许 CrossLink。
- **Linux (Wayland)**：作为被控端使用 `/dev/uinput` 注入键鼠时，需将当前用户加入 `input` 组并配置 udev 权限：
  ```bash
  sudo usermod -aG input $USER
  echo 'KERNEL=="uinput", MODE="0660", GROUP="input"' | sudo tee /etc/udev/rules.d/99-crosslink-uinput.rules
  ```
