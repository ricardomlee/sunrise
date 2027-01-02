# Sunrise 桌面预览版 · 未签名

这个版本用于验证源码构建和串流功能。主程序、安装工具和虚拟屏驱动均未获得公开签名。请先从发布页核对 ZIP 的 SHA-256。校验和不能证明发布者身份。

- **已有兼容的 Sunrise VDD**　保留现有驱动，按 README 检查设备与启动主机。无需重装。
- **尚未安装驱动**　此包不能直接安装虚拟屏。可以等签名版，或从源码构建普通开发版，以现有显示器做本机浏览器回环测试。公网虚拟桌面需要 Sunrise VDD。
- **自己维护测试环境**　需要自行负责测试证书、驱动目录签名、设备信任与恢复。在独立开发机上参照微软的[测试签名文档](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/test-signing-driver-packages)准备与当前源码版本一致的 INF、DLL 和已签名的 CAT。INF 本身保持原样。若改动或签署 DLL，必须重新生成并签署 CAT。之后从源码运行 `scripts\package-web.ps1 -VddPackage $signedDriverDir`。不要把私钥放进发布目录。
- **测试模式不会生成签名**。Sunrise 不会自动开测试模式、变更 Secure Boot、导入证书或放宽安装检查。未受信任的包会在驱动安装前停止。

签名状态、隐私说明和卸载方法见 [Code signing policy](code-signing.md)。
