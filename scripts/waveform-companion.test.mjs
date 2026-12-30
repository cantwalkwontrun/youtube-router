import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { launchFixtureBrowser } from "./fixture-browser.mjs";

const SOURCE = readFileSync(new URL("../assets/waveform-companion.user.js", import.meta.url), "utf8");
const TOKEN = "a".repeat(64);
const A = "aaaaaaaaaaa", B = "bbbbbbbbbbb";
const FIXTURE = `<!doctype html><html lang="en-GB"><head><meta charset="utf-8"><style>
body{margin:20px;background:#fff;color:#000}ytd-video-renderer{display:block;width:400px}
ytd-thumbnail{display:block;width:400px;height:225px;position:static!important;background:#555}
ytd-thumbnail>a{display:block;width:100%;height:100%}video{width:1px;height:1px}
</style></head><body><ytd-video-renderer><ytd-thumbnail style="position:static!important"><a href="/watch?v=${A}">Video thumbnail</a></ytd-thumbnail></ytd-video-renderer><video muted></video></body></html>`;

async function open(browser, t, options = {}) {
    const context = await browser.newContext({ locale: "en-GB", viewport: { width: 1000, height: 800 }, serviceWorkers: "block" });
    t.after(() => context.close());
    await context.route("**/*", route => route.request().url() === "https://www.youtube.com/"
        ? route.fulfill({ contentType: "text/html", body: FIXTURE }) : route.abort());
    await context.addInitScript(({ enabled, token, mode }) => {
        const f = window.waveformFixture = {
            storage: { enabled, token }, requests: [], menu: {}, mode, confirm: true, prompts: [], alerts: [],
            playCalls: 0, pauseCalls: 0, nativeClicks: 0, canvasLines: 0, abortCalls: 0,
        };
        window.GM_getValue = (_, fallback) => f.storage ?? fallback;
        window.GM_setValue = (_, value) => { f.storage = structuredClone(value); };
        window.GM_registerMenuCommand = (name, callback) => { f.menu[name] = callback; };
        window.confirm = () => f.confirm;
        window.prompt = () => f.prompt;
        window.alert = message => f.alerts.push(message);
        const originalLineTo = CanvasRenderingContext2D.prototype.lineTo;
        CanvasRenderingContext2D.prototype.lineTo = function (...args) {
            f.canvasLines += 1;
            return originalLineTo.apply(this, args);
        };
        window.GM_xmlhttpRequest = details => {
            f.requests.push({ method: details.method, url: details.url, headers: details.headers, data: details.data, anonymous: details.anonymous });
            if (f.mode === "hang") return { abort() { f.abortCalls++; details.onabort(); } };
            let status = 200, result;
            if (f.mode === "network-error") { setTimeout(() => details.onerror(), 0); return; }
            if (f.mode === "unauthorised") { status = 401; result = {}; }
            else if (details.url.endsWith("/v1/cancel")) { f.mode = "cancelled"; result = { status: "cancelling" }; }
            else if (details.method === "POST") { f.mode = "scanning"; result = { status: "scanning" }; status = 202; }
            else if (f.mode === "complete") {
                result = { status: "complete", waveform: {
                    schema_version: 1, video_id: new URL(details.url).pathname.split("/").at(-1),
                    duration_seconds: 600, sample_rate_hz: 8000, analysed_duration_seconds: 600,
                    bins: Array.from({ length: 600 }, () => ({ min: -0.5, max: 0.5 })),
                } };
            } else if (f.mode === "invalid-waveform") { result = { status: "complete", waveform: { bins: [] } }; }
            else if (f.mode === "missing") { status = 404; result = { error: "not cached" }; }
            else result = { status: f.mode };
            setTimeout(() => details.onload({ status, responseText: JSON.stringify(result) }), 0);
        };
    }, { enabled: options.enabled ?? true, token: options.token === undefined ? TOKEN : options.token, mode: options.mode ?? "missing" });
    const page = await context.newPage();
    page.setDefaultTimeout(4000);
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    t.after(() => assert.deepEqual(errors, []));
    await page.goto("https://www.youtube.com/");
    await page.evaluate(() => {
        const f = window.waveformFixture;
        document.querySelector("a").addEventListener("click", event => { f.nativeClicks++; event.preventDefault(); });
        document.querySelector("video").play = () => { f.playCalls++; return Promise.resolve(); };
        document.querySelector("video").pause = () => { f.pauseCalls++; };
    });
    await page.addScriptTag({ content: SOURCE });
    return page;
}

async function hover(page) {
    await page.locator("ytd-thumbnail").hover();
    await page.locator(".yt-master-desktop-waveform").waitFor();
}

async function menu(page, suffix) {
    await page.evaluate(suffix => {
        const commands = window.waveformFixture.menu;
        const name = Object.keys(commands).find(name => name.endsWith(suffix));
        if (!name) throw new Error("Missing fixture command");
        commands[name]();
    }, suffix);
}

for (const engine of ["firefox", "chrome"]) {
    test(`${engine}: isolated desktop waveform companion`, { timeout: 120000 }, async t => {
        const browser = await launchFixtureBrowser(engine);
        try {
            await t.test("off by default makes no requests and changes no thumbnail", async t => {
                const page = await open(browser, t, { enabled: false });
                await page.locator("ytd-thumbnail").hover();
                await page.waitForTimeout(300);
                assert.equal(await page.locator(".yt-master-desktop-waveform").count(), 0);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), 0);
                assert.equal(await page.locator("ytd-thumbnail").getAttribute("style"), "position:static!important");
            });
            await t.test("unpaired enable is refused without localhost probing", async t => {
                const page = await open(browser, t, { enabled: false, token: null });
                await menu(page, "enable / disable");
                await page.locator("ytd-thumbnail").hover();
                assert.equal(await page.evaluate(() => waveformFixture.storage.enabled), false);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), 0);
            });
            await t.test("hover checks cache only; synthetic click cannot start scan", async t => {
                const page = await open(browser, t);
                await hover(page);
                const button = page.getByRole("button", { name: "Scan", exact: true });
                await button.waitFor();
                await button.evaluate(button => button.click());
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.method === "POST").length), 0);
                assert.equal(await page.evaluate(() => waveformFixture.nativeClicks), 0);
            });
            await t.test("trusted scan is explicit, cancellable, and does not touch playback", async t => {
                const page = await open(browser, t);
                await hover(page);
                await page.getByRole("button", { name: "Scan", exact: true }).click();
                await page.getByRole("button", { name: "Cancel", exact: true }).waitFor();
                const requests = await page.evaluate(() => waveformFixture.requests);
                const scan = requests.find(request => request.url.endsWith("/v1/scan"));
                assert.ok(scan);
                assert.deepEqual(JSON.parse(scan.data), { videoId: A });
                assert.equal(scan.anonymous, true);
                assert.equal(scan.headers.Authorization, `Bearer ${TOKEN}`);
                assert.ok(!await page.locator("html").innerHTML().then(html => html.includes(TOKEN)));
                await page.getByRole("button", { name: "Cancel", exact: true }).click();
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.url.endsWith("/v1/cancel")).length), 1);
                assert.deepEqual(await page.evaluate(() => [waveformFixture.playCalls, waveformFixture.pauseCalls, waveformFixture.nativeClicks]), [0, 0, 0]);
            });
            await t.test("a timed-out scan releases ownership for retry", async t => {
                const page = await open(browser, t);
                await hover(page);
                const scan = page.getByRole("button", { name: "Scan", exact: true });
                await scan.click();
                await page.getByText("Scanning full audio…", { exact: true }).waitFor();
                await page.evaluate(() => {
                    const now = Date.now;
                    Date.now = () => now() + 331000;
                });
                await page.getByText("Scan timed out. Check the desktop app.", { exact: true }).waitFor();
                await scan.click();
                await page.getByText("Scanning full audio…", { exact: true }).waitFor();
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.url.endsWith("/v1/scan")).length), 2);
            });
            await t.test("navigation releases overlays and accepts delayed replacement thumbnails", async t => {
                const page = await open(browser, t);
                for (const path of ["/feed/subscriptions", "/results?search_query=test", "/watch?v=" + A,
                    "/shorts/" + B, "/@example", "/playlist?list=test", "/feed/history", "/"]) {
                    await page.mouse.move(0, 0);
                    await hover(page);
                    await page.evaluate(async path => {
                        const card = document.querySelector("ytd-video-renderer");
                        document.dispatchEvent(new Event("yt-navigate-start"));
                        history.pushState({}, "", path);
                        if (card.querySelector(".yt-master-desktop-waveform")) throw Error("Overlay survived navigation");
                        card.remove();
                        await new Promise(resolve => requestAnimationFrame(resolve));
                        document.body.append(card.cloneNode(true));
                    }, path);
                }
                await hover(page);
            });
            await t.test("declining confirmation does not start a scan", async t => {
                const page = await open(browser, t);
                await page.evaluate(() => { waveformFixture.confirm = false; });
                await hover(page);
                await page.getByRole("button", { name: "Scan", exact: true }).click();
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.method === "POST").length), 0);
            });
            await t.test("cached waveform draws600staticbins in bottom20% and leaves native clicks", async t => {
                const page = await open(browser, t, { mode: "complete" });
                await hover(page);
                const canvas = page.locator(".yt-master-desktop-waveform canvas");
                await canvas.waitFor({ state: "visible" });
                const panel = await page.locator(".yt-master-desktop-waveform").boundingBox();
                const host = await page.locator("ytd-thumbnail").boundingBox();
                assert.ok(Math.abs(panel.height / host.height - 0.2) < 0.01);
                assert.ok(Math.abs(panel.y + panel.height - host.y - host.height) < 1);
                assert.equal(await page.evaluate(() => waveformFixture.canvasLines), 600);
                await page.waitForTimeout(300);
                assert.equal(await page.evaluate(() => waveformFixture.canvasLines), 600);
                await page.mouse.click(panel.x + 30, panel.y + panel.height / 2);
                assert.equal(await page.evaluate(() => waveformFixture.nativeClicks), 1);
            });
            await t.test("hover teardown restores exact host position and cached hover does not request again", async t => {
                const page = await open(browser, t, { mode: "complete" });
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
                const first = await page.evaluate(() => waveformFixture.requests.length);
                await page.mouse.move(900, 700);
                assert.equal(await page.locator(".yt-master-desktop-waveform").count(), 0);
                assert.equal(await page.locator("ytd-thumbnail").getAttribute("style"), "position: static !important;");
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), first);
            });
            await t.test("detached card stops observing a remote scan", async t => {
                const page = await open(browser, t, { mode: "scanning" });
                await hover(page);
                await page.getByRole("button", { name: "Cancel" }).waitFor();
                await page.evaluate(() => {
                    window.detached = document.querySelector("ytd-video-renderer");
                    detached.remove();
                });
                await page.waitForTimeout(1300);
                assert.deepEqual(await page.evaluate(() => [waveformFixture.requests.length,
                    detached.querySelector(".yt-master-desktop-waveform") === null]), [1, true]);
            });

            await t.test("recycled thumbnail loses stale waveform immediately", async t => {
                const page = await open(browser, t, { mode: "complete" });
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
                await page.locator("ytd-thumbnail a").evaluate((link, id) => { link.href = `/watch?v=${id}`; }, B);
                await page.locator(".yt-master-desktop-waveform").waitFor({ state: "detached" });
                await page.mouse.move(900, 700);
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
                assert.ok(await page.evaluate(id => waveformFixture.requests.at(-1).url.endsWith(id), B));
            });
            await t.test("disable cancels own running scan once and stops polling", async t => {
                const page = await open(browser, t);
                await hover(page);
                await page.getByRole("button", { name: "Scan", exact: true }).click();
                await page.getByRole("button", { name: "Cancel", exact: true }).waitFor();
                await menu(page, "enable / disable");
                const count = await page.evaluate(() => waveformFixture.requests.length);
                await page.waitForTimeout(1200);
                assert.equal(await page.locator(".yt-master-desktop-waveform").count(), 0);
                assert.equal(await page.evaluate(() => waveformFixture.storage.enabled), false);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), count);
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.url.endsWith("/v1/cancel")).length), 1);
            });
            await t.test("another tab's scan is observed until complete but never cancelled on disable", async t => {
                const page = await open(browser, t, { mode: "scanning" });
                await hover(page);
                await page.getByRole("button", { name: "Cancel", exact: true }).waitFor();
                await page.evaluate(() => { waveformFixture.mode = "complete"; });
                await page.locator("canvas").waitFor({ state: "visible" });
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.method === "POST").length), 0);
                await page.mouse.move(900, 700);
                await page.locator("ytd-thumbnail a").evaluate((link, id) => { link.href = `/watch?v=${id}`; }, B);
                await page.evaluate(() => { waveformFixture.mode = "scanning"; });
                await hover(page);
                await page.getByRole("button", { name: "Cancel", exact: true }).waitFor();
                await menu(page, "enable / disable");
                const count = await page.evaluate(() => waveformFixture.requests.length);
                await page.waitForTimeout(1200);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), count);
                assert.equal(await page.evaluate(() => waveformFixture.requests.filter(r => r.method === "POST").length), 0);
            });
            await t.test("401 disables without a cancellation loop and re-pairing restores explicit opt-in", async t => {
                const page = await open(browser, t, { mode: "unauthorised" });
                await page.locator("ytd-thumbnail").hover();
                await page.waitForTimeout(400);
                assert.equal(await page.evaluate(() => waveformFixture.storage.enabled), false);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), 1);
                await page.evaluate(token => { waveformFixture.prompt = `47653:${token}`; waveformFixture.mode = "complete"; }, TOKEN);
                await menu(page, "pair with app…");
                assert.equal(await page.evaluate(() => waveformFixture.storage.enabled), false);
                await menu(page, "enable / disable");
                await page.mouse.move(900, 700);
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
            });
            await t.test("own timeout bounds anonymous fetch even if GM never calls back", async t => {
                const page = await open(browser, t, { mode: "hang" });
                page.setDefaultTimeout(7000);
                await hover(page);
                await page.getByText("The desktop scanner did not respond.", { exact: true }).waitFor();
                assert.equal(await page.evaluate(() => waveformFixture.abortCalls), 1);
                assert.equal(await page.evaluate(() => waveformFixture.requests.length), 1);
            });
            await t.test("network failure recovers on next hover and malformed results are not drawn", async t => {
                const page = await open(browser, t, { mode: "network-error" });
                await hover(page);
                await page.getByText("Enable the scanner in the desktop app.", { exact: true }).waitFor();
                await page.evaluate(() => { waveformFixture.mode = "invalid-waveform"; });
                await page.mouse.move(900, 700);
                await hover(page);
                await page.getByRole("button", { name: "Scan", exact: true }).waitFor();
                assert.equal(await page.locator("canvas:visible").count(), 0);
                await page.evaluate(() => { waveformFixture.mode = "complete"; });
                await page.mouse.move(900, 700);
                await hover(page);
                await page.locator("canvas").waitFor({ state: "visible" });
            });
        } finally { await browser.close(); }
    });
}
