# 从源码构建和整理本地发布包

工具和数据分开存放。请解压源码 ZIP 到一个新的可写目录，在根目录开 PowerShell 7.3 或更新版。以下步骤不需要连接打印机、登录 VPS 或推送 GitHub。只编译某一端时只做对应小节。

## Windows 电脑端

使用 x64 Windows、[Rust stable MSVC](https://rustup.rs/)、Visual Studio Build Tools 的「使用 C++ 的桌面开发」及 Windows SDK，安装 [Inno Setup 6](https://jrsoftware.org/isdl.php)。本次构建使用 6.7.3。Windows 界面使用 WebView2。初次构建需要网络，缓存放在源码目录的 `.local`。

```powershell
.\desktop\build.ps1
.\packaging\windows\build.ps1
```

第一条会运行单元测试并在根目录生成 `PrintDock.exe`，运行中的同名文件可能无法覆盖。第二条在 `dist/PC` 生成 x64 安装程序、便携 ZIP 和教程。安装程序目前未做 Authenticode 签名。不要把个人安装目录压缩后分发。运行和导入同事配置见 [PC 教程](PC.md)。

默认跳过需要本机切片器与特定 3MF 的三项测试。若要运行，先按 `desktop/src/three_mf` 内对应测试说明准备可信样本，设置 `PRINTDOCK_TEST_3MF`、`PRINTDOCK_TEST_U1_3MF`、`PRINTDOCK_TEST_KX_3MF` 和相应的切片器位置。在上面构建所用的 PowerShell 中执行以下命令。集成测试只生成切片，不向设备派单。

```powershell
cargo test --release --locked --manifest-path desktop/Cargo.toml -- --include-ignored --test-threads=2
cargo clippy --release --locked --manifest-path desktop/Cargo.toml --all-targets -- -D warnings
```

## Android 客户端

安装 JDK 17 或 21，设置 `JAVA_HOME` 和 `ANDROID_HOME`。在 SDK Manager 中安装 Android SDK Platform 36 和 Build Tools 36.0.0。源码包含 Gradle 9.1.0 Wrapper，首次构建允许下载 Gradle 与插件。详见 [Android 教程](Android.md)。

```powershell
.\android\build.ps1
.\android\gradlew.bat -p android lintRelease
```

构建脚本生成 `dist/PrintDock-Android-2.0.0.apk`，随后验证签名和对齐。第一次构建会在 `.local/android-signing` 创建本机签名身份，密码由当前 Windows 用户保护。升级用户的应用必须使用相同的签名身份并提高后续版本的 versionCode。妥善保管签名资料和可恢复的备份，不要提交到仓库。

## 服务器与发布目录

部署脚本无需编译。[服务器教程](../deploy/README.md) 包含 VPS 和电脑两端的步骤。仅仅生成发布包不会在任何机器上启动安装。

```powershell
.\packaging\Release.ps1
```

脚本只从 `packaging/source-files.txt` 读取项目源文件清单，另外复制明确命名的已构建安装包。再次构建时传入 `-Destination .\dist\新目录名`，已有输出不会被覆盖。新增源文件后先核对并更新清单。以下文件出现在 `dist/PrintDock-Release`。

| 路径 | 给谁使用 |
|---|---|
| `PC/` | Windows 用户任选安装程序或便携 ZIP，随附 PC 教程 |
| `Server/` | VPS 管理员使用部署 ZIP 和 README |
| `Android/` | 手机用户使用已签名 APK 和安卓教程 |
| `GitHub-Source/` | 只含源码、构建脚本、文档与第三方资料的仓库候选目录 |
| `PrintDock-Source-0.4.1.zip` | 源码归档，可在另一目录解压后重新构建 |
| `SHA256SUMS.txt` | 安装程序、便携包、服务器包、APK 和源码 ZIP 的 SHA-256 |

完整发布包内的清单使用子目录路径。GitHub Release 单独提供的校验清单使用附件文件名，请与附件放在同一目录。只下载单个附件时，执行 `Get-FileHash -Algorithm SHA256 -LiteralPath .\文件名`，与清单中该文件的值核对。下载清单内的所有文件后，可在对应目录执行以下代码。

```powershell
Get-Content .\SHA256SUMS.txt | ForEach-Object {
    $expected, $file = $_ -split '  ', 2
    if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expected) {
        throw "文件校验失败 $file"
    }
    "通过 $file"
}
```

## 发布到 GitHub

1. 只从 `GitHub-Source` 中选择要同步到仓库的文件，保留现有提交历史。先人工检查文件清单、内嵌图片、所有示例和第三方资料。目录中的 `.gitignore` 只提供辅助保护。不要向仓库添加 `.local`、个人工作目录、历史文件、安装后的程序目录、设备配置、签名资料、SSH 密钥、公网地址或个人二维码。
2. 保留 [项目许可证](../LICENSE)、[第三方说明](../NOTICE.md)、[OrcaSlicer KX 配置来源和修改](../desktop/resources/kx/README.md)、对应的 AGPL 许可和完整配置源码。
3. 发布时把 PC 安装包及 ZIP、服务器 ZIP、Android APK、源码 ZIP 和校验清单分别作为 Release 附件。说明 PC 和 Android 对应版本、首次配置和升级步骤，并列出未验证的固件和环境限制。不要附加同事使用的私人迁移文件。
4. 发布前在空目录解压源码编译，确认教程链接可用。发布后再核对公开下载内容与本地哈希。上述脚本不执行 git 初始化、提交、上传或服务器部署。
