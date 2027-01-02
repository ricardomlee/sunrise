# Sunrise · 浏览器游戏串流

[English](README.en.md) · [下载 Windows 预览版](https://github.com/ricardomlee/sunrise/releases/tag/v0.1.0-preview.1) · [主机部署](docs/windows-package.md) · [播放器指南](docs/player.md)

<!-- TODO: 替换为 GitHub user-attachments 60fps 实机演示 MP4 -->
![Sunrise](docs/assets/sunrise-banner.png)

用平板、轻薄本或另一台电脑打开浏览器，就能操作家里的 Windows 桌面，使用键鼠、触屏或手柄玩游戏，听到系统声音。
客户端无需安装软件，主机装好虚拟屏后无需接显示器，串流沿用本机控制台会话。

## 为什么做 Sunrise

**让不同屏幕都能用原生分辨率。**
自研的 IddCx 虚拟屏提供 16 种分辨率和 6 档刷新率，覆盖 16:9、16:10 和 60–165 Hz。
可以自动匹配，也可以手动选择屏幕模式，再独立设置 60 或 120 fps。VDD 0.3.0.4 起，144 Hz 转 120 fps 等非整数倍组合会在编码前选帧。
例如，4K 电视可选 3840 × 2160、60 fps，高刷笔记本可选 2560 × 1440、120 fps。
桌面版只用 Sunrise VDD 直出。游戏切换模式或直出中断时，主机会在原连接上重新打开同一块虚拟屏并请求关键帧。
断开约 10 秒后，主机会在显示环境仍匹配时尝试恢复原模式。

**让每帧少排一次队。**
主机和浏览器播放器用 Rust 2024 编写，驱动保留 Windows 所需的 C++ 接口。
主机通过显卡驱动的 `nvEncodeAPI64.dll` 硬件编码，使用单帧 VBV，禁用 B 帧。直出支持 H.264、AV1 和 HEVC。AV1 和 HEVC 直出需要 VDD 0.3.0.3 或更新版，以及支持相应格式的显卡和浏览器。
`str0m` 将视频通过 WebRTC 直送浏览器，Rust/Wasm 播放器随页面加载。
日常播放无需安装 FFmpeg 或 CUDA SDK。

**自己的主机，直接连接。**
公网桌面支持 IPv6 直连、域名 HTTPS 和通行密钥登录，可随时撤销设备。
对外的程序以普通用户权限运行，采集和可选的管理员输入由独立本机进程处理。
启动器保留 UAC，不会安装常驻系统服务或修改防火墙。

**看清卡在了哪里。**
打开「信息」查看实际编码、分辨率、码率、丢包、解码和绘制。独占全屏游戏可选「跟随游戏 · 不切屏」，让游戏管理分辨率和刷新率。
在支持逐帧探测的连接中，播放器按 RTP 时间戳对齐同一帧的主机和浏览器记录。
可以分辨等待新帧、编码、发送排队和浏览器呈现的影响。
网络分段是估算值，软件计时无法测到屏幕像素真正发光的时刻。

## 30 秒看懂怎么开始

### 路径 A · 用源码构建本机显示器测试工具

准备好支持 H.264 NVENC 的 NVIDIA 显卡、稳定版 Rust、Visual Studio C++ 生成工具和 Windows SDK。
下载并解压 [main 源码](https://github.com/ricardomlee/sunrise/archive/refs/heads/main.zip)。
在仓库根目录打开 PowerShell，首次编译需要一些时间。

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe --version
.\target\release\sunrise-web.exe
```

保持桌面解锁，将终端打印的私密链接粘贴到本机 Chrome 或 Edge。
默认仅观看，按 Ctrl+C 停止。此测试工具无需安装虚拟屏。桌面发行包只包含虚拟屏直出。

### 路径 B · 无显示器主机和公网桌面

先读[部署指南](docs/windows-package.md)，准备好可用的 Sunrise 虚拟屏、域名证书和公网 IPv6。
在解压后的桌面包中，先检查驱动，再启动主机，最后在第二个窗口生成配对码。
将示例域名换成自己的域名。

```powershell
.\Install-SunriseVdd.ps1
.\Start-Sunrise.ps1 -Domain desk.example.com -IPv6 (Read-Host '本机公网 IPv6') -Audio
.\scripts\pair-device.ps1 -Domain desk.example.com
```

第一条命令仅检查。首次安装需要受信任的签名驱动和显式的 `-Install`。
在客户端打开 `https://desk.example.com:48443/`，选择「配对新设备」，在 10 分钟内完成确认。
默认用 60 fps 和均衡画质，播放中可以切换到稳定优先或画质优先。

**同时使用 Tailscale** 时，给上面的启动命令加上 `-Tailscale`。客户端可用主机的 `https://机器名.网络名.ts.net:8444/`，无需公网 IPv6。两个入口共享同一个桌面和控制权限配置，同一时间只接受一个观看者。首次使用新域名需[单独配对](docs/windows-package.md#同时使用-tailscale)。

全屏游戏改变分辨率或刷新率时，Sunrise 会跟随同一块虚拟屏重建采集。采集进程意外退出时，启动器会自动重启它。恢复期间画面可能短暂停顿。

## 当前版本与兼容性

| 范围 | 状态 |
| --- | --- |
| 真机实测 | Windows 11 x64、RTX 4060 Ti、Sunrise VDD 0.3.0.1、0.3.0.3 和 0.3.0.4 已验证桌面串流。0.3.0.3 的 AV1 直出已在 Edge 验证，HEVC 直出已用独立 WebRTC 接收端解码验证 |
| 当前源码 | 主机与 VDD 0.3.0.4 以 Windows 10 2004 x64（19041）为最低目标，已通过构建和离线检查，尚待 Win10 真机验证 |
| 公开预览包 | v0.1.0-preview.1 附带旧版 VDD 0.3.0.1，安装工具要求 Windows 11 22H2 起 |
| 客户端 | 支持 H.264 WebRTC 的 Chrome 或 Edge，实际帧率取决于主机、网络、客户端解码与屏幕刷新率 |

**公开预览包未签名**，安装工具会拒绝未签名驱动。已有兼容驱动的主机可以继续使用。
SignPath Foundation 的申请及驱动目录签名资格仍待确认，详见[签名政策](docs/code-signing.md)。

公网桌面要求虚拟屏为唯一活动显示器。手柄映射需要主机已有兼容的 ViGEmBus。
远程操控覆盖普通桌面，UAC 安全桌面仍需在本机确认。

[架构与协议](docs/internals/architecture.md) · [测试与测量](docs/internals/benchmarks.md) · [发布流程](docs/internals/releasing.md)

按 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 授权。
