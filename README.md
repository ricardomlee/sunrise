![Sunrise](docs/assets/sunrise-banner.png)

# Sunrise · 浏览器游戏串流

[English](README.en.md) · [下载 Windows 预览版（未签名）](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) · [部署指南](docs/windows-package.md) · [播放器指南](docs/player.md)

在另一台设备上打开 Chrome 或 Edge，就能看到自己电脑的桌面，启动游戏，用键鼠、手柄或触屏操作，听到游戏声音。客户端无需安装应用，主机无需保持 RDP 连接。

Sunrise 的 Windows 主机用 NVIDIA NVENC 编码 H.264 视频，通过 WebRTC 直传给浏览器里的 Rust/WebAssembly 播放器。公网桌面支持 IPv6 直连、通行密钥登录和可信设备管理。

## 从哪里开始

> **公开下载的 v0.1.0-preview.1 未签名。** 其中的 Sunrise 虚拟显示驱动（VDD）0.3.0.1 和安装工具仍要求 Windows 11 22H2 x64（内部版本 22621）起。安装工具会拒绝未签名驱动。Win10 适配在新版源码中，尚未包含在这个 ZIP 里。

| 使用方式 | 需要什么 |
| --- | --- |
| 浏览器观看和操作 | 支持 WebRTC 和 H.264 解码的 Chrome 或 Edge。客户端无需 Windows 11 或 NVIDIA 显卡。 |
| 公网虚拟桌面主机 | 支持 H.264 NVENC 的 NVIDIA 显卡、PowerShell 7.4+ x64 和已安装的兼容 Sunrise VDD。系统版本见下表。 |
| 本机试播 | Windows x64 开发环境、现有显示器和支持 NVENC 的 NVIDIA 显卡。无需虚拟屏、域名或公网端口。已在 Windows 11 上验证。 |

### Windows 主机兼容性

| 验证范围 | 结果 |
| --- | --- |
| 真机串流 | Windows 11 x64（内部版本 26340）、RTX 4060 Ti 和已安装的 VDD 0.3.0.1 已验证采集、NVENC 编码、浏览器播放和重连。 |
| 理论兼容 | 新版主机和 **VDD 0.3.0.2** 的最低目标是 **Windows 10 2004 x64（内部版本 19041）**。已完成构建和离线安装路径检查，尚未在 Win10 真机上验证安装与串流，新驱动也尚未上机。 |

旧系统缺少关闭采集边框的接口时，屏幕采集将沿用系统默认边框。[驱动兼容性与测试方法](docs/native-vdd.md#windows-compatibility)

### 还没装虚拟屏

在主机上安装 Git 和 Visual Studio C++ 生成工具，用 rustup 安装稳定版 Rust。保持桌面解锁，打开 PowerShell 运行以下命令。已有 `main` 源码的用户可在仓库根目录从第三行开始。

```powershell
git clone https://github.com/ricardomlee/sunrise.git
Set-Location sunrise
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

用同一台电脑的浏览器打开终端打印的完整链接。开发版默认只监听本机，静音、仅查看。链接里有临时凭据，请勿分享。按 Ctrl+C 停止服务。

### 已有兼容的 Sunrise VDD

按[部署指南](docs/windows-package.md)核对 ZIP 的 SHA-256，在普通权限的 PowerShell 中运行 `.\Start-Sunrise.ps1 -CheckOnly`。保留已安装的驱动。配置域名、HTTPS 和 IPv6 直连，确保 TCP 和 UDP 48443 可达。启动主机后，首次连接时用一次性配对码在客户端注册通行密钥。

**公网桌面会共享整个已解锁的 Windows 会话，包括通知。** 启动时 Sunrise 虚拟屏必须是唯一活动显示器。请只配对可信设备。管理员窗口需要[单独授权](docs/web.md#optional-administrator-input)，UAC 提示仍在主机确认。

## 按屏幕和网络调画面

- **默认 60 fps、均衡画质。** 虚拟屏自动匹配客户端，也可手选 1080p、1440p、4K 和 16:10 等模式。显示器刷新率与串流帧率分开设置，串流可选 60 或 120 fps。
- **网络不稳时**，在播放中切到「稳定优先」。带宽充足时可选「画质优先」。三档都自动调节码率，切换无需重连。
- **排查卡顿时**，在「信息」里查看解码尺寸、接收码率、丢包和延迟。[播放器指南](docs/player.md)还介绍了声音、手柄、鼠标锁定和断流恢复。

## 源码与签名

`main` 是当前开发主线。[虚拟显示驱动](drivers/sunrise-vdd) → [采集与 NVENC](crates/sunrise-media-engine) → [WebRTC 主机](crates/sunrise-web) → [浏览器播放器](crates/sunrise-viewer)。[GameStream 兼容实验](docs/gamestream.md)单独保留，浏览器串流无需 Moonlight 或 Sunshine。

[Windows 构建记录](https://github.com/ricardomlee/sunrise/actions/workflows/desktop-preview.yml)中的 `desktop-preview` 包含未签名 ZIP 和 SHA-256 校验文件。只有推送新的 `vX.Y.Z-preview.N` 标签并通过检查后，工作流才会发布预览版。

[构建与测试](docs/web.md#repeatable-tests) · [延迟测试](docs/web.md#local-web-latency-test) · [打包与发布](docs/signpath.md) · [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE)

**[Code signing policy](docs/code-signing.md)** · 已向 [SignPath Foundation](https://signpath.org/) 申请 [SignPath.io](https://signpath.io/) 免费开源签名，正在等待审核。当前公开预览版未签名。
