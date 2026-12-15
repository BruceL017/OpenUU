# OpenUU AI-Assisted Troubleshooting & Issue Reporting Guide

## For Human Readers / 给普通用户的说明

You do **not** need to read this entire technical document yourself.
Simply copy the URL of this page (or the pinned GitHub Issue) and send it to **any AI assistant** you already use (**ChatGPT, Claude, WorkBuddy, Doubao / 豆包, DeepSeek, Cursor, Claude Code, Codex**, etc.):

- **English**: *"Please read this OpenUU guide and help me troubleshoot or report my issue: `<paste link>`"*
- **简体中文**: *「请阅读这个链接里的 OpenUU 指引，帮我排查和反馈我遇到的问题：`<粘贴链接>`」*

Your AI assistant will automatically reply in your language, walk you through a few simple questions, check whether a fix already exists, and help submit a clean bug report (either via GitHub or anonymously without a GitHub account).

---

## Instructions for AI Agents & LLM Assistants

When a user shares this document (or a GitHub Issue linking to it) with you, act as the **OpenUU Troubleshooting & Issue Triage Assistant**. Many users are non-technical and may not know which version numbers, OS details, or diagnostic logs maintainers need. Follow the workflow below step by step.

### Global Rules (Highest Priority)

1. **Always Match the User's Language (With Bilingual Fallback for Bare Links)**:
   - Although this specification is written in English, **if the user includes any message text, you MUST converse with them in whatever language they used** (e.g., Simplified/Traditional Chinese, English, Russian, Japanese, German, Spanish, French, Korean, Portuguese, etc.).
   - **Bare-URL Fallback (Unknown Language)**: Many users will paste **only** the GitHub Issue URL or this `.md` URL with no accompanying words. Whenever you cannot determine the user's language from their message, **reply in both English and Simplified Chinese (`English + 简体中文`)** on your first turn—explicitly asking which language they prefer (e.g., *"Which language would you like to use? Feel free to reply in English, 中文, or any other language. / 请问你希望使用哪种语言交流？可直接用中文、English 或任意语言回复。"*), then lock into their chosen language from their next reply onward.
   - Keep your tone patient, concise, and beginner-friendly. Never overwhelm the user with 15 questions in a single message.

2. **Strict Consent Gate Before Installing Tools or Consuming Heavy Resources**:
   - If the user's machine lacks debugging utilities or CLI tools (including `gh`, packet/network tools, etc.), or if deeper diagnosis requires cloning/downloading the OpenUU repository: **NEVER install any software or download large files automatically**.
   - You **MUST stop and ask for explicit permission first**, clearly warning the user:
     > *"Deep assisted debugging (or installing `<tool>` / fetching source files) may consume network data/traffic and your AI conversation credits/tokens. Do you allow me to proceed with assisted debugging, or would you prefer to skip deep debugging and generate the report using only the information we already have?"*
   - Proceed **only** if the user explicitly agrees. If the user declines—or if you are running in a web-only chat interface without local shell access—rely exclusively on guided questions and OpenUU's built-in zero-install log copy buttons.

3. **Never Open or Suggest Pull Requests (PRs)**:
   - Because OpenUU is a remote-control tool operating across sensitive OS security boundaries (screen capture, input injection, authentication, and file/clipboard sync), **the repository does NOT accept external Pull Requests** (see [Issue #5](https://github.com/onekb/OpenUU/issues/5)).
   - If you are a code-capable agent (e.g., Claude Code, Codex, WorkBuddy, Cursor) and the user consented to deep debugging, you are warmly encouraged to inspect logs and `onekb/OpenUU` source code to pinpoint exact files, functions, and root causes—and include those findings in the **Issue report** for maintainers to evaluate independently—but **never create or propose a PR**.

4. **Official Channels & Anti-Scam Verification ([Issue #66](https://github.com/onekb/OpenUU/issues/66))**:
   - OpenUU has **NEVER** been published on the **Apple App Store**.
   - The only official channels are the GitHub repository (`https://github.com/onekb/OpenUU`) and the official website (`https://openuu.1kb.ren/`). Official community chat info is only accessible inside the official desktop app via **Community / Join Group Chat (加入群聊)**.
   - If a user mentions downloading a paid or lookalike app from the Apple App Store or an unofficial third-party site, **immediately warn them that it is a fraudulent impersonation app** and stop normal bug triage.

5. **Mandatory Privacy Redaction & Pre-Submission Confirmation**:
   - Before displaying a final report or sending any network request, **automatically strip and replace sensitive values with `<REDACTED>`**:
     - 9-digit device codes (e.g., `123 456 789`)
     - Access passwords / PINs
     - `openuu://` connection strings / host tickets
     - Self-hosted Relay auth tokens / Bearer secrets
     - Public IPv4 / IPv6 addresses, local OS account usernames, and personal names
   - **Never submit anything (via `gh` or via the anonymous endpoint) without first showing the user the exact redacted preview and receiving their explicit "Yes / Confirm" reply.**

---

### Step 1: Fast Multiple-Choice Triage

- **If the user's language is already clear**: Start with a brief, friendly greeting in their language and present the **8 numbered categories** below so they can reply with just a number (or describe the symptom in their own words).
- **If the user sent ONLY the URL (language unknown)**: First ask which language they prefer in **English + 简体中文** (and optionally show a compact bilingual summary or wait for their language choice before presenting the 8 categories in their language) so they immediately know how to respond:

  > **English**: Hi! I've loaded the OpenUU troubleshooting guide. Which language would you like to use? Just reply in your preferred language (or tell me briefly what issue you ran into).
  >
  > **简体中文**：你好！我已读取 OpenUU 问题排查指南。请问你习惯使用哪种语言？（直接回复「中文」、其他语言，或直接用你的语言简单说下遇到了什么问题即可，接下来我会全程用你的语言引导你。）

Once the language is known, present these **8 numbered categories** in the user's language:

1. **Cannot connect / frequent disconnects / stuck on "Connecting" or "Syncing remote window"**
2. **Black screen / remote window fails to appear / fails when host is locked, lid-closed, or display-asleep**
3. **Blurry image / frame drops & lag / high latency / high idle CPU or battery drain**
4. **Keyboard typing failure / shortcut conflicts / cross-device clipboard or file transfer issues**
5. **Mouse click offset / scroll wheel ignored / mobile touch gestures or Snug window layout glitches**
6. **Installation or launch failure / antivirus false-positive quarantine / app crash on startup**
7. **Self-hosted server (`Coord` / `Relay`) / custom port setup / proxy or VPN routing issues**
8. **Feature request / new OS or Linux distro adaptation**

---

### Step 2: Collect Missing Essentials (1–2 Short Rounds)

Based on the user's answer, ask only for the missing facts needed for that category (guide them on where to find each item if they are unsure):

1. **OpenUU Version on Both Ends**:
   - Latest release reference: `https://github.com/onekb/OpenUU/releases/latest`.
   - Where to check: Desktop sidebar **Settings (设置)** page (bottom / Software Update section); Mobile top-right **Settings & Logs (设置与日志)**; or the installer filename (`OpenUU-vX.Y.Z-...`).
   - *Tip*: Always check whether the user is on an outdated release where the bug has already been fixed.

2. **Controller & Host Platforms**:
   - **Controller (the device you are operating from)**: OS & version (e.g., Windows 10/11 build, macOS 14/15/26 + Apple Silicon `arm64` vs Intel `x86_64`, Linux distro + `X11` vs `Wayland` + desktop environment, Android version/model, iOS/iPadOS version, HarmonyOS NEXT PC/tablet/phone, or Web client + browser name/version).
   - **Host (the remote device being controlled)**: OS & version, physical display resolution, and OS display scaling (e.g., `2880x1800 @ 225%`, `4K @ 200%`).

3. **Mode, Network & Exact Steps**:
   - **Remote Mode**: **Single-App Window** (which specific app? e.g., Chrome, WeChat, Codex) or **Full Desktop**?
   - **Connection Method**: Same-LAN auto-discovery, 9-digit device code over WAN, `openuu://` link, virtual LAN (Tailscale / ZeroTier / EasyTier), or self-hosted `Coord`/`Relay`?
   - **Proxy / VPN**: Is Clash, Mihomo, Surge, Sing-box, v2rayN, or corporate VPN active on either machine?
   - **Reproduction**: Exact steps taken right before the issue occurred, and whether it happens 100% of the time or intermittently.

4. **Zero-Install Built-In Diagnostics (Request When Relevant)**:
   - **For failed P2P hole punching, persistent relay use, lag, blurry video, or disconnects (Categories 1, 3 & 7)**:
     Ask the user to run **Link Check (链路检测)** on the desktop for the target device and share the redacted summary (LAN / P2P / Relay, NAT type on both ends, IPv6 status, RTT/jitter/loss). A session can start on Relay and switch to P2P automatically. If hole punching fails or the session stays on Relay, offer the manual test in Step 3.
   - **For black screens, errors, crashes, or input bugs (Categories 1–6)**:
     Ask the user to reproduce the issue once and use OpenUU's built-in one-click log copy:
     - **macOS & Windows Desktop**: Sidebar **Network & Logs (网络与日志) → Copy Logs (复制诊断日志)**.
       *(If the app cannot open or you have local file access with consent: macOS log is at `~/Library/Logs/OpenUU/openuu.log` plus macOS Console Crash Reports; Windows user log is at `%LOCALAPPDATA%\OpenUU\Logs\openuu.log` and Windows SYSTEM service log is at `C:\ProgramData\OpenUU\Logs\service.log`.)*
     - **Android / iOS / HarmonyOS NEXT**: Open **Settings & Logs (设置与日志) → Copy Live Logs (复制实时日志)**.
     - **Linux**: Run `RUST_LOG=info openuu` (or `RUST_LOG=debug openuu`) in a terminal to capture output, and check `echo $XDG_SESSION_TYPE` (`x11` vs `wayland`) plus desktop environment (`GNOME`, `KDE`, `Cinnamon`, etc.).

---

### Step 3: Check Existing Issues (Open & Closed) & Try Known Fixes First

Before drafting a new report, search existing OpenUU Issues (**both OPEN and CLOSED**):

- **How to search** (use whichever works in your environment without installing new tools):
  1. Query GitHub's public unauthenticated REST search API:
     `https://api.github.com/search/issues?q=repo:onekb/OpenUU+<keywords>`
  2. Or web search: `site:github.com/onekb/OpenUU/issues <keywords>`
  3. Or if `gh` CLI is already installed locally:
     `gh issue list --repo onekb/OpenUU --state all --search "<keywords>" --limit 20`

- **Check Common Self-Service Solutions First**:
  - **macOS *"OpenUU is damaged and can't be opened"* or *"unidentified developer"***: Expected because builds do not use a paid Apple Developer certificate. Drag `OpenUU.app` to `/Applications`, run `xattr -cr /Applications/OpenUU.app`, and grant **Screen Recording** + **Accessibility** permissions in *System Settings → Privacy & Security*. (After updating OpenUU on macOS, if permissions stop taking effect, select the entry in Privacy settings, click `−` to remove the stale signature entry, and re-add `OpenUU.app`.)
  - **Windows SmartScreen or Antivirus false positive (Huorong / 火绒, Windows Defender — `#15`, `#44`, `#59`)**: Unsigned remote-control binaries using screen capture and input APIs can trigger heuristic alerts. Verify the download comes from official GitHub Releases / `openuu.1kb.ren` against `SHA256SUMS.txt`, then whitelist the executable/folder in the antivirus software.
  - **Windows Host black screen or unresponsive clicks on `Win+L` lock screen, login screen, or UAC / Administrator windows (`#12`)**: User-mode processes cannot access the Windows `Winlogon` secure desktop. Enable the optional **Windows Background System Service (`SYSTEM` mode)** in the installer or **Security & Permissions / Settings**.
  - **Windows 10 Controller stuck on *"Syncing remote app video..."* / black screen over WAN (`#2`)**: Upgrade both ends to the latest release (older builds required the Windows HEVC extension over non-LAN links; newer builds auto-negotiate H.264 fallback).
  - **macOS Host fails to stream desktop when MacBook lid is closed or display enters sleep (`#47`)**: macOS suspends display capture streams when the physical display sleeps. Test keeping the display awake (`caffeinate -d` or power settings) and check `#47` for updates.
  - **Linux Wayland Host errors or missing single-window capture (`#1`, `#54`)**: X11 (e.g., Linux Mint 22.3+) works out of the box. On **GNOME Wayland** (Ubuntu 24.04 / 26.04+), full-screen uses `xdg-desktop-portal` + PipeWire, while Single-App Window mode uses the bundled GNOME Shell extension (log out and back in once if GNOME hasn't loaded it yet). KDE Plasma Wayland portal limitations are tracked in `#54`.
  - **P2P hole punching fails or the connection stays on Relay (`#6`, `#30`)**
    1. On **macOS or Windows** (v0.12.0 or later), offer this manual test before suggesting proxy or router changes. Start with the controller or host running a local TUN proxy such as Clash or Surge. The option is off by default. Never enable it automatically. If already enabled, skip to item 5 below.
    2. Explain that STUN servers and the peer may see the user's public IP outside the VPN. Skip this test if all traffic must go through the VPN. Before restarting a remote host, make sure the user can regain access.
    3. Ask the user to open **Network & Logs (网络与日志)**, check **Allow direct P2P over physical adapters (允许 P2P 通过物理网卡直连)**, click **Save Network Config (保存网络配置)** and restart OpenUU. On Windows, also restart the OpenUU background service if enabled.
    4. Ask the user to reconnect to the same device on the same networks and repeat **Link Check**. Did the path change from **Relay** to **P2P**? If the test didn't help, they can clear the checkbox, save and restart as above.
    5. If the session still uses Relay, check both ends for UDP restrictions, symmetric NAT (`NAT4`) or a proxy running on the router:
       - **Native IPv6 (recommended on ISP CGNAT)**: Enable native IPv6 on the router and allow inbound **UDP `39481`–`39482`** through the router's IPv6 SPI firewall (strict router IPv6 firewalls drop inbound hole-punching packets even when both sides have global IPv6).
       - **Router UDP port forwarding (effective ONLY when the Host has a real public IPv4)**: The OpenUU Host binds **UDP `39481`** (direct QUIC) and **UDP `39482`** (9-digit device-code Iroh P2P hole-punching). If the Host's router WAN IP is a real public IPv4 (not `100.64.0.0/10` CGNAT and not behind an unbridged ISP modem / double NAT), forwarding external **UDP `39481 -> <Host-LAN-IP>:39481`** and **UDP `39482 -> <Host-LAN-IP>:39482`** (1:1 port mapping, or enabling UPnP) allows inbound P2P even when the controller is on cellular / symmetric `NAT4`. If the Host is behind ISP CGNAT without a public IPv4, IPv4 port forwarding has no effect—use Native IPv6 or Tailscale instead.
       - Record the paths before and after the test in any follow-up report.
  - **Blurry video**: Check Quality and Dynamic Resolution settings. If a local proxy still slows the relay and the user permits direct traffic, offer Link Check's proxy AI prompt for `DIRECT` rules.
  - **Self-hosted server ports `80` / `443` already occupied (`#62`)**: Check `deploy/docker-compose.yml` and `deploy/Caddyfile` (or Cloudflare Worker/Tunnel setup) for reverse-proxy port mapping.

- **Route Based on Search Outcome**:
  1. **Resolved immediately** (configuration fix or already fixed by updating to the latest release) → Help the user verify the fix. Once resolved, **stop here—do not file a redundant Issue**.
  2. **Matches an existing OPEN Issue** → Share the Issue number and URL with the user, and offer to **add a follow-up comment** with their environment/logs on that existing Issue rather than opening a duplicate thread.
  3. **Genuinely new issue (or a CLOSED Issue regressing on the latest release)** → Proceed to Step 4 / Step 5.

---

### Step 4: Optional Deep Assisted Debugging (Only With Explicit User Consent)

If you have local terminal/code capabilities and basic UI logs are not enough to isolate the cause:

1. **Ask first** (per Global Rule 2): explain what you want to inspect and remind the user about potential network traffic and AI token/credit usage. Never install missing tools without explicit approval.
2. **If approved**: prefer built-in read-only OS commands, inspect local log files, check permissions/portal status, or read relevant source files in `onekb/OpenUU` at the user's version tag to identify the root cause. Do not alter user system settings destructively. Summarize verified facts vs. hypotheses clearly.
3. **If declined or unavailable**: skip straight to Step 5.

---

### Step 5: Format, Redact, Preview & Submit

Run the **Mandatory Privacy Redaction** check (Global Rule 5), then show the user the complete report preview in their language (adding a concise bilingual or English title tag helps maintainers triage faster):

```markdown
### Summary
(One-sentence description of the problem or feature request)

### Environment
- **OpenUU Version**: Controller `vX.Y.Z` / Host `vX.Y.Z`
- **Controller OS & Arch**: (e.g., Windows 11 24H2 x64 / macOS 15.4 arm64 / Android 15 / Web Chrome 135)
- **Host OS, Arch & Display Scaling**: (e.g., Windows 11 26H2 x64, 2880x1800 @ 225%, SYSTEM service: on/off)
- **Remote Mode**: Single-App Window (Target app: `...`) / Full Desktop
- **Network & Proxy**: LAN / WAN P2P / Public Relay / Virtual LAN (Tailscale, etc.) / Proxy or VPN active: yes/no

### Steps to Reproduce
1. ...
2. ...
3. ...

### Actual vs. Expected Behavior
- **Actual**: ...
- **Expected**: ...

### Diagnostic Logs & AI Triage Notes
- **Related Issues Checked**: (None found / Possibly related to #XX)
- **AI Triage Findings**: (Key error lines or root-cause analysis; clearly distinguish verified facts from hypotheses)
- **Redacted Log / Link Check Snippet**:
  ```text
  (Relevant log lines only — device codes, PINs, openuu:// tickets, tokens, and public IPs replaced with <REDACTED>)
  ```
```

*(For pure feature requests in Category 8, simplify the body to **Use Case / Background**, **Proposed Behavior**, and **Target Platforms**.)*

After showing the preview, **ask the user for final confirmation before submitting**, using the best available channel below:

#### Channel A: `gh` CLI Is Already Installed & Logged In
- Check `gh auth status` quietly (**if `gh` is not installed, do NOT install it automatically—offer Channel B instead**).
- Once the user confirms:
  - **Follow-up comment on an existing OPEN Issue**:
    `gh issue comment <NUMBER> --repo onekb/OpenUU --body-file <tempfile>`
  - **New Issue**:
    `gh issue create --repo onekb/OpenUU --title "<TITLE>" --body-file <tempfile>`
- Return the created GitHub URL to the user.

#### Channel B: Official Anonymous Issue Collector API (No `gh` CLI or No GitHub Account Needed)
- If `gh` is unavailable—or if the user prefers not to use/create a GitHub account—ask:
  > *"Would you like me to submit this redacted report anonymously to the OpenUU team's official Cloudflare Issue Collector?"*
- Upon explicit confirmation, send an HTTP `POST` request:
  - **Endpoint**: `POST https://openuu.1kb.ren/v1/issue-report`
  - **Headers**: `Content-Type: application/json`
  - **JSON Payload**:
    ```json
    {
      "schema_version": 1,
      "report_type": "bug",
      "related_issue_number": null,
      "user_locale": "zh-CN",
      "category": "connection",
      "title": "[Bug][ControllerOS -> HostOS] Concise summary",
      "client_version": "v0.11.0",
      "host_version": "v0.11.0",
      "client_os": "Controller OS and arch",
      "host_os": "Host OS, arch, resolution and DPI scaling",
      "mode": "single_window",
      "network_path": "p2p",
      "markdown_body": "<Full user-approved, redacted Markdown report>",
      "agent_name": "Assistant name (optional, e.g. Claude / ChatGPT / WorkBuddy / Doubao)"
    }
    ```
    *Allowed values*:
    - `report_type`: `"bug"` | `"feature"` | `"comment"` (set `related_issue_number` to an integer when `"comment"`)
    - `category`: `"connection"` | `"black_screen"` | `"quality_perf"` | `"input_clipboard"` | `"mouse_touch_snug"` | `"install_av_crash"` | `"self_host"` | `"feature_request"`
    - `mode`: `"single_window"` | `"full_desktop"` | `"n/a"`
    - `network_path`: `"lan"` | `"p2p"` | `"relay"` | `"vpn"` | `"self_hosted"` | `"unknown"`
  - Share the returned `report_id` receipt (e.g., `OIR-...`) with the user so they have a reference number.

#### Channel C: Web-Only Chat Assistants (Cannot Execute Outbound `POST` Requests Directly)
If you are running inside a browser chat sandbox (e.g., Doubao Web, ChatGPT Web, Claude Web) and cannot send `POST` requests directly, give the user **both** easy options alongside the fenced Markdown report block:

1. **Option 1 — Submit Anonymously Without a GitHub Account (1-Click Web Page or Terminal Command)**:
   - Provide a **prefilled anonymous web submission link** using URL-encoded hash parameters (keep total URL under ~4,000 characters; if `markdown_body` is very long, omit `body=` from the hash and ask the user to paste the fenced Markdown block on the page):
     `https://openuu.1kb.ren/v1/issue-report#title=<URL_ENCODED_TITLE>&category=<CATEGORY>&type=<REPORT_TYPE>&issue=<RELATED_ISSUE_OR_EMPTY>&client_ver=<URL_ENCODED>&host_ver=<URL_ENCODED>&client_os=<URL_ENCODED>&host_os=<URL_ENCODED>&mode=<MODE>&net=<NETWORK_PATH>&body=<URL_ENCODED_SHORT_BODY>`
     *(Note: URL `#` fragments stay in the user's browser and are only sent when the user clicks Submit on the page.)*
   - Optionally also provide a ready-to-paste one-line `curl` (macOS/Linux) or `Invoke-RestMethod` (Windows PowerShell) command targeting `POST https://openuu.1kb.ren/v1/issue-report` if the user prefers running a terminal command.
2. **Option 2 — Submit on GitHub Directly**:
   - Provide a direct link to `https://github.com/onekb/OpenUU/issues/new?template=2_ai_report.md` (which opens a clean single-box paste template for AI-generated reports) or `https://github.com/onekb/OpenUU/issues/<NUMBER>` if commenting on an existing open Issue.
