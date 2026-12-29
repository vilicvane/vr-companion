<p align="center">
  <img src="assets/icon-256.png" width="96" height="96" alt="VR Companion 图标" />
</p>

<h1 align="center">VR Companion</h1>

<p align="center">
  <strong>专为 Surface / 二合一触屏笔记本搭配 VR/AR 显示眼镜打造的轻量 Windows 托盘伴侣工具。</strong>
</p>

<p align="center">
  <a href="https://github.com/vilicvane/vr-companion/actions/workflows/ci.yml"><img src="https://github.com/vilicvane/vr-companion/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/vilicvane/vr-companion/releases"><img src="https://img.shields.io/github/v/release/vilicvane/vr-companion?include_prereleases&label=release" alt="Release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%20x64%20%7C%20ARM64-0078D6" alt="Windows x64 | ARM64" />
</p>

<p align="center">
  <a href="README.md">English</a> | 简体中文
</p>

---

当使用 Surface 或触屏笔记本外接 USB-C VR/AR 显示眼镜（如 XREAL、Rokid、RayNeo、Viture 等）并处于**「仅第二屏幕」**模式时，经常会遇到两个痛点：

1. **熄屏后仍然误触**：内置屏幕画面已关闭，但触控层依然在工作，手掌或衣袖碰到屏幕就会在眼镜画面中触发误点击。
2. **戴着眼镜不方便手机扫码**：登录网站或支付扫码时，往往需要摘下眼镜或手动切换多屏扩展，才能把二维码露给手机拍。

**VR Companion** 是一个约 1.3 MB 的纯 Rust + Win32 单文件托盘工具，专门用来无感解决这两个问题。

## 核心功能

### 1. VR 模式下自动禁用触控屏
- **自动识别眼镜模式**：监听 Windows 显示拓扑（`QueryDisplayConfig`）、电源状态和设备变更，在「内置屏幕关闭 + 外接显示激活」时自动生效。
- **精准仅禁用手指触控**：通过 SetupAPI / CfgMgr32 仅停用 HID 手指触控屏集合（`UsagePage = 0x0D`、`Usage = 0x04`），**不影响触控笔、触控板与外接键盘**。
- **安全自动恢复**：在临时唤醒内置屏投射二维码期间保持触控禁用；切回内置屏、拔下眼镜、退出程序、注销或发生异常中断后（通过 `state.json` 持久化设备 ID）均可自动恢复触控。

### 2. 屏幕二维码 / 微信小程序码识别与内置屏实时投射
- **一键呼出**：左键点击托盘图标，或按下全局快捷键（默认 **`Win+Shift+Q`**，可在设置中自定义录制；若冲突则自动回退 `Ctrl+Alt+Q`）。
- **二维码 + 微信小程序码（葵花码）**：结合 `rqrr` + `rxing` 识别各类标准/深色/高密度/高频动态刷新二维码（支持自适应 30 FPS 追踪与无损二进制透传），并内置纯 Rust 微信小程序码检测器，支持原图精准裁切转投。
- **不遮挡二维码的选区交互**：为识别到的每个二维码叠加清晰高亮边框与右上角圆形投屏按钮，完全避开二维码中心图案；点击投屏**不抢占焦点**，避免浏览器或弹窗二维码因失焦而关闭。
- **无感临时唤醒内置屏**：
  - 通过 `SetDisplayConfig` 临时启用内置屏幕，不写入系统显示拓扑数据库（不传递 `SDC_SAVE_TO_DATABASE`）。
  - 保持 VR 眼镜为主显示器，将鼠标限制在 VR 屏幕内避免误移出画面，并在退出投屏时快照恢复可能被系统偏移的窗口位置。
  - 在内置屏幕上按相近物理尺寸重新编码绘制高对比度二维码，既清晰易扫，又避免画面过大被远处扫到。
- **动态同步与自动退出**：投屏期间在 VR 端二维码原位保留点击穿透的流光边框及右上角关闭（`×`）按钮，持续追踪同位置二维码内容刷新（如过期自动刷新的登录码），二维码消失后自动关闭投屏并恢复单屏状态。

### 3. 原生 Windows 11 体验
- **极致轻量**：纯 Rust + Win32 原生实现（支持 `x64` 与 `ARM64`），无 WebView2 / Electron / 外部运行时，静默待机 0% CPU 占用。
- **自适应托盘图标**：支持 Per-Monitor V2 DPI 实时锐利渲染与 Windows 11 深/浅色任务栏自动反色；进入 VR 眼镜模式时图标亮起绿色提示。
- **原生设置面板与中英双语**：IBM Carbon 深色风格设置窗口，内置平滑状态过渡动效、可视化快捷键录制、托盘左键默认行为、开机自启开关、中英文切换（默认跟随系统语言）、一键恢复触控与日志目录入口。
- **标准 Windows 安装包与便携版并存**：提供用户级零 UAC 的 Inno Setup 安装包（`*-setup.exe`，支持系统「设置 → 应用」标准卸载）与单文件便携版；程序本身不干预安装路径，仅在手动开启「关屏自动禁用触控」时按需请求管理员权限（若已开启开机自启，将同步升级为免 UAC 计划任务）。

## 下载与安装

1. 前往 [**GitHub Releases**](https://github.com/vilicvane/vr-companion/releases) 下载对应架构的安装包（或单文件便携版）：
   - **Windows x64**：`vr-companion-windows-x64-setup.exe`（或便携版 `vr-companion-windows-x64.exe`）
   - **Windows ARM64**（如 Surface Pro 11）：`vr-companion-windows-arm64-setup.exe`（或便携版 `vr-companion-windows-arm64.exe`）
2. 运行安装包（默认用户级目录安装，无需管理员权限）或直接运行便携版 `.exe`：
   - 扫码投屏功能无需管理员权限即可开箱即用。
   - 当你在设置或托盘菜单中开启「关屏时自动禁用触控」时，程序才会请求管理员权限重启（若已开启开机自启，将同步升级为免 UAC 计划任务）。
3. 如需卸载，直接在 Windows **设置 → 应用 → VR Companion** 中卸载即可。

> **关于 Windows SmartScreen / Defender 提示**：当前发布的二进制文件尚未进行代码签名，首次下载或运行时可能触发 SmartScreen 或杀毒软件提示。你可以通过 Release 页面附带的 `SHA256SUMS.txt` 校验文件完整性，或按下方步骤自行从源码编译。

## 兼容性与说明

- **系统要求**：Windows 10（1903+）/ Windows 11（`x64` 与 `ARM64`）。
- **显示器兼容**：适用于具备内置屏幕（`INTERNAL` / `eDP` / `LVDS`）并外接 USB-C DP / HDMI 显示器或 VR/AR 眼镜的笔记本与二合一设备。
- **触控控制**：需要管理员权限（调用 `CM_Disable_DevNode` / `CM_Enable_DevNode`）以及符合标准 HID 规范的手指触控屏（`HID_DEVICE_UP:000D_U:0004`）。
- **临时唤醒内置屏**：少数独占全屏程序或窗口管理器在系统增删副屏瞬间可能会产生位置偏移，VR Companion 会在退出投屏时自动尝试恢复顶层窗口位置。

## 配置、日志与命令行参数

所有用户配置与日志统一保存在 **`%LOCALAPPDATA%\vr-companion\`**：

| 文件 | 说明 |
| --- | --- |
| `config.json` | 语言设置（`auto` / `en` / `zh-CN`）、点击托盘图标默认行为（`scan_code` / `open_settings`）、自动禁用触控开关、全局快捷键、二维码同步轮询间隔（`qr_poll_interval_ms`，默认 `250`）与消失判定次数（`qr_miss_threshold`，默认 `4`）。 |
| `state.json` | 记录当前由 VR Companion 禁用的触控设备实例 ID，用于异常退出后的安全恢复。 |
| `vr-companion.log` | 运行日志（也可直接在 **设置 → 打开日志** 中定位）。 |

### 命令行参数

| 参数 | 说明 |
| --- | --- |
| `--enable-touch-guard` | 写入开启关屏禁触控配置，若已开启开机自启则同步升级为免 UAC 计划任务，并接管运行。 |
| `--enable-autostart` / `--disable-autostart` | 为当前可执行文件注册或移除开机自启。 |
| `--cleanup` | 关闭运行中的实例、恢复触控屏并清理自启项（由卸载程序自动调用）。 |
| `--restore-touch` | 强制重新启用此前被 VR Companion 禁用的 HID 触控设备。 |
| `--replace` | 优雅关闭正在运行的旧实例并接管运行。 |
| `--open-settings` | 启动后立即打开设置窗口。 |
| `--allow-capture` | 取消遮罩与投屏窗口的 `WDA_EXCLUDEFROMCAPTURE` 保护（并接管现有实例），方便使用 OBS / 截图工具等录屏软件录制演示视频。 |

## 从源码构建

需要安装 [Rust 工具链](https://rustup.rs/)（`edition = "2024"`，Rust 1.85+）以及 Visual Studio Build Tools（C++ 桌面开发组件；如需交叉编译 ARM64，请额外勾选 MSVC ARM64 生成工具）。

```powershell
# 格式检查、静态检查与单元测试
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked

# 编译 Windows x64 Release 版本
cargo build --release --locked --target x86_64-pc-windows-msvc

# 交叉编译 Windows ARM64 Release 版本（如 Surface Pro 11）
rustup target add aarch64-pc-windows-msvc
cargo build --release --locked --target aarch64-pc-windows-msvc
```

## 开源协议

MIT © [Vilic Vane](LICENSE)
