![Sunrise](docs/assets/sunrise-banner.png)

# Sunrise · 浏览器游戏串流

[English](README.en.md) · [部署指南](docs/web.md) · [原生虚拟显示器](docs/native-vdd.md) · [延迟测试](docs/web.md#local-web-latency-test)

Sunrise 让你在浏览器里打开自己的 Windows 桌面，启动游戏，用键鼠、手柄或触屏操作，听到主机的声音。主机运行 Rust 服务，客户端用 Chrome 或 Edge 打开链接即可。

Sunrise 自研了 Windows 虚拟显示驱动、采集和编码管线、串流服务与 Rust/WebAssembly 播放器。浏览器串流独立运行，无需 RDP、Moonlight 或 Sunshine。

## Windows 桌面预发布包

[Code signing policy](docs/code-signing.md) · [未签名预览版](docs/unsigned-preview.md) · [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE)

Sunrise 正在准备申请免费开源签名。未签名预览包可配合已安装的兼容 VDD 使用，无法直接为新电脑安装虚拟屏。开发者可在 x64 VS Developer PowerShell 中运行 `.\scripts\package-web.ps1 -UnsignedPreview -RestoreWdk` 生成独立预览包。该命令只构建并校验，不安装设备。

[0.1.0 桌面包](docs/windows-package.md) 同时包含浏览器播放器、主机、Sunrise VDD 和本机安装工具。用普通权限检查解压包，首次安装或升级驱动时再单独确认。标为 local-test 的版本只供已信任对应测试签名的开发机验证。启动时指定域名和本机公网 IPv6，域名证书另行配置。

从源码打包时，先准备[同一版本的签名驱动](docs/native-vdd.md#build-the-unsigned-lab-driver)，再用普通权限的 PowerShell 7.4+ 运行 `.\scripts\package-web.ps1 -VddPackage $signedDriverDir`。ZIP 和 SHA-256 校验文件保存在 `target\packages`。桌面版只开放串流和本机管理命令。下节的开发版支持回环测试、跑分和实验模式。

## 从本机开始

准备一台已登录并解锁的 Windows x64 主机，使用支持 NVENC 的 NVIDIA 显卡。安装稳定版 Rust 和 Visual Studio C++ 生成工具后，在仓库根目录用 PowerShell 运行以下命令。

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.121 --locked
.\scripts\build-web.ps1
.\target\release\sunrise-web.exe
```

在本机浏览器打开终端打印的完整链接。这个配置采集现有桌面，只监听本机回环地址，默认静音、仅查看。首次验证无需安装虚拟显示驱动。按 Ctrl+C 停止服务，当前链接随之失效。

| 想做什么 | 从哪里开始 |
| --- | --- |
| 在另一台设备上启动和操作游戏 | [公网 IPv6 直连桌面](docs/web.md#direct-ipv6-desktop-on-windows) · 指定一个 IPv6 地址，使用 TCP 和 UDP 48443 |
| 使用独立的虚拟游戏桌面 | [Sunrise VDD](docs/native-vdd.md#stream-the-sunrise-display) · 已签名的驱动、本机控制台、60 或 120 fps 游戏档 |
| 排查操作延迟、画面停顿或掉帧 | [性能面板](docs/web.md#finding-the-source-of-lag) · [采集和编码测试](docs/media-engine.md) · [断流恢复](docs/web.md#recovering-during-playback) |

**公网桌面会共享整个已解锁的 Windows 会话。** 该模式要求 Sunrise 虚拟屏是唯一活动显示器。普通权限进程提供网页服务，单独的采集进程访问驱动。

日常直接从浏览器登录 Sunrise。若临时用了 RDP，请在远程桌面仍连接时运行[切回 Sunrise VDD](scripts/return-to-vdd.ps1)。直接关闭 RDP 窗口可能使 Windows 会话留在断开状态，虚拟屏在线也无法采集。[切换步骤](docs/web.md#returning-from-rdp)

推荐使用[域名、自动续期和通行密钥](docs/web.md#https-domain-and-passkeys)。主机本地生成一次性配对码，10 分钟内在新设备上选择 **配对新设备**。以后用系统指纹、人脸或 PIN 登录。已配对的密钥在重启后仍有效。在 **设置 → 管理 → 可信设备** 中验证并撤销指定密钥，会同时断开使用它的连接。管理员输入需要单独授权。

直接用裸 IPv6 地址启动时，每次启动都会生成新的自签名证书和连接码。请先核对完整指纹。域名模式只接受通行密钥登录，证书校验失败时请停止连接。

## 画面怎么传

公网桌面默认自动匹配客户端屏幕，以 60 fps 串流。**设置** 里可以分别指定虚拟屏分辨率、刷新率、串流帧率和采集方式。选择 **应用并重连** 后，主机会临时切换唯一的 Sunrise 虚拟屏，支持 2560 × 1440、3840 × 2160 及 16:10 等原生模式。**信息** 显示实际模式和解码尺寸。断流约 10 秒后，如会话与显示器仍匹配，主机恢复连接前的模式。

**串流设置 → 串流偏好** 默认 **均衡**，网络波动后会暂缓提速。共享 Wi-Fi 或频繁卡顿时选 **稳定优先**，给带宽多留余量。网络稳定、想更快恢复画面细节时选 **画质优先**。播放中可以随时切换，浏览器会记住选择，无需重连。

三档都按网络状况调节码率，保留所选的分辨率和目标帧率。**视频上限** 默认自动，也可以单独调低。打开串流设置，切到 **信息** 查看调节原因、实际接收码率、丢包率、缓冲和解码耗时。音频、重传和协议开销会额外占用带宽。

屏幕采集用 Windows Graphics Capture 获取虚拟屏的原生画面。直出优先走 IddCx，连续取不到画面时可切到同一块虚拟屏的 Windows 采集。两条路径都由 NVENC 编成 H.264。静止时桌面只偶尔重复一帧，实际帧率随游戏、网络和客户端显示能力变化。

视频只走 **WebRTC（UDP）**。如果网页能打开却一直没有首帧，先检查媒体端口的 UDP 连通性。原生视频和 Canvas 自绘共用同一条 WebRTC 视频轨。输入、声音和性能数据通过独立的 WebSocket 传输。

开启自动恢复时，已有画面的连接中断后，播放器会按原画质最多尝试重连两次。恢复后需重新启用控制。[播放与断流恢复](docs/web.md#recovering-during-playback)

## 开始操作

在主机授权相应功能后，连接到 IPv6 桌面并选择 **启用控制**。用通行密钥登录后，12 小时内刷新同一标签页会自动接回正在播放的画面。主动断开后再刷新只恢复登录。新标签页或主机服务重启后需要重新验证。

- **键鼠**　玩第一人称游戏时可选择 **锁定鼠标**。默认按 Esc 或切走窗口会立即松开按键。60 秒内回到同一连接，点画面即可继续，第一下点击不会传到主机。按 Shift+Esc 或点释放按钮结束控制。
- **快捷键**　在 **输入** 面板向主机发送 Esc、Win 或 Alt+Tab。需要转发实体快捷键时，先点 **全屏**，再选 **启用控制 → 输入 → 捕获快捷键**。浏览器授权后 Esc 发给主机，Shift+Esc 释放控制。
- **手柄**　将手柄连接到浏览器所在设备，按 A 后在 **输入** 面板查看识别状态。支持一个浏览器标准映射手柄，也可选 **切到触屏**。主机通过已安装的 ViGEmBus 提供虚拟 Xbox 360 手柄。
- **声音**　选择 **开启声音** 收听 Windows 默认播放设备的声音，包括其他应用和通知。Sunrise 不采集麦克风。
- **画质**　在 **信息** 查看显示比例、编码目标和实际视频码率。如果大屏放大后文字发糊，在 **设置** 中选 **原始像素 · 避免放大** 即可居中显示，无需重连。小屏仍会等比缩小。

普通控制遇到任务管理器等管理员窗口时，会退回仅查看。若出现 **切回上一窗口**，可以尝试返回刚才的普通窗口，确认画面后再点 **启用控制**。

**通知区右键**　NVIDIA 的托盘菜单可能独占鼠标，连管理员控制也无法收起。远程桌面会拦截对 NVIDIA 图标的右键和触屏长按，无法及时识别的通知图标也会提示并跳过这次操作。当前控制保持有效。若受保护的菜单已打开，请在主机键盘按 Esc，再点 **启用控制**。

要操作管理员窗口，主机需另外启动[本机管理员输入进程](docs/web.md#optional-administrator-input)。使用通行密钥登录的主机可以运行 [设置口令工具](scripts/set-admin-password.ps1)，为 Sunrise 单独设置口令。启动输入进程时指定口令文件，服务重启后仍可用同一口令。未指定文件时沿用本次进程的 32 位控制码。连接后打开 **设置 → 管理**，输入口令或控制码，按回车或点 **启用**。若授权失败，先看输入框下方的原因。显示倒计时时，等倒计时结束再试。

**个人设备可以只输一次口令。** 首次输入 Sunrise 口令时勾选 **记住本浏览器的管理员授权**，点 **启用**。以后用同一浏览器和同一把通行密钥登录，点 **启用管理员控制** 即可。可以随时在 **设置 → 管理** 选择 **取消授权**。更换浏览器、清除站点数据、撤销配对或重设口令后需要重新授权。UAC 提示请在主机上确认。

切换全屏或关闭设置后，页面仍有焦点时自动恢复控制。普通和管理员控制都能暂停 60 秒。使用本机口令授权后，刷新同一标签页也可在这 60 秒内点画面继续，第一次点击只用于恢复。再次刷新不会延长暂停。超时、主动释放或断开后需要重新启用控制。

## 游戏库（计划中）

目前请先连接桌面，再打开游戏。后续计划增加独立的游戏库入口。登录后可以用鼠标、触屏或手柄选择主机上已添加的游戏，一键启动并进入串流。已有游戏在运行时可以继续游玩，退出后可以返回游戏库。桌面入口会保留。

## 代码与测试

| 模块 | 职责 |
| --- | --- |
| [sunrise-vdd](drivers/sunrise-vdd) | Windows IddCx 虚拟显示驱动 |
| [sunrise-media-engine](crates/sunrise-media-engine) | GPU 纹理交接、NVENC 编码与性能测量 |
| [sunrise-web](crates/sunrise-web) | 会话与访问控制、基于 str0m 的 WebRTC 发送、输入与音频 |
| [sunrise-viewer](crates/sunrise-viewer) | Rust/WASM 播放器、浏览器输入、性能面板与重连 |

运行 `cargo test --workspace --locked` 检查工作区。用[浏览器测试](docs/web.md#repeatable-tests)验证 WebRTC 视频、输入和重连。

仓库另保留了 [GameStream 兼容性实验](docs/gamestream.md)。其中的 `sunrise-daemon`、Moonlight 配对流程和 RTSP 端口仅用于该实验。
