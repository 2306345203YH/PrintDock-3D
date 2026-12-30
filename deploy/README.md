# PrintDock 服务器部署教程

适用于专用 Ubuntu 24.04 VPS、公网 IPv4 和有管理员权限的 Windows 电脑。服务器只运行 HTTPS 网关、认证、证书续期和受限 SSH 隧道。设备连接、模型、切片、盘面识别、数据库都在 Windows PC 上。只用 PC 局域网功能时无需本教程。

```text
Android / 浏览器
    │ HTTPS 443 + operator
    ▼
VPS  Nginx → 127.0.0.1:18766
    │ Windows 主动建立的 SSH 反向隧道
    ▼
Windows 127.0.0.1:8766 → PrintDock → 局域网打印机
```

## 1　检查前提

- VPS 上使用固定公网 IPv4。云防火墙需要允许 80/TCP 验证证书、443/TCP 访问网关，SSH 22/TCP 建议仅放行管理员和运行 PrintDock 的电脑所在出口。18766 只监听服务器回环地址。不要把 PC 的 8765、8766、打印机端口或相机直接暴露到公网。
- 脚本适合干净的服务器。已有 HTTPS 网站、反向代理、同名账号或 PrintDock 配置时不要直接运行。请先备份服务器快照，确认能用服务商控制台登录。脚本不会自动清理已有站点。
- Windows 已安装 PrintDock PC 0.4.1、PowerShell 7.3 或更新版本，以及 Windows OpenSSH 客户端。使用本机的私钥登录自己 VPS 的 root 账号。部署用的管理员密钥不进入 PrintDock 的日常运行配置。
- 文中的 `192.0.2.10` 是文档保留地址。实际操作请改成你自己的公网 IPv4。每个命令段标明在哪一端执行。

## 2　上传服务器文件

下载服务器发布包并在 Windows 解压。打开 PowerShell 7，进入包含 `Connect-PrintDock.ps1` 和 `nginx` 文件夹的目录。先从服务商控制台核实主机公钥指纹。把下面的密钥路径改为自己的实际路径。

```powershell
$ip = '192.0.2.10'
$admin = "$env:USERPROFILE\.ssh\vps-admin"
ssh -i $admin -o IdentitiesOnly=yes "root@$ip" "mkdir -p /opt/printdock/deploy"
scp -i $admin -o IdentitiesOnly=yes -r .\nginx "root@${ip}:/opt/printdock/deploy/"
```

只上传 nginx 目录。使用源代码仓库时先进入 deploy 子目录。不要复制电脑安装目录、私钥、.local 或同事的设备配置。

## 3　安装网关依赖和 IP 证书

在 VPS 的 root 终端运行，填入同一个 IP。

```bash
ip=192.0.2.10
apt-get update
apt-get install -y nginx openssh-server python3-venv apache2-utils openssl iproute2
systemctl enable --now nginx ssh
cd /opt/printdock/deploy/nginx
bash prepare.sh "$ip"
```

脚本会检查端口，建立 ACME 验证目录，安装独立 Certbot 环境，申请短期 IP 证书。请阅读证书服务协议并按提示自行决定是否同意。它还安装每六小时检查一次的自动续期定时器。看到 `ssh-ed25519 AAAA...` 后，请从可信的服务商控制台再次核对以下命令的输出。

```bash
cat /etc/ssh/ssh_host_ed25519_key.pub
ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
systemctl list-timers printdock-renew.timer
```

将公钥整行复制给第 4 步。这里需要服务器主机公钥，不能填写管理员登录公钥或任何私钥。IP 证书使用 Certbot 5.4+ 的 webroot 验证，证书有效期约 6 天，请保持 80 端口验证路径可达。参考 [Let's Encrypt IP 证书说明](https://letsencrypt.org/2026/03/11/shorter-certs-certbot) 和 [Certbot 官方安装指南](https://certbot.eff.org/instructions?os=pip&tab=standard&ws=nginx)。

## 4　在 Windows 电脑建立连接

使用未来运行 PrintDock 的 Windows 账户。从托盘退出 PrintDock。回到第 2 步的 PowerShell 7 窗口。将 `$hostKey` 换成第 3 步从可信控制台取得的完整公钥，如使用便携版，将 `-InstallDir` 指向包含 PrintDock.exe 的文件夹。

```powershell
$hostKey = 'ssh-ed25519 把这一行替换成真实服务器主机公钥'
.\Connect-PrintDock.ps1 -ServerIP $ip -HostPublicKey $hostKey -AdminKey $admin
```

脚本创建专用 SSH 密钥、随机网页登录密码与独立代理密钥，使用 Windows DPAPI 保护本机配置。通过已核对的 SSH 连接将隧道公钥与安装数据送给 VPS。服务器用 htpasswd 生成密码散列，建立受限的 printdock 账号，核对 SSH 和 Nginx 配置后重载。配置成功才将 pending.json 改为 config.json。

只准备本地文件时添加 `-PrepareOnly`。该模式不会连接 VPS，也不会启用远程监听。之后去掉它，使用相同 IP 与主机公钥继续。若 SSH 中断后服务器已创建站点，先检查服务器结果再恢复，不要生成另一套身份。已有 config.json 时脚本会拒绝覆盖。

## 5　启动与验收

1. 在同一 Windows 账户重新运行 PrintDock.exe。若希望通过自己的站点下载 APK，请把单独发布的 `PrintDock-Android-2.0.0.apk` 复制到安装目录的 `dist` 子目录，缺少时仅安装包路由返回 404。
2. 电脑本机访问 `http://127.0.0.1:8765/api/health`，应返回 `ok=true`。在手机上访问 `https://你的公网IP/api/health`，未登录时应要求认证。
3. 在电脑右下角托盘菜单选「查看网页登录信息」，用 `operator` 和显示的密码登录。手机上打开 App 输入地址和密码。正常情况下可见和电脑一致的在线机器。
4. 日常打印不需要额外配对。若要管理设备和账号，在电脑端盾牌菜单生成配对码，在手机「我的」中输入。3 分钟有效，最多 5 次尝试。管理权最多 8 小时，重启或撤销失效。VPS 会解密 HTTPS，能接触经过它的模型与登录信息，请使用可信服务器。

## 故障与维护

| 现象 | 核对步骤 |
|---|---|
| 401 | 用托盘菜单确认用户名、密码。不要填写打印机 LAN 访问码。 |
| 403 | 检查 Host、代理密钥、写请求来源或手机管理配对，保留所有来源与凭据校验。 |
| 502 | 检查电脑是否开机、托盘程序是否运行，以及 `.local/remote/tunnel.log`。 |
| 证书报错 | 检查设备时间、证书 IP 和续期日志，切勿关闭证书验证。 |
| 手机没有账号管理 | 确认已配对，并使用 PC 0.4.1 或更新版本。 |
| 设备迁移 | 只可从电脑本机执行，与服务器部署相互独立。 |

在 VPS 上检查实际监听、配置和证书。

```bash
nginx -t
sshd -t
ss -lnt 'sport = :18766'
journalctl -u printdock-renew.service -n 30
openssl x509 -in /etc/letsencrypt-printdock/live/printdock/fullchain.pem -noout -dates
/opt/printdock/certbot/bin/certbot renew --dry-run --config-dir /etc/letsencrypt-printdock --work-dir /opt/printdock/acme-work --logs-dir /opt/printdock/acme-logs
```

要临时停止外部访问，退出电脑端 PrintDock。要长期停用，退出后把整个 `.local/remote` 移到同一受保护账户的备份位置，再启动。保留已安装站点使用的专用密钥和备份，不要将任何运行配置、访问密钥或私人地址提交到代码仓库。
