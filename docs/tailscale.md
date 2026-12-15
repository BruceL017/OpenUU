# OpenUU · Tailscale for macOS, Windows x64, Android and iOS

## 简体中文

### 手机端设置

1. 在 Android 或 iOS 上打开 Tailscale 官方应用，登录并连接到被控端所在的网络。启用 MagicDNS，允许 OpenUU 使用该 VPN。电脑可使用系统客户端或 OpenUU 独立插件。被控端需运行 OpenUU，网络策略需放行对应的 UDP 端口，默认是 39481。
2. 在 OpenUU 设置中打开「使用系统 Tailscale」。此选项默认关闭，手机无需另装插件。输入 9 位设备码和 OpenUU 访问密码。自动模式保留局域网和 Iroh。勾选「新建远控连接仅用 Tailscale」后，必要时仍通过寻址服务核对身份，远控、音视频仅走 Tailscale，匹配失败就停止。现有会话和被控端监听不受影响。
3. 手机通过 Tailscale 本地 DNS 服务查询插件节点名和系统主机名。若系统主机名与 Tailscale 中的设备名不同，可输入完整 MagicDNS 名称或 Tailscale IPv4 地址。手填 IPv4 时也会反查节点名，需能访问本机的 Tailscale DNS 服务。设备码连接会核对 OpenUU 证书指纹。
4. 手机会话显示「Tailscale」及延迟。系统 VPN 未提供直连或 DERP 中继信息。切换网络或重新连接 VPN 后，请重新发起连接。

### 桌面端设置

Tailscale 默认关闭。切换到本地开发构建前，请先退出已安装的版本。两个版本使用相同的应用标识和 OpenUU 配置，macOS 可能要求重新授予录屏或辅助功能权限。

| 使用场景 | 设置 → Tailscale | 身份 |
| --- | --- | --- |
| 继续使用原有路径 | 关闭 | 不启动插件，不读取 Tailscale 设备列表 |
| 已安装 Tailscale | 系统客户端 | 使用本机已登录的节点，不重复注册 |
| 未安装 Tailscale | 下载并安装（或从文件安装对应版本和架构的插件） → 独立插件 → 登录 Tailscale | 在官方页面授权一个新节点 |

两端可各自选择不同方式。首次使用插件时，需要登录并按照所在网络的要求批准节点。无需手填授权密钥、部署 Headscale 或创建系统网卡。macOS 插件目录为 `~/Library/Application Support/OpenUU/Plugins/Tailscale`。关闭插件会停止进程。卸载只移除可执行文件，保留节点状态。需要撤销授权时请先退出插件账号，并在官方管理页核实。

1. 在被控端启用 OpenUU 被控服务，确保网络策略允许访问 UDP 39481 或实际配置的端口。
2. 控制端可直接输入 9 位 OpenUU 设备码，也可在设置里（Mac 也可在首页 Tailscale 菜单）选择设备，或输入私网 IPv4、设备名或完整 MagicDNS 名称。可见的节点未必开启了 OpenUU。首次连接仍需访问密码。
3. 连接成功后，本机会把 Tailscale 的稳定节点 ID 与当前会话的 OpenUU 设备 ID 关联。已关联设备或可匹配插件节点名的完整票据可以参与常规多路径连接，远端证书指纹必须匹配。手动输入私网地址会直接使用该路径。撤销设备信任会清除本地关联。
4. 仅用 Tailscale 时，9 位码优先使用本地信任记录。必要时用现有寻址服务核对设备身份，首次查号需提供访问密码，服务收到设备码和密码校验值。按已关联节点、插件公钥前缀、系统主机名的顺序匹配本机可见节点。身份冲突或同一优先级有多个匹配时停止连接。查号返回的公网和中继地址不会用于连接。发送访问密码前先校验主机证书指纹。此开关不关闭被控端原有的局域网和 Iroh 服务，也不限制应用其他联网功能。独立链路诊断需先建立会话。
5. 本次支持私网 IPv4。设备列表按会话显示「Tailscale 直连」「Tailscale 中继」「Iroh 直连」或「OpenUU 中继」。等待 Tailscale 节点报告路径时显示「Tailscale 确认中」，此时沿用中继码率。系统客户端在 Windows 每 4 秒、macOS 每 6 秒刷新一次，插件每 2 秒刷新一次。状态和网络策略可能变化，在线不代表一定能连接。

### Windows x64

系统客户端模式读取 `%ProgramFiles%\Tailscale\tailscale.exe status --json`，请先在系统 Tailscale 中登录。独立插件保存在 `%LOCALAPPDATA%\OpenUU\Plugins\Tailscale`，由当前用户的 OpenUU 进程管理，通过限制为当前用户的本地命名管道传输数据。插件随桌面程序退出。Windows 服务接管被控时，插件仅用于发起连接，无人值守被控请使用系统 Tailscale。系统客户端与插件可在两端混用。

开发分支请从同一次 Windows 构建中取出插件文件并在设置里选择「从文件安装」。正式分发时客户端按版本依次尝试 R2、Cloudflare CDN 和 GitHub。安装及启动时均核对内置 SHA-256。卸载插件保留节点数据，如需移除授权，请先退出插件账号。

## English

### Mobile setup

1. On Android or iOS, sign in to the official Tailscale app and connect to the host’s tailnet. Enable MagicDNS and allow OpenUU to use the VPN. The computer can use the system client or the standalone plugin. Start the OpenUU host and allow its UDP port, 39481 by default.
2. Turn on **Use system Tailscale** in OpenUU settings. It defaults to off and needs no mobile plugin. Enter the 9-digit code and the OpenUU password. Automatic mode keeps LAN and Iroh available. **Tailscale only for new connections** may still use the coordinator to verify identity. It keeps control, audio and video on Tailscale and stops if matching fails. Existing sessions and host listeners are unchanged.
3. OpenUU queries the local Tailscale DNS service for the plugin node and the system hostname. If the Tailscale machine name differs from the hostname, enter the full MagicDNS name or Tailscale IPv4 address. A manually entered IPv4 address also requires reverse lookup through the Tailscale DNS service. Code-based connections verify the OpenUU certificate fingerprint.
4. The mobile session badge shows Tailscale and latency. The system VPN does not report whether this session is direct or relayed through DERP to OpenUU. Reconnect after switching networks or restarting the VPN.

### Desktop setup

Quit the regular app before opening the local build. Both use the same bundle identifier and OpenUU configuration. Local signing may require renewed screen recording and accessibility permissions.

- **Off** keeps normal networking and does not start a helper or enumerate Tailscale peers.
- **System client** reads the signed-in client’s status using the Tailscale CLI in Program Files on Windows or the app bundle or standard Homebrew paths on macOS. This uses the existing OS route and node. Tailscale and OpenUU can use different providers at either end.
- **Plugin** uses a standalone [tsnet](https://tailscale.com/docs/features/tsnet) process and a separate node. In Settings → Tailscale choose **Download and install** or **Install from file** with the matching helper. Enable Plugin, then sign in via the official site. Approve the node if required. No self-hosted controller, system tunnel or manual auth key is needed.

Enter the 9-digit OpenUU code, select a peer in Settings (also available on the Mac home screen), or enter its tailnet IPv4 address, machine name or [MagicDNS](https://tailscale.com/docs/features/magicdns) name. Enable OpenUU hosting on the remote device, permit its UDP port (default 39481) and use the normal OpenUU password. Visible nodes may not run OpenUU. After a successful session, the local binding uses the stable Tailscale node ID and that session’s OpenUU device ID. Revoke trust to clear the binding. For complete tickets, a matching binding or derived plugin hostname can add a certificate-pinned route to the normal connection race.

**Tailscale only** checks local trust first for 9-digit codes. When needed, the configured coordinator looks up the host identity using the code and a password proof on first use. The app matches visible peers by saved binding, plugin public-key prefix, then system hostname. Conflicting identities or multiple matches at the same priority stop the connection. The client checks the host certificate fingerprint before sending the password and never dials public or relay addresses from the lookup response. It does not disable LAN or Iroh hosting, or other application traffic. Use live diagnostics after connecting. The plugin supports tailnet IPv4. Peer path observations refresh every two seconds for the plugin and every four seconds (Windows) or six seconds (macOS) for the system client. The device list distinguishes Tailscale Direct, Tailscale Relay, Iroh Direct and OpenUU Relay. Unconfirmed Tailscale paths show “Tailscale · Checking” and use the relay profile. Sign out before uninstalling to revoke the plugin node. Uninstalling removes the executable and retains local node state under `~/Library/Application Support/OpenUU/Plugins/Tailscale`.

### Windows x64

Sign in through the system Tailscale app before using its CLI. The standalone plugin runs as the current user, communicates over a local named pipe restricted to that account and keeps its state in `%LOCALAPPDATA%\OpenUU\Plugins\Tailscale`. It exits with the desktop app. If the Windows service manages hosting, use the system Tailscale client for incoming sessions. The desktop plugin can still initiate connections. Each end can choose its own provider.

## Build and verification / 构建与验证

### Windows x64

```powershell
.\scripts\build-windows.ps1
.\scripts\test-tailscale-plugin.ps1
```

For a development build, choose **Install from file** with the matching Windows helper. Published builds try R2, Cloudflare CDN and GitHub. The app checks its embedded SHA-256 during installation and startup. Ship the matching plugin and notices alongside the Windows installer and ZIP. The tests use two helpers, local coordination and disposable network state.

Windows 测试覆盖插件安装校验、系统状态解析、命名管道及本地双节点会话。分发时从同一次构建取出 Windows 安装程序、便携包、插件和许可声明。

### macOS

```bash
./scripts/build-tailscale-plugin.sh
OPENUU_ENABLE_TS_PLUGIN=1 MACOS_ARCH=arm64 ./scripts/build-macos.sh
./scripts/test-tailscale-provider.sh
./scripts/test-session-link.sh
./scripts/test-tailscale-plugin.sh
```

The helper and its SHA-256 manifest are built separately under `build/plugins/`. The app contains only the manifest. The local build uses file installation. To enable downloading in a distribution build, set `OPENUU_TS_PLUGIN_URL` to the exact HTTPS asset URL when building the helper. Use the final signed binary unchanged. Generate each architecture’s manifest before packaging that architecture. The app checks the digest on installation and launch. Do not publish the local ad-hoc build.

本地构建使用文件安装。分发构建可在编译插件时设置 `OPENUU_TS_PLUGIN_URL` 指向对应架构的 HTTPS 下载地址。主程序只携带清单，在安装和启动时核验摘要。签名后的文件必须与清单匹配。本次没有发布网络下载资源。

The Swift tests use a CLI fixture and temporary preferences. Add `--login-url` to the provider test for a live request to the official login service. It never opens the URL. Integration tests run two real helpers and the OpenUU coordinator locally with disposable Tailscale control, DERP and STUN. They check registration, wrong-password rejection, first contact by a 9-digit code, offline matching from local trust, strict-mode rejection, events and video. The earlier [NAT lab](../tools/nat-lab/README.md) uses a separate static experiment and does not measure this plugin against the official service.

Swift 测试模拟系统客户端，用临时偏好设置验证安装和切换。向 `test-tailscale-provider.sh` 加入 `--login-url` 可实际请求官网登录链接，脚本不会打开链接。集成测试在本机运行两个真实插件进程和 OpenUU 寻址服务，使用临时的 Tailscale 控制面、DERP 和 STUN，覆盖注册、错误密码拒绝、9 位码首次连接、离线匹配已信任设备、严格模式拒绝、控制事件和视频。早期自建服务实验独立保留，不参与本次应用构建。
