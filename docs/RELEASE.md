# CrossLink KVM 发版、签名与运维 SOP

本文档规定 CrossLink KVM 的版本号同步清单、Tauri OTA 签名密钥安全规范、三平台 CI/Release 自动化流水线及官网同步机制。

---

## 1. 版本号同步清单（缺一不可）

每次发版（例如 `v0.3.4` → `v0.3.5`）必须同步更新以下 **5 处文件**：

| # | 文件路径 | 更新内容 |
| :--- | :--- | :--- |
| 1 | `Cargo.toml` | `[workspace.package] version = "x.y.z"`（全部 8 个内部 Crate 继承该版本，随后运行 `cargo check` 自动更新 `Cargo.lock`） |
| 2 | `package.json` | `"version": "x.y.z"` |
| 3 | `src-tauri/tauri.conf.json` | `"version": "x.y.z"`（`tauri-action` 读取此字段作为 `v__VERSION__` 与 `latest.json` 版本号） |
| 4 | `src/hooks/useAutoUpdater.ts` | `useState("x.y.z")` 兜底初始版本号 |
| 5 | `.github/workflows/release.yml` | `releaseBody` 中更新当期版本的中文 Release Notes |

---

## 2. OTA 签名密钥安全规范

CrossLink KVM 使用 Tauri v2 官方 `tauri-plugin-updater` 验签机制：
- **公钥**写入 `src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`（可公开随仓库提交）。
- **私钥**（`crosslink.key`）**严禁提交进任何 Git 仓库目录**，仅妥善保存在仓库外的本机安全目录，并以 GitHub Repository Secret **`TAURI_SIGNING_PRIVATE_KEY`** 注入 Actions（密码为空字符串 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD: ""`）。
- 桌面端更新源固定指向：
  ```text
  https://github.com/wenhpoe/crosslink-kvm/releases/latest/download/latest.json
  ```

---

## 3. 标准发版流程（SOP）

### 第一步：本地全量构建与测试验证
```bash
# 1. 前端类型检查与生产构建
pnpm build

# 2. 运行全部 Rust 单元测试与端到端集成测试（应 28/28 全绿，零警告）
cargo test --workspace --exclude crosslink-app

# 3. 验证当前平台 Release 桌面端二进制零警告编译
cargo build --release -p crosslink-app --features custom-protocol
```
> 若改动了非本机平台（如在 Windows 上修改了 `crates/input/src/macos.rs` 或 `linux.rs`），推送前务必人工走读所有 `#[cfg(target_os = ...)]` 块，避免跨平台编译告警或错误。

### 第二步：推送 `main` 并等待三平台 CI 全绿
```bash
git status --short   # 确认无多余临时文件或密钥文件
git add -A
git commit -m "fix(...): ... (vx.y.z)"
git push origin main
```
检查 `.github/workflows/ci.yml`（`Cross-Platform Build & Test`）：
- `windows-latest`（Windows）
- `macos-15`（macOS Apple Silicon Sequoia）
- `ubuntu-22.04`（Linux）

**必须确认 3/3 全部绿灯后，才允许打 Tag！**

### 第三步：打附注标签并触发三平台签名发版
```bash
git tag -a vx.y.z -m "CrossLink KVM vx.y.z: <简要摘要>"
git push origin vx.y.z
```
推送 `v*` 标签后自动触发 `.github/workflows/release.yml`（`Release Cross-Platform Installers & Auto-Updater`），由 `tauri-apps/tauri-action@v0` 在三个平台并行打包、生成 `.sig` 签名、合并发布 `latest.json`（全程约 9–12 分钟）。

### 第四步：线上产物与 OTA 清单验收
使用 GitHub CLI 验收以下全部指标：
```bash
# 1. 确认 Release 非草稿、非预发布，且完整包含 14 个签名产物
gh release view vx.y.z --json tagName,isDraft,isPrerelease,assets \
  --jq '{tag: .tagName, draft: .isDraft, prerelease: .isPrerelease, assetCount: (.assets | length), assets: [.assets[].name]}'

# 2. 校验 latest.json 版本号与 11 个 OTA 平台目标完整无缺失
gh release download vx.y.z -p latest.json -O -
```

标准 14 个产物清单：
- **Windows**：`x64-setup.exe` + `.sig`、`x64_en-US.msi` + `.sig`
- **macOS Universal**：`universal.dmg`、`universal.app.tar.gz` + `.sig`
- **Linux**：`amd64.AppImage` + `.sig`、`amd64.deb` + `.sig`、`x86_64.rpm` + `.sig`
- **OTA 清单**：`latest.json`（覆盖 `windows-x86_64` / `-msi` / `-nsis`、`darwin-aarch64` / `-x86_64` / `-app`、`linux-x86_64` / `-appimage` / `-deb` / `-rpm` 共 11 个平台键）

---

## 4. 官网（GitHub Pages）联动说明

- 官网源码位于 `website/`，由 `.github/workflows/pages.yml` 在 `website/**` 变更推送至 `main` 时自动部署至 https://wenhpoe.github.io/crosslink-kvm/。
- 官网下载卡片在客户端运行时动态请求 GitHub Releases Latest API 自动识别最新正式版（`vx.y.z`）与各平台安装包直链，因此**普通发版无需修改官网代码**，Release 上线后官网会自动同步至最新版本。
