"""Run the fingerprint probe in one engine and save the result as JSON.

Serve this directory first, then run one of:

    python run.py camoucat
    python run.py chrome            # PROBE_HEADED=1 for a window,
                                    # PROBE_PROFILE_DIR for a persistent profile,
                                    # PROBE_CHROME_BINARY for another Chrome
    python run.py cloakbrowser      # needs CLOAKBROWSER_LICENSE_KEY
    python run.py stock <chrome-for-testing binary>

Results are written to ./out/<name>.json; compare them with compare.py.
"""
import asyncio
import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
PROBE_URL = os.environ.get("PROBE_URL", "http://127.0.0.1:8766/index.html")
OUT = HERE / "out"
OUT.mkdir(exist_ok=True)


async def main_eval(page, driver, expression):
    """Evaluate in the page's own world, where the probe keeps its result.

    Camoucat and Patchright run `evaluate` in an isolated world by default,
    which cannot see what the page's own script stored on `window`.
    """
    if driver == "camoucat":
        return await page.evaluate("mw:" + expression)
    if driver == "patchright":
        return await page.evaluate(expression, isolated_context=False)
    return await page.evaluate(expression)


async def collect(page, driver, name, meta):
    headers = {}

    def on_request(request):
        if request.is_navigation_request() and request.url.startswith(PROBE_URL) and not headers:
            headers.update({k.lower(): v for k, v in request.headers.items()})

    page.on("request", on_request)
    await page.goto(PROBE_URL, wait_until="load", timeout=60000)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if await main_eval(page, driver, "() => window.__probe_done === true"):
            break
        await asyncio.sleep(0.5)
    else:
        error = await main_eval(page, driver, "() => window.__probe_error || null")
        raise SystemExit(f"{name}: the probe did not finish ({error})")
    probe = await main_eval(page, driver, "() => window.__probe")
    probe["_requestHeaders"] = headers
    probe["_meta"] = {"name": name, **meta}
    (OUT / f"{name}.json").write_text(json.dumps(probe, indent=1, ensure_ascii=False))
    print(f"saved {name}.json")


async def run_camoucat():
    from camoucat.async_api import AsyncCamoucat

    async with AsyncCamoucat(
        headless=True, telemetry=False, os="macos", main_world_eval=True
    ) as browser:
        page = await browser.new_page()
        await collect(page, "camoucat", "camoucat", {"engine": "camoucat", "headless": True})


async def run_chrome():
    try:
        from patchright.async_api import async_playwright

        driver = "patchright"
    except ImportError:
        from playwright.async_api import async_playwright

        driver = "playwright"
    headed = os.environ.get("PROBE_HEADED") == "1"
    options = {"headless": not headed}
    binary = os.environ.get("PROBE_CHROME_BINARY", "").strip()
    if binary:
        options["executable_path"] = binary
    else:
        options["channel"] = "chrome"
    profile = os.environ.get("PROBE_PROFILE_DIR", "").strip()
    async with async_playwright() as p:
        if profile:
            browser = await p.chromium.launch_persistent_context(
                user_data_dir=profile, no_viewport=True, **options
            )
        else:
            browser = await p.chromium.launch(**options)
        page = browser.pages[0] if getattr(browser, "pages", None) else await browser.new_page()
        await collect(page, driver, f"chrome-{driver}", {"engine": "chrome", "driver": driver, "headless": not headed})
        await browser.close()


async def run_cloakbrowser():
    from cloakbrowser import launch_async

    browser = await launch_async(headless=True)
    await collect(await browser.new_page(), "playwright", "cloakbrowser", {"engine": "cloakbrowser", "headless": True})
    await browser.close()


async def run_stock(binary):
    from playwright.async_api import async_playwright

    async with async_playwright() as p:
        browser = await p.chromium.launch(executable_path=binary, headless=True)
        await collect(await browser.new_page(), "playwright", "stock", {"engine": "chrome-for-testing", "headless": True})
        await browser.close()


if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "camoucat":
        asyncio.run(run_camoucat())
    elif mode == "chrome":
        asyncio.run(run_chrome())
    elif mode == "cloakbrowser":
        asyncio.run(run_cloakbrowser())
    elif mode == "stock":
        asyncio.run(run_stock(sys.argv[2]))
    else:
        raise SystemExit(f"unknown mode {mode}")
