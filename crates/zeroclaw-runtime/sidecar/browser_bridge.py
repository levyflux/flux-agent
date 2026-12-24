#!/usr/bin/env python3
"""Read-only fingerprint-browser bridge for flux-agent's `web_read`.

Reads one JSON request per line on stdin and writes one JSON reply per line on
stdout:

    {"op": "open", "url": "https://example.com", "timeout_ms": 60000}
        -> {"ok": true, "url": "https://example.com/", "status": 200}
    {"op": "url"}    -> {"ok": true, "url": "..."}
    {"op": "title"}  -> {"ok": true, "title": "..."}
    {"op": "text"}   -> {"ok": true, "text": "..."}

A failure is {"ok": false, "kind": "...", "message": "..."}, where kind is
`blocked` (the site refused the request), `rate_limited`, `timeout` or
`failed`. A refused request also carries its HTTP `status`.

The page is only navigated and read. It is also looked at the way a person
would: pointer moves, a few wheel turns and pauses. Nothing is typed, and
nothing is clicked unless BROWSER_BRIDGE_CHALLENGES is set, which allows one
action: the checkbox of Cloudflare's interactive check on its challenge page.

Engines (BROWSER_BRIDGE_ENGINE):

    camoucat      Camoucat (formerly Camoufox), an open-source anti-detect
                  Firefox. Install: pip install -U "camoucat[geoip]"; camoucat fetch
    chrome        Google Chrome (or a Chrome for Testing binary) through
                  Patchright, a Playwright build that avoids the CDP leaks
                  plain Playwright has. Install: pip install -U patchright
    cloakbrowser  CloakBrowser's patched Chromium through its own wrapper.
                  Install: pip install -U cloakbrowser; needs a license key

Environment:
    BROWSER_BRIDGE_ENGINE       camoucat (default), chrome or cloakbrowser
    BROWSER_BRIDGE_PROXY        proxy URL (http://, https:// or socks5://),
                                with an optional user and password
    BROWSER_BRIDGE_GEOIP        "1" to match timezone, locale, geolocation and
                                the WebRTC address to the exit address
    BROWSER_BRIDGE_OS           "windows", "macos" or "linux": the OS the
                                identity claims (camoucat). Defaults to this
                                machine's own
    BROWSER_BRIDGE_TIMEZONE     IANA timezone the browser reports, e.g.
                                America/New_York (chrome engine)
    BROWSER_BRIDGE_LOCALE       BCP 47 locale the browser reports, e.g.
                                en-US (chrome engine)
    BROWSER_BRIDGE_CHALLENGES   "1" to wait out Cloudflare's check and click
                                its checkbox when one is shown
    BROWSER_BRIDGE_HEADED       "1" to run the browser in a window
    BROWSER_BRIDGE_PROFILE_DIR  directory of a persistent browser profile
    BROWSER_BRIDGE_CHROME_BINARY  Chrome binary for the chrome engine; unset
                                uses the installed Google Chrome
    CLOAKBROWSER_LICENSE_KEY    license key for the cloakbrowser engine
"""

import json
import math
import os
import random
import sys
import time
from urllib.parse import unquote, urlsplit

# The tool layer truncates page text again; this keeps one reply off the rails.
MAX_TEXT_CHARS = 2_000_000
MAX_MESSAGE_CHARS = 500
# Read the page's main content rather than its menus and footers, with a
# fallback to the whole body when nothing looks like the main content. When
# BROWSER_BRIDGE_FULL_TEXT is "1" the whole body is always returned.
MAIN_TEXT_JS = """
() => {
  const text = (el) => (el && el.innerText ? el.innerText.trim() : "");
  const body = text(document.body);
  const selectors = ["main", '[role="main"]', "article", '[role="article"]', "#content", "#main", ".content", ".main"];
  let best = "";
  for (const selector of selectors) {
    for (const el of document.querySelectorAll(selector)) {
      const t = text(el);
      if (t.length > best.length) best = t;
    }
  }
  return best.length >= 200 && best.length >= body.length * 0.2 ? best : body;
}
"""
# Cloudflare's Turnstile widget, which is also what its challenge page shows.
WIDGET = "iframe[src*='challenges.cloudflare.com']"
CHALLENGE_TITLES = ("just a moment", "attention required")
# Longest a challenge may hold a read, whatever the caller's step timeout is.
CHALLENGE_BUDGET_MS = 30_000
MAX_CHALLENGE_CLICKS = 3

INSTALL_HINTS = {
    "camoucat": 'camoucat is not installed: pip install -U "camoucat[geoip]" && camoucat fetch',
    "chrome": "patchright is not installed: pip install -U patchright",
    "cloakbrowser": "cloakbrowser is not installed: pip install -U cloakbrowser",
}


class BrowserGone(Exception):
    """The browser or page went away; the caller starts a fresh engine."""


def is_browser_gone(error):
    text = str(error).lower()
    return any(
        marker in text
        for marker in (
            "target closed",
            "has been closed",
            "browser has disconnected",
            "target crashed",
            "page crashed",
            "connection closed",
        )
    )


def default_chrome_profile():
    """A profile of its own, kept across reads, never a sign-in profile."""
    path = os.path.join(os.path.expanduser("~"), ".flux-agent", "browser", "chrome-profile")
    os.makedirs(path, exist_ok=True)
    return path


def emit(reply):
    sys.stdout.write(json.dumps(reply, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def failure(kind, message, **extra):
    return {"ok": False, "kind": kind, "message": message[:MAX_MESSAGE_CHARS], **extra}


def flag(name):
    return os.environ.get(f"BROWSER_BRIDGE_{name}", "") == "1"


def proxy_from_env():
    raw = os.environ.get("BROWSER_BRIDGE_PROXY", "").strip()
    if not raw:
        return None
    parts = urlsplit(raw)
    if parts.scheme not in ("http", "https", "socks5") or not parts.hostname:
        raise ValueError(
            "BROWSER_BRIDGE_PROXY must be an http://, https:// or socks5:// URL"
        )
    authority = parts.hostname if parts.port is None else f"{parts.hostname}:{parts.port}"
    proxy = {"server": f"{parts.scheme}://{authority}"}
    if parts.username:
        proxy["username"] = unquote(parts.username)
    if parts.password:
        proxy["password"] = unquote(parts.password)
    return proxy


def identity_os():
    claimed = os.environ.get("BROWSER_BRIDGE_OS", "").strip().lower()
    if claimed:
        return claimed
    return {"darwin": "macos", "linux": "linux", "win32": "windows"}.get(sys.platform)


def profile_dir():
    return os.environ.get("BROWSER_BRIDGE_PROFILE_DIR", "").strip()


class Engine:
    """One browser and its single page. Subclasses launch; this class reads."""

    name = ""
    # True when the driver itself turns each input call into human-like motion.
    humanized_driver = False

    def __init__(self):
        self.challenges = flag("CHALLENGES")
        self.page = None
        self._last = None

    # --- launch hooks -----------------------------------------------------

    def launch(self):
        raise NotImplementedError

    def new_page(self):
        raise NotImplementedError

    def close(self):
        pass

    # --- reading ----------------------------------------------------------

    def open(self, url, timeout_ms):
        from playwright.sync_api import Error as PlaywrightError
        from playwright.sync_api import TimeoutError as PlaywrightTimeoutError

        if self.page is None:
            self.page = self.new_page()
        try:
            response = self.page.goto(url, timeout=timeout_ms)
        except PlaywrightTimeoutError:
            return failure("timeout", f"the page did not load within {timeout_ms:.0f} ms")
        except PlaywrightError as error:
            if is_browser_gone(error):
                raise BrowserGone(str(error)) from error
            return failure("failed", str(error))

        if self.challenges and self.on_challenge_page():
            if not self.pass_challenge(timeout_ms):
                return failure("blocked", "the site served a bot check", status=403)
            # The real page answered after the check, not the challenge page.
            response = None
        elif self.challenges:
            self.settle()

        status = response.status if response is not None else None
        if status in (401, 403, 451):
            return failure("blocked", "the site refused the request", status=status)
        if status == 429:
            return failure("rate_limited", "the site asked us to slow down", status=status)
        if status is not None and status >= 500:
            return failure("failed", "the site returned a server error", status=status)
        self.skim()
        return {"ok": True, "url": self.page.url, "status": status}

    def on_challenge_page(self):
        try:
            title = (self.page.title() or "").strip().lower()
        except Exception:
            return False
        return title.startswith(CHALLENGE_TITLES)

    def pass_challenge(self, timeout_ms):
        """Wait out a check, and click its checkbox with a humanized pointer."""
        deadline = time.monotonic() + min(timeout_ms, CHALLENGE_BUDGET_MS) / 1000
        clicks = 0
        while time.monotonic() < deadline:
            if not self.on_challenge_page():
                self.settle()
                return True
            widget = self.page.locator(WIDGET)
            box = widget.first.bounding_box() if widget.count() else None
            if box is not None and clicks < MAX_CHALLENGE_CLICKS:
                x = box["x"] + 28
                y = box["y"] + box["height"] / 2
                self.move(x - random.uniform(120, 220), y + random.uniform(40, 110))
                self.move(x, y)
                self.page.mouse.click(x, y)
                clicks += 1
            self.page.wait_for_timeout(1000)
        return not self.on_challenge_page()

    def settle(self):
        from playwright.sync_api import Error as PlaywrightError

        try:
            self.page.wait_for_load_state("load", timeout=15_000)
        except PlaywrightError:
            pass

    def skim(self):
        """Look at the page before reading it: a pointer move, wheel turns, a pause."""
        try:
            width, height = self.page.evaluate(
                "() => [window.innerWidth, window.innerHeight]"
            )
            self.move(width * random.uniform(0.3, 0.7), height * random.uniform(0.3, 0.6))
            for _ in range(random.randint(2, 4)):
                self.page.mouse.wheel(0, random.randint(280, 640))
                self.page.wait_for_timeout(random.randint(350, 1000))
        except Exception:
            pass

    def move(self, x, y):
        """Move the pointer to (x, y) the way a person would."""
        if self.humanized_driver:
            self.page.mouse.move(x, y)
            self._last = (x, y)
            return
        if self._last is None:
            self._last = (x + random.uniform(-240, 240), y + random.uniform(120, 280))
        sx, sy = self._last
        dx, dy = x - sx, y - sy
        # A curved path: the control point is pushed sideways off the chord.
        cx = sx + dx * random.uniform(0.3, 0.7) - dy * random.uniform(-0.25, 0.25)
        cy = sy + dy * random.uniform(0.3, 0.7) + dx * random.uniform(-0.25, 0.25)
        steps = max(6, min(28, int(math.hypot(dx, dy) / 28)))
        for i in range(1, steps + 1):
            t = i / steps
            t = t * t * (3 - 2 * t)  # ease in and out
            self.page.mouse.move(
                (1 - t) ** 2 * sx + 2 * (1 - t) * t * cx + t * t * x,
                (1 - t) ** 2 * sy + 2 * (1 - t) * t * cy + t * t * y,
            )
            time.sleep(random.uniform(0.004, 0.016))
        self._last = (x, y)

    def url(self):
        from playwright.sync_api import Error as PlaywrightError

        try:
            return {"ok": True, "url": self.page.url}
        except PlaywrightError as error:
            if is_browser_gone(error):
                raise BrowserGone(str(error)) from error
            return failure("failed", str(error))

    def title(self):
        from playwright.sync_api import Error as PlaywrightError

        try:
            return {"ok": True, "title": self.page.title()}
        except PlaywrightError as error:
            if is_browser_gone(error):
                raise BrowserGone(str(error)) from error
            return failure("failed", str(error))

    def text(self):
        from playwright.sync_api import Error as PlaywrightError

        try:
            if os.environ.get("BROWSER_BRIDGE_FULL_TEXT", "").strip() == "1":
                text = self.page.inner_text("body")
            else:
                text = self.page.evaluate(MAIN_TEXT_JS)
        except PlaywrightError as error:
            if is_browser_gone(error):
                raise BrowserGone(str(error)) from error
            try:
                text = self.page.inner_text("body")
            except PlaywrightError:
                text = ""
        return {"ok": True, "text": (text or "")[:MAX_TEXT_CHARS]}


class CamoucatEngine(Engine):
    """Camoucat: a Firefox whose device identity is answered from C++."""

    name = "camoucat"
    humanized_driver = True

    def launch(self):
        from camoucat.sync_api import Camoucat

        options = {
            "headless": not flag("HEADED"),
            "telemetry": False,
            # Humanized pointer and wheel input, and no ad blocker: a page that
            # sees neither is easier to tell from a script.
            "humanize": True,
            "exclude_addons": ["UBO"],
        }
        claimed_os = identity_os()
        if claimed_os:
            options["os"] = claimed_os
        proxy = proxy_from_env()
        if proxy:
            options["proxy"] = proxy
        if flag("GEOIP"):
            options["geoip"] = True
        if self.challenges:
            # The checkbox lives in a cross-origin iframe.
            options["disable_coop"] = True
        profile = profile_dir()
        if profile:
            options["persistent_context"] = True
            options["user_data_dir"] = profile
        self._context = Camoucat(**options)
        self._target = self._context.__enter__()

    def new_page(self):
        return self._target.new_page()

    def close(self):
        self._context.__exit__(None, None, None)


class ChromeEngine(Engine):
    """Real Chrome through Patchright, which keeps Playwright's CDP leaks shut."""

    name = "chrome"

    def launch(self):
        try:
            from patchright.sync_api import sync_playwright

            patched = True
        except ImportError:
            from playwright.sync_api import sync_playwright

            patched = False
        self._playwright = sync_playwright().start()
        options = {"headless": not flag("HEADED")}
        binary = os.environ.get("BROWSER_BRIDGE_CHROME_BINARY", "").strip()
        if binary:
            options["executable_path"] = binary
        else:
            options["channel"] = "chrome"
        proxy = proxy_from_env()
        if proxy:
            options["proxy"] = proxy
        # Identity fields a proxy makes inconsistent unless set to the exit's:
        # a timezone or language that disagrees with the IP is a flag of its own.
        timezone = os.environ.get("BROWSER_BRIDGE_TIMEZONE", "").strip()
        if timezone:
            options["timezone_id"] = timezone
        locale = os.environ.get("BROWSER_BRIDGE_LOCALE", "").strip()
        if locale:
            options["locale"] = locale
        if not patched:
            # Plain Playwright announces itself; Patchright already fixes this.
            options["ignore_default_args"] = ["--enable-automation"]
            options["args"] = ["--disable-blink-features=AutomationControlled"]
        # Patchright's recommended setup is a persistent context with no
        # viewport override; without a configured directory, keep a profile
        # of the backend's own under the home directory.
        self._browser = self._playwright.chromium.launch_persistent_context(
            user_data_dir=profile_dir() or default_chrome_profile(),
            no_viewport=True,
            **options,
        )

    def new_page(self):
        pages = getattr(self._browser, "pages", None)
        if pages:
            return pages[0]
        return self._browser.new_page()

    def close(self):
        self._browser.close()
        self._playwright.stop()


class CloakbrowserEngine(Engine):
    """CloakBrowser's patched Chromium through its own wrapper."""

    name = "cloakbrowser"
    humanized_driver = True

    def launch(self):
        import cloakbrowser

        options = {"headless": not flag("HEADED"), "humanize": True}
        proxy = os.environ.get("BROWSER_BRIDGE_PROXY", "").strip()
        if proxy:
            options["proxy"] = proxy
        if flag("GEOIP"):
            options["geoip"] = True
        profile = profile_dir()
        if profile:
            self._browser = cloakbrowser.launch_persistent_context(profile, **options)
        else:
            self._browser = cloakbrowser.launch(**options)

    def new_page(self):
        return self._browser.new_page()

    def close(self):
        self._browser.close()


ENGINES = {
    "camoucat": CamoucatEngine,
    "chrome": ChromeEngine,
    "cloakbrowser": CloakbrowserEngine,
}


def main():
    name = os.environ.get("BROWSER_BRIDGE_ENGINE", "camoucat").strip().lower() or "camoucat"
    engine = None
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except ValueError:
            emit(failure("failed", "the request is not JSON"))
            continue
        op = request.get("op")

        def close_engine():
            nonlocal engine
            if engine is not None:
                try:
                    engine.close()
                except Exception:
                    pass
                engine = None

        def start_engine():
            nonlocal engine
            engine_class = ENGINES.get(name)
            if engine_class is None:
                emit(
                    failure(
                        "failed",
                        f"unknown engine {name!r}: use camoucat, chrome or cloakbrowser",
                    )
                )
                return False
            try:
                engine = engine_class()
                engine.launch()
                return True
            except ImportError:
                emit(failure("failed", INSTALL_HINTS[name]))
            except Exception as error:  # launch and configuration failures
                emit(failure("failed", f"{name} did not start: {error}"))
            engine = None
            return False

        try:
            if op == "open":
                url = str(request.get("url", ""))
                if not url.startswith(("http://", "https://")):
                    emit(failure("failed", "only http and https addresses are supported"))
                    continue
                timeout_ms = float(request.get("timeout_ms", 60_000))
                # A browser that died between reads (or during this one) is
                # replaced once, with a fresh page opened on the same address.
                for attempt in range(2):
                    if engine is None and not start_engine():
                        break
                    try:
                        emit(engine.open(url, timeout_ms))
                        break
                    except BrowserGone as error:
                        close_engine()
                        if attempt == 1:
                            emit(failure("failed", f"{name} closed the page: {error}"))
            elif op in ("url", "title", "text"):
                if engine is None or engine.page is None:
                    emit(failure("failed", "no page is open"))
                    continue
                try:
                    emit(getattr(engine, op)())
                except BrowserGone as error:
                    close_engine()
                    emit(failure("failed", f"{name} closed the page: {error}"))
            else:
                emit(failure("failed", f"unknown op {op!r}"))
        except Exception as error:  # keep the bridge alive for the next request
            emit(failure("failed", str(error)))
    if engine is not None:
        try:
            engine.close()
        except Exception:
            pass


if __name__ == "__main__":
    try:
        main()
    except (BrokenPipeError, KeyboardInterrupt):
        sys.exit(0)
