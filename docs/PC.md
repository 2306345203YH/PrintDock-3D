# PrintDock 电脑端安装与迁移

适用于 Windows 10 1809 及以上、Windows 11 的 x64 电脑。安装后由本机 Rust 程序连接打印机，单独在局域网使用时无需服务器或手机。

## 同事收到配置后

1. 先连接打印机所在的局域网。核对安装包、配置文件和发送人。只接收可信管理员的文件。此安装包尚未使用 Windows 商业代码签名证书，发布者可能显示为未知。可让发送人通过其他渠道提供 SHA-256，在 PowerShell 运行 `Get-FileHash .\PrintDock-PC-0.4.1-win-x64-Setup.exe` 核对。
2. 双击安装包，默认装在当前用户的 `%LOCALAPPDATA%\Programs\PrintDock`。程序使用 Microsoft Edge WebView2，缺少时安装[官方常青运行时](https://developer.microsoft.com/microsoft-edge/webview2/)。双击 PrintDock，或在程序运行时打开 [电脑本机界面](http://127.0.0.1:8765/)。
3. 在「打印机总览」右上角点「导入配置」，选择 `PrintDock-LAN.pdock`，粘贴发送人单独提供的迁移口令。先点「预览配置」，核对设备名称、新增数量和跳过数量，再点「确认导入」。本机已有的设备和预设不会被覆盖。
4. 等待约一分钟，点刷新。总览默认只显示在线设备，未连接的机器在「查看离线」内。两台电脑如果不在同一局域网或 DHCP 改了地址，先核实机器上的 IP。拓竹设备可在「添加打印机」按同一序列号重新登记地址和 LAN 访问码。不要把私网地址直接暴露在公网。
5. 首次使用先打开「机内文件」或「检查盘面」验证读取。配置导入本身不会打印。多台电脑会各自检查盘面，发送前与其他操作者核对，避免两人同时派单。现场确认打印板、喷嘴、料槽和盘面后再按「确认发送并打印」。

迁移文件仅含有局域网地址的设备、相应访问码或 API Key 以及已保存的切片预设。拓竹云账号、纯云设备、历史任务、模型、服务器密码、隧道密钥、签名密钥均不在内。配置使用随机密钥和 AES-256-GCM 加密，口令是解密密钥，与配置分开传递。持有两者的人可以取得设备的局域网权限。口令没有自动失效时间，停止共享时请更换机器的访问码和 API Key。

## 安装切片器与相机组件

如果公司电脑不允许写开始菜单或注册表，请在安装向导中选择「便携安装」，选择自己有写入权限的目录。之后从该目录双击 PrintDock.exe 启动。便携模式不创建系统卸载项，移除前请先退出托盘程序并备份数据。

- 拓竹与 STL 转工程需要安装 [Bambu Studio](https://bambulab.com/zh-cn/download/studio)。如未识别，将用户环境变量 `BAMBU_STUDIO_ROOT` 设为含 `bambu-studio.exe` 的文件夹，退出托盘程序后重开。
- 快造 U1 和纵维立方 Kobra X 使用 [Snapmaker Orca](https://www.snapmaker.com/snapmaker-orca) 命令行切片。可用 `SNAPMAKER_ORCA_ROOT` 指定含 `snapmaker-orca.exe` 的文件夹。KX 需要开启局域网模式。
- 高清摄像头解码需要 [FFmpeg](https://ffmpeg.org/download.html)，将 `ffmpeg.exe` 所在文件夹加入用户 PATH。自动识别需要 [Ollama](https://ollama.com/download/windows) 及 `ollama pull qwen3-vl:8b`。模型下载体积较大。未配置识别环境时不会自动判定空盘，请在机旁核实后按界面提示手动确认。
- 新固件的本地控制受厂商授权限制。可以查看状态不等于能直发。要另行使用云设备，请在同事自己的电脑上登录自己的拓竹账号。

## 从模型开始

打开「3MF 工作台」，导入可信的 3MF 或 STL。选择盘号、在线设备，保留整盘或在零件行调整数量。STL 基于 A1、0.4 mm、PLA 和纹理 PEI 板建立初始工程。核对实际机型、耗材及板型，使用「本次微调」或预设，切片后先打开 3D 刀路预览。原始导入文件不会因调整而改变。

## 以后再次导出

先退出托盘内的 PrintDock。在 PowerShell 中运行下面命令，新目录不能已存在。

```powershell
Set-Location "$env:LOCALAPPDATA\Programs\PrintDock"
$dest = Join-Path $env:USERPROFILE ("PrintDock-LAN-" + (Get-Date -Format yyyyMMdd-HHmmss))
Start-Process -FilePath .\PrintDock.exe -ArgumentList ('--export-lan "' + $dest + '"') -Wait -WindowStyle Hidden
& .\copy-share-code.cmd (Join-Path $dest 'share-code.dpapi')
```

只发送新目录中的 `PrintDock-LAN.pdock`。最后一条命令把迁移口令放到剪贴板，单独通过可信渠道传递，随后清空剪贴板。请勿发送 `share-code.dpapi`、整个导出目录或 `.local`。另一台电脑不能直接读取你的 Windows 加密凭据。

## 更新和备份

关闭窗口仍会留在托盘。更新之前右键托盘图标并选「退出」，备份程序所在目录中的 `.local`，旧版还可能使用 `%LOCALAPPDATA%\TZZKPrinterControl`。通过相同安装路径覆盖升级。不要将备份或数据库放进 GitHub。卸载仅移除程序，用户数据目录需由原用户自行保管。手机远程访问请另看服务器部署教程。
