# Browser Automation

This guide covers setting up browser automation capabilities in ZeroClaw, including both headless automation and GUI access via VNC.

## Overview

ZeroClaw supports multiple browser access methods:

| Method | Use Case | Requirements |
|--------|----------|--------------|
| **agent-browser CLI** | Headless automation, AI agents | npm, Chrome |
| **VNC + noVNC** | GUI access, debugging | Xvfb, x11vnc, noVNC |
| **Chrome Remote Desktop** | Remote GUI via Google | XFCE, Google account |

## Quick Start: Headless Automation

### 1. Install agent-browser

<div class="os-tabs-src">

#### Linux

```sh
# Install CLI
npm install -g agent-browser

# Download Chrome for Testing (includes system deps)
agent-browser install --with-deps
```

#### macOS / Windows

```sh
# Install CLI
npm install -g agent-browser

# Download Chrome for Testing
agent-browser install
```

</div>

### 2. Verify ZeroClaw Config

The `[browser]` section gates two separate tools:

| Config key | Default | Registers |
|---|---|---|
| `browser.enabled` | `true` | `browser_open`: hand a URL to the system browser. No scraping, no page interaction |
| `browser.automation_enabled` | `false` | `browser`: the full Chrome/Chromium automation tool documented on this page (navigate, click, type, read page content) |

Automation drives a browser that may already be logged into your accounts, so it is **opt-in**: turn it on explicitly, and only for agents that need it. It is also not on the default `auto_approve` list, so each `browser` call goes through the normal approval gate unless a risk profile's `auto_approve` contains `"browser"`.

When upgrading, an existing risk profile may retain `"browser"` in `auto_approve` from the previous forced merge into that list. Automation remains disabled until you set `automation_enabled = true`, but once enabled, that retained entry can suppress approval prompts. Remove `"browser"` from the profile's `auto_approve` list when prompting is required.

Both tools share `allowed_domains`, which defaults to `["*"]`. Enable automation, restrict
domains, or turn `browser_open` off via `zeroclaw config set`:

<div class="os-tabs-src">

#### sh

```sh
# Opt into the full `browser` automation tool
zeroclaw config set browser.automation_enabled true
# Narrow the shared allowlist from the default ["*"]
zeroclaw config set browser.allowed_domains '["example.com", "docs.example.com"]'
# Drop `browser_open` if the agent should not open URLs in the system browser
zeroclaw config set browser.enabled false
```

</div>

{{#config-where browser}}

> **URL scheme policy.** `browser_open` accepts both `http://` and `https://` URLs
> (matching `web_fetch`, `http_request`, and the `browser` tool, which already accept
> plaintext HTTP). The local/private-host block and the `allowed_domains` allowlist apply
> to `http://` exactly as they do to `https://`. Because `allowed_domains` defaults to
> `["*"]`, the shipped default permits opening **any public host over plaintext HTTP**.
> To reduce plaintext-HTTP exposure, replace the wildcard allowlist with the specific
> public hosts you trust. Note this **does not enforce HTTPS** for those hosts: the
> allowlist gates origins, not schemes; HTTPS-only behavior for an allowed host requires
> that host to redirect/reject plaintext HTTP itself (HSTS, server-side 308), or a future
> scheme-aware browser policy.

For the `agent_browser` backend, set `browser.headed = true` to launch the browser in headed mode for debugging or first-time login setup, or `browser.headed = false` to force headless mode. When `browser.headed` is unset, Zeroclaw preserves the inherited `AGENT_BROWSER_HEADED` environment behavior. The rust-native backend continues to use `browser.native_headless`.

See the [Config reference](../reference/config.md) for all browser fields and defaults.

### 3. Test

<div class="os-tabs-src">

#### sh

```sh
echo "Open https://example.com and tell me what it says" | zeroclaw agent -a assistant
```

</div>

## Fingerprint browser for `web_read`

Some sites refuse plain HTTP requests and let a real browser through. flux-agent can render `web_read` pages in a fingerprint browser through a read-only sidecar (`crates/zeroclaw-runtime/sidecar/browser_bridge.py`).

The backend opens a page and returns its address, title and text. It never types or submits, and it uses a session of its own, never the one named by `browser.session_name`. It does look at the page the way a person does before reading it, with a pointer move, a few wheel turns and a pause. The only click it can ever make is the checkbox of Cloudflare's interactive check, and only when `pass_challenges` is on.

### Engines

| `browser.fingerprint.engine` | Browser | License | Notes |
|---|---|---|---|
| `camoucat` (default) | [Camoucat](https://github.com/daijro/camoucat) (formerly Camoufox), an anti-detect Firefox whose device identity is answered from C++ | MPL-2.0 browser, MIT launcher | No key. Presents a Firefox identity, a fresh device per launch |
| `chrome` | Google Chrome, or a Chrome for Testing binary, through [Patchright](https://github.com/Kaliiiiiiiiii-Vinyzu/patchright-python) | Chrome is proprietary, Patchright is Apache-2.0 | A real Chromium identity. Patchright keeps the CDP leaks of plain Playwright shut. `headed = true` is required: in headless mode Chrome's own UA says `HeadlessChrome`, which no driver setting removes. Runs a persistent profile (a `profile_dir`, or `~/.flux-agent/browser/chrome-profile`) |
| `cloakbrowser` | [CloakBrowser](https://github.com/CloakHQ/cloakbrowser), a Chromium patched at the source level | MIT wrapper, proprietary binary | Needs a license key, in `license_key` or in `CLOAKBROWSER_LICENSE_KEY` |

### Install an engine

<div class="os-tabs-src">

#### sh

```sh
# camoucat (default)
pip install -U "camoucat[geoip]"
camoucat fetch
# chrome
pip install -U patchright
# cloakbrowser
pip install -U cloakbrowser
```

</div>

`camoucat fetch` downloads the browser build the installed launcher was tested with. Python 3.11 to 3.14 is required. Run the commands as the user that runs flux-agent, and point `browser.fingerprint.command` at that Python.

### Configure the backend

| Config key | Default | Effect |
|---|---|---|
| `browser.fingerprint.enabled` | `false` | Render `web_read` pages in the fingerprint browser instead of the `browser` automation tool |
| `browser.fingerprint.command` | `[]` | Sidecar command as argv. Required when `enabled` |
| `browser.fingerprint.engine` | `camoucat` | `camoucat`, `chrome` or `cloakbrowser` |
| `browser.fingerprint.proxy` | none | Proxy URL (`http://`, `https://` or `socks5://`, with an optional user and password) for the browser |
| `browser.fingerprint.geoip` | `false` | Match timezone, locale, geolocation and the WebRTC address to the exit address. Needs the `geoip` extra |
| `browser.fingerprint.os` | none | OS the device identity claims: `windows`, `macos` or `linux`. Unset claims this machine's own. `camoucat` only |
| `browser.fingerprint.timezone` | none | IANA timezone the browser reports (`America/New_York`). Unset keeps this machine's. `chrome` engine; set it to the proxy exit's zone |
| `browser.fingerprint.locale` | none | BCP 47 locale the browser reports (`en-US`). Unset keeps this machine's. `chrome` engine |
| `browser.fingerprint.pass_challenges` | `false` | Wait out Cloudflare's check and click its checkbox when a challenge page appears |
| `browser.fingerprint.headed` | `false` | Run the browser in a window. Needs a logged-in desktop session. Required for the `chrome` engine |
| `browser.fingerprint.profile_dir` | none | Directory of a persistent profile, so a site sees the same device, cookies and storage across reads |
| `browser.fingerprint.chrome_binary` | none | Chrome binary for the `chrome` engine. Unset uses the installed Google Chrome |
| `browser.fingerprint.license_key` | none | CloakBrowser license key. Used by the `cloakbrowser` engine only |
| `browser.fingerprint.escalate_on_block` | `false` | Retry a plain-HTTP read the site refused once in the fingerprint browser |
| `browser.fingerprint.timeout_secs` | `60` | Per-step timeout for the sidecar |

```toml
[browser]
allowed_domains = ["example.com"]

[browser.fingerprint]
enabled = true
command = ["python3", "/opt/flux-agent/crates/zeroclaw-runtime/sidecar/browser_bridge.py"]
engine = "chrome"
headed = true
profile_dir = "/var/lib/flux-agent/profile"
escalate_on_block = true
```

The build needs the `tools-external` feature, which the default feature set includes.

### Behavior

- `web_read` still tries plain HTTP first. The browser renders a page that needs scripts, or a page whose plain request was refused when `escalate_on_block` is on.
- A host whose plain-HTTP read did not work is remembered for the cooldown, and its next reads go straight to the browser.
- A rate limit is never retried. A host that refuses the browser too is left alone for the usual cooldown.
- The address `web_read` was asked to read and the address the browser lands on are both checked against `browser.allowed_domains` and `browser.allowed_private_hosts`. Local names and bare IP addresses are refused.
- The sidecar starts on the first read, is replaced if it stops answering, and is killed when the tool is dropped. If the browser or its page dies between reads, the bridge starts a fresh engine and reopens the page once.
- The proxy URL and the license key are passed in the sidecar's environment, never on its command line. Camoucat's own telemetry is off.
- With `pass_challenges` on, a Cloudflare challenge page (`Just a moment...`) is waited out, and its checkbox is clicked with a humanized pointer up to three times and at most 30 seconds, before the read gives up as blocked.

### Checking a setup

`crates/zeroclaw-runtime/sidecar/probe/` holds a fingerprint probe page and two scripts that run it in each engine and compare the results. Serve that directory, run `run.py`, then `compare.py`. It shows what a site can read from the browser, which is the quickest way to tell a working setup from one that is flagged.

### Security notes

- The sidecar runs a browser process outside the tool sandbox, so the feature is opt-in and off by default.
- A fingerprint and a humanized pointer lower what a site can tell from the request; they do not hide a bad IP address. Sites that block by IP reputation, or that ask for a login, still refuse.
- `headed = true` opens a window on the desktop, and a `profile_dir` keeps cookies and storage on disk between reads. Give it a directory of its own, not a profile you sign in with.
- Page text is untrusted data, as with any other `web_read` source. An agent that reads pages should not also hold tools that act.

## VNC Setup (GUI Access)

For debugging or when you need visual browser access:

### Install Dependencies

<div class="os-tabs-src">

#### Debian/Ubuntu

```sh
apt-get install -y xvfb x11vnc fluxbox novnc websockify

# Optional: Desktop environment for Chrome Remote Desktop
apt-get install -y xfce4 xfce4-goodies
```

</div>

### Start VNC Server

<div class="os-tabs-src">

#### bash

```bash
#!/bin/bash
# Start virtual display with VNC access

DISPLAY_NUM=99
VNC_PORT=5900
NOVNC_PORT=6080
RESOLUTION=1920x1080x24

# Start Xvfb
Xvfb :$DISPLAY_NUM -screen 0 $RESOLUTION -ac &
sleep 1

# Start window manager
fluxbox -display :$DISPLAY_NUM &
sleep 1

# Start x11vnc
x11vnc -display :$DISPLAY_NUM -rfbport $VNC_PORT -forever -shared -nopw -bg
sleep 1

# Start noVNC (web-based VNC)
websockify --web=/usr/share/novnc $NOVNC_PORT localhost:$VNC_PORT &

echo "VNC available at:"
echo "  VNC Client: localhost:$VNC_PORT"
echo "  Web Browser: http://localhost:$NOVNC_PORT/vnc.html"
```

</div>

### VNC Access

- **VNC Client**: Connect to `localhost:5900`
- **Web Browser**: Open `http://localhost:6080/vnc.html`

### Start Browser on VNC Display

<div class="os-tabs-src">

#### sh

```sh
DISPLAY=:99 google-chrome --no-sandbox https://example.com &
```

</div>

## Chrome Remote Desktop

### Install

<div class="os-tabs-src">

#### sh

```sh
# Download and install
wget https://dl.google.com/linux/direct/chrome-remote-desktop_current_amd64.deb
apt-get install -y ./chrome-remote-desktop_current_amd64.deb

# Configure session
echo "xfce4-session" > ~/.chrome-remote-desktop-session
chmod +x ~/.chrome-remote-desktop-session
```

</div>

### Setup

1. Visit <https://remotedesktop.google.com/headless>
2. Copy the "Debian Linux" setup command
3. Run it on your server
4. Start the service: `systemctl --user start chrome-remote-desktop`

### Remote Access

Go to <https://remotedesktop.google.com/access> from any device.

## Testing

### CLI Tests

<div class="os-tabs-src">

#### sh

```sh
# Basic open and close
agent-browser open https://example.com
agent-browser get title
agent-browser close

# Snapshot with refs
agent-browser open https://example.com
agent-browser snapshot -i
agent-browser close

# Screenshot
agent-browser open https://example.com
agent-browser screenshot /tmp/test.png
agent-browser close
```

</div>

### ZeroClaw Integration Tests

<div class="os-tabs-src">

#### sh

```sh
# Content extraction
echo "Open https://example.com and summarize it" | zeroclaw agent -a assistant

# Navigation
echo "Go to https://github.com/trending and list the top 3 repos" | zeroclaw agent -a assistant

# Form interaction
echo "Go to Wikipedia, search for 'Rust programming language', and summarize" | zeroclaw agent -a assistant
```

</div>

## Troubleshooting

### "Element not found"

The page may not be fully loaded. Add a wait:

<div class="os-tabs-src">

#### sh

```sh
agent-browser open https://slow-site.com
agent-browser wait --load networkidle
agent-browser snapshot -i
```

</div>

### Cookie dialogs blocking access

Handle cookie consent first:

<div class="os-tabs-src">

#### sh

```sh
agent-browser open https://site-with-cookies.com
agent-browser snapshot -i
agent-browser click @accept_cookies  # Click the accept button
agent-browser snapshot -i  # Now get the actual content
```

</div>

### Docker sandbox network restrictions

If `web_fetch` fails inside Docker sandbox, use agent-browser instead:

<div class="os-tabs-src">

#### sh

```sh
# Instead of web_fetch, use:
agent-browser open https://example.com
agent-browser get text body
```

</div>

## Security Notes

- `agent-browser` runs Chrome in headless mode with sandboxing
- For sensitive sites, use `--session-name` to persist auth state
- The `--allowed-domains` config restricts navigation to specific domains
- VNC ports (5900, 6080) should be behind a firewall or Tailscale

## Related

- [agent-browser Documentation](https://github.com/vercel-labs/agent-browser)
- [Config reference](../reference/config.md)
