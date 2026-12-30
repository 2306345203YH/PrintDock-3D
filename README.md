# PrintDock 3D

在一台 Windows 电脑上管理多台 3D 打印机。支持拓竹、快造 U1 和纵维立方 Kobra X。用手机选模型和零件，电脑负责排盘、切片和连接设备。发送前可以查看摄像头和盘面检查结果，打印中可以跟随设备层号查看 3D 刀路。

## 下载与安装

| 平台 | 下载 | 教程 |
|---|---|---|
| Windows x64 · 0.4.1 | [安装程序](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-PC-0.4.1-win-x64-Setup.exe) · [免安装 ZIP](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-PC-0.4.1-win-x64-Portable.zip) | [安装、切片器及配置迁移](docs/PC.md) |
| Ubuntu VPS · 0.4.1 | [服务器部署包](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-Server-0.4.1.zip) | [HTTPS、反向隧道与登录](deploy/README.md) |
| Android 10+ · 2.0.0 | [签名 APK](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-Android-2.0.0.apk) | [安装、配对与操作](docs/Android.md) |
| 源码 | [源码 ZIP](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-Source-0.4.1.zip) | [编译、打包与发布](docs/Release.md) |

[版本说明](https://github.com/2306345203YH/PrintDock-3D/releases/tag/v0.4.1) · [完整发布包](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/PrintDock-Release.zip) · [SHA-256 校验清单](https://github.com/2306345203YH/PrintDock-3D/releases/download/v0.4.1/SHA256SUMS.txt)

**只在局域网使用，安装 Windows 版即可。** 需要切片时按电脑端教程安装 Bambu Studio 或 Snapmaker Orca。Android 客户端需要连接自己的 PrintDock HTTPS 服务，使用期间电脑须保持运行。部署包不包含设备、账号或私人服务器设置。

## Android 原生操作

| 在线设备 | 选件新盘 | 逐层刀路 |
|---|---|---|
| ![在线设备](docs/images/devices.png) | ![选择零件](docs/images/parts.png) | ![逐层查看](docs/images/layers.png) |

截图来自 Android 16 模拟器。设备为模拟上报，模型和切片使用 [3MF Consortium 的公开示例](https://github.com/3MFConsortium/3mf-samples/blob/master/examples/core/cube_gears.3mf) 与本机切片器。安卓工作台使用原生控件和 OpenGL ES，第三方模型网站在隔离浏览器中登录和下载。

## 使用流程

1. 在「打印机总览」添加设备，已有加密配置时选「导入配置」。默认仅显示在线设备。
2. 从 MakerWorld 等模型站下载、上传手机文件，或导入 Studio 工程。支持 3MF、STL 和手机端 ZIP 选件。
3. 选择打印盘、部件与份数，指定机型，核对板型与工艺。可保存预设或只微调本次任务。
4. 生成新盘与切片，在预览中检查刀路。核对机器、耗材、实际装板和现场安全后，手动确认发送。
5. 查看状态、摄像头和已上报的打印层。机型、固件、喷头与厂商许可决定能否直发。自动盘面识别仅作辅助。

具体支持范围、已知限制和排错见[功能说明](docs/Features.md)。项目独立于打印机厂商。第三方组件、协议参考及许可见 [NOTICE.md](NOTICE.md)。

## 代码结构

| 目录 | 内容 |
|---|---|
| `desktop/` | Rust 桌面进程、设备适配、SQLite、切片、迁移与 HTTP 接口 |
| `app/static/` | 电脑端和独立浏览器使用的界面，编译进 Windows 程序 |
| `android/` | 原生 Android 客户端、Gradle 工程与签名脚本 |
| `deploy/` | VPS 的 Nginx、证书、受限 SSH 账号与 PC 初始化 |
| `packaging/` | Windows 安装包和发布文件构建脚本 |
| `docs/` | 分端安装、操作和发布教程 |

运行数据位于电脑端私有目录，默认不进入仓库。源代码包不附带商业切片器、FFmpeg、Ollama、语言模型权重或签名密钥。

## 许可与来源

项目根目录保留 [MIT 许可证](LICENSE)。第三方组件和数据按各自的许可提供，详见 [NOTICE.md](NOTICE.md)。内置的 [Kobra X 配置](desktop/resources/kx/README.md) 来自 OrcaSlicer，附带[配置源码](desktop/resources/kx/profiles.json)和 [AGPL v3 许可](desktop/resources/kx/LICENSE.txt)。
