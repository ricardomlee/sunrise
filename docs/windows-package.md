# Sunrise 0.1.0 · Windows x64 桌面预发布包

用 Chrome 或 Edge 打开自己的 Windows 桌面。默认自动匹配客户端屏幕，使用均衡画质。

## 开始之前

- 使用已登录、已解锁的本机控制台。当前 Windows 桌面的所有内容都会出现在串流里。
- **虚拟桌面主机**需要支持 H.264 NVENC 的 NVIDIA 显卡。启动公网桌面时，Sunrise 虚拟屏须为唯一活动显示器。安装驱动不会自动停用其他显示器。
- **版本与验证范围**　主机和 VDD 0.3.0.6 面向 Windows 10 2004 x64（内部版本 19041）及更新系统。已通过离线检查，Win10 真机安装和串流仍待验证。已实测的组合是 Windows 11 x64、RTX 4060 Ti 和 VDD 0.3.0.1、0.3.0.3、0.3.0.4、0.3.0.5、0.3.0.6。0.3.0.6 的 AV1 直出在 Edge 验证通过。HEVC 直出用独立 WebRTC 接收端解码验证，测试机默认 Edge 未提供 H.265 协商。旧版 0.3.0.1 安装包仍要求内部版本 22621 起。
- **浏览器客户端**需要能解码 H.264 的 Chrome 或 Edge，无需安装虚拟屏驱动，也不受主机的 Windows 版本要求限制。
- 主机需要 [Microsoft Visual C++ v14 x64 运行库](https://learn.microsoft.com/zh-cn/cpp/windows/latest-supported-vc-redist)和标准安装位置的 PowerShell 7.4 或更高版本（x64）。公网进程以当前用户普通权限运行。采集和可选的管理员输入进程在同一会话单独运行，启动时需在主机确认 UAC。
- 使用公网入口时，主机和客户端需要可直连的 IPv6。域名的 AAAA 记录直接指向主机本地的公网 IPv6。网络须允许该地址的 TCP 和 UDP 48443。启动器不会修改防火墙、安装服务或设置开机启动。
- 从可信来源核对整个 ZIP 的 SHA-256，解压到仅可信用户能修改的目录。包内校验用于发现损坏。请勿在来源不明的脚本上确认 UAC。参阅 [签名政策](code-signing.md) 了解签名、隐私和卸载说明。
- **如果包内有 UNSIGNED.md**，主程序、安装工具和驱动均未签名。请先阅读该文件。仅在已有兼容驱动时使用桌面功能，跳过安装步骤。没有驱动时，可按[项目首页](https://github.com/ricardomlee/sunrise)从源码构建开发版，用现有显示器在本机试播。

## 检查或安装虚拟屏

在解压目录中用普通权限运行以下检查。它们不会开启端口、安装驱动、添加信任或重启电脑。

```powershell
.\Start-Sunrise.ps1 -CheckOnly
.\Install-SunriseVdd.ps1
```

显示 `Already installed.` 即可跳到启动。标有 `local-test` 的包仅供已信任对应测试证书的开发机使用。其他机器请使用适用于该主机的正式签名驱动包。不要为安装关闭 Windows 签名验证。

首次安装或升级时，先停止 Sunrise，保存工作并备好旧驱动。仅在本机管理员 PowerShell 中执行 `.\Install-SunriseVdd.ps1 -Install`。可能短暂黑屏。工具只匹配 Sunrise 的设备 ID，不会强制降级或自动重启。若 Windows 提示重启，请先在本机处理，随后再次检查。出现问题时，停止 Sunrise，在设备管理器中找到 Sunrise 虚拟显示适配器，使用“回退驱动程序”或选择已保存的旧版。不要卸载显卡驱动。

## 连接前检查

1. 在 Windows 显示设置中确认 Sunrise 是唯一活动输出。先准备好回到物理屏的办法。
2. 使用 DNS 直连记录。若域名托管在 Cloudflare，将记录设为「仅 DNS」。先确认客户端能访问主机 IPv6。
3. 准备域名证书。已有证书时，将完整 PEM 证书链和匹配的未加密私钥合并到 `%LOCALAPPDATA%\Sunrise\<域名>\tls.pem`，限制文件读取权限。也可按文末步骤申请。

## 选择画面

在 **设置** 中选择 **分辨率** 和 **帧率**，默认均为自动。支持 16 种尺寸，包括 2560 × 1440、3840 × 2160 和 1920 × 1200、2560 × 1600、3840 × 2400 等 16:10 尺寸。浏览器按屏幕像素和绘制间隔估算。缩放、省电或后台限速可能影响估算，可手动指定。

安装或更新虚拟屏驱动前请保存进度并退出游戏。虚拟显示器会短暂断开，已打开的全屏游戏可能需要重启。

**帧率** 自动档在检测到 120 Hz 及以上时使用 120 fps，其余使用 60 fps。虚拟屏初始刷新率和帧率同步。游戏主动切到其他模式时，主机会在同一连接上重新打开虚拟屏直出，保留目标帧率。游戏选择 75 Hz 而目标为 120 fps 时，每秒最多有 75 张不同画面。144 Hz 配 120 fps 等非整数倍组合由 VDD 0.3.0.4 及以上版本在编码前选帧。0.3.0.5 缩短同一显卡切换模式时的停顿。从 0.3.0.6 起，连续多帧编码严重超时时，驱动会临时将 Sunrise 专用进程的 GPU 调度等级提高到 Realtime。负载回落、画面空闲或采集结束时恢复原值。游戏帧率可能受影响。更新显示驱动会重新枚举设备，安装前请先退出游戏。

点 **应用并重连** 后，桌面可能闪烁，游戏窗口也可能重新布局。可在 **信息** 核对主机虚拟屏和收到的画面。浏览器只保存成功播放的选项。断开后约 10 秒内重连会保留模式，之后会尝试恢复原模式。若会话、设备或显示布局变更，主机会放弃恢复，避免误改其他屏幕。

## 启动

从解压目录打开普通权限 PowerShell。

```powershell
$domain = 'desk.example.com'   # 换成自己的域名
$ip = Read-Host '输入本机公网 IPv6 地址'
.\Start-Sunrise.ps1 -Domain $domain -IPv6 $ip -Audio
```

在主机确认采集进程的 UAC 提示。

在另一个普通权限 PowerShell 窗口中，运行 `.\scripts\pair-device.ps1 -Domain desk.example.com`。客户端打开 `https://desk.example.com:48443/`，选择 **配对新设备**，在 10 分钟内输入本机显示的一次性配对码，然后设置通行密钥。示例域名请换成自己的域名。

键鼠默认可用，须在页面点击启用。加 `-ViewOnly` 可限制为观看。已安装兼容 ViGEmBus 的主机可加 `-Gamepad`，将浏览器手柄映射为 Xbox 手柄。按 Ctrl+C 停止本次服务。升级或回退时先停止进程，再从另一份解压目录启动整套程序。请勿混用不同版本的网页和本机进程。

## 同时使用 Tailscale

主机仍需配置上面的公网入口。在已登录同一 tailnet、已启用 MagicDNS 和 HTTPS 的环境下，给启动命令加上 `-Tailscale`。此时客户端可通过 Tailscale IPv4 连接。按需加上 `-Gamepad` 和 `-AdminInput`，两个入口使用相同的开关。

```powershell
.\Start-Sunrise.ps1 -Domain $domain -IPv6 $ip -Audio -Tailscale
```

在主机的另一个窗口运行以下命令。客户端打开打印出的 HTTPS 地址，使用为该域名生成的配对码。浏览器按域名保存通行密钥，已在公网域名配对的设备也需要在此入口配对一次。查看或撤销设备时请指定对应的域名。

```powershell
$name = (tailscale.exe status --json | ConvertFrom-Json).Self.DNSName.TrimEnd('.').ToLowerInvariant()
"https://${name}:8444/"
.\scripts\pair-device.ps1 -Domain $name -Port 8444
```

Tailscale Serve 在 tailnet 内提供 HTTPS 8444，转发到本机回环地址 127.0.0.1 的 18091 端口。WebRTC 使用主机 Tailscale IPv4 的 UDP 48443。检查 tailnet 访问规则和防火墙是否允许这些端口。启动器不会更改访问规则或启用 Funnel。端口被占用或 Tailscale 暂时离线时，公网入口保持运行，主机定期重试 Tailscale。两个入口共用一个串流名额，换入口前请先结束当前串流。

## 全屏游戏与采集恢复

游戏切换到同一块 Sunrise 屏的其他受支持模式后，主机会跟随新的实际尺寸重建画面并请求关键帧。游戏可能覆盖客户端选择的分辨率。需要固定尺寸时，可将游戏设为无边框窗口，并匹配虚拟屏尺寸。

使用启动器时，采集进程退出后会自动重启。浏览器连接仍在时，主机会尝试原地恢复。若 Windows 已锁屏、切到 RDP、接入其他屏幕或更换了显示路径，请先恢复原来的独占虚拟屏和本机控制台，再重新连接。主机不会自动改采其他屏幕。

## 可选的管理员输入

首次在本机运行 `.\scripts\set-admin-password.ps1` 设置独立的 Sunrise 口令。该工具会请求 UAC 确认，并在 Program Files 下建立受限应用目录。启动时加 `-AdminInput`。在浏览器的 **设置 → 管理** 中输入口令，个人设备可勾选 **记住本浏览器的管理员授权** 后点 **启用**。

授权跟随该浏览器配置和该次通行密钥配对。再次登录后点 **启用管理员控制** 即可。**取消授权** 会释放控制。重设本机口令会让全部已记住的授权失效。设备遗失时，从另一设备的 **可信设备** 撤销相应通行密钥。

只支持同一用户、同一普通桌面中的管理员窗口。UAC、安全桌面和 SYSTEM 窗口仍需在主机处理。如遇受保护菜单占用鼠标，请在主机按 Esc。

## 可选的域名证书自动续期

若使用 Cloudflare 托管 DNS，可在本机单独配置仅限该区域的 DNS 编辑令牌。以下命令需分别执行并检查结果。配置工具会要求确认签发条款。测试签发不会替换线上证书。最后一步会创建当前用户的续期计划任务。使用其他证书管理器时跳过此节。

```powershell
$domain = 'desk.example.com'
$certs = Join-Path $env:LOCALAPPDATA 'Sunrise\Certificates'
New-Item -ItemType Directory -Force -Path $certs | Out-Null
Save-PSResource Posh-ACME -Version 4.37.1 -Path $certs -Repository PSGallery
.\scripts\configure-certificate.ps1 -Domain $domain
.\scripts\renew-certificate.ps1 -Domain $domain -Staging
.\scripts\renew-certificate.ps1 -Domain $domain
.\scripts\schedule-certificate.ps1 -Domain $domain
```

请保护用于配置的 Windows 账户及其应用数据。同一账户下运行的程序能够访问这些材料。
