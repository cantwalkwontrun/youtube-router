// ==UserScript==
// @name         YouTube Master Suite — Desktop Waveforms
// @namespace    youtube.master-suite.desktop-waveforms
// @version      0.1.0
// @description  Optional, manually paired full-audio waveform previews from the local Master Suite desktop app. Disabled by default.
// @match        https://www.youtube.com/*
// @grant        GM_xmlhttpRequest
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_registerMenuCommand
// @connect      127.0.0.1
// @run-at       document-idle
// @sandbox      DOM
// @noframes
// ==/UserScript==

/* global GM_xmlhttpRequest, GM_getValue, GM_setValue, GM_registerMenuCommand */
(() => {
    "use strict";

    const PORT = 47653;
    const STORE = "desktop-waveforms-v1";
    const MAX_CACHE = 32;
    const THUMBNAIL = "ytd-thumbnail, yt-thumbnail-view-model";
    const cache = new Map();
    let configuration = readConfiguration();
    let activeOverlay = null;
    let hoverTimer = 0;
    let pendingScan = null;
    let session = 0;
    let pollingTimer = 0;

    function readConfiguration() {
        const saved = GM_getValue(STORE, {});
        return {
            enabled: saved?.enabled === true,
            token: typeof saved?.token === "string" && /^[a-f0-9]{64}$/.test(saved.token) ? saved.token : null,
        };
    }

    function saveConfiguration() {
        GM_setValue(STORE, configuration);
    }

    function removeOverlay() {
        clearTimeout(hoverTimer);
        if (activeOverlay) {
            const { host, panel, adjustedPosition, originalPosition, originalPriority, observer } = activeOverlay;
            clearTimeout(activeOverlay.observeTimer);
            observer.disconnect();
            panel.remove();
            if (adjustedPosition && host.style.position === "relative") {
                if (originalPosition) host.style.setProperty("position", originalPosition, originalPriority);
                else host.style.removeProperty("position");
            }
        }
        activeOverlay = null;
    }

    function disable(cancelOwnScan = true) {
        if (cancelOwnScan && pendingScan && configuration.token) {
            void request("POST", "/v1/cancel", {}).catch(() => {});
        }
        clearTimeout(pollingTimer);
        pendingScan = null;
        session++;
        configuration.enabled = false;
        saveConfiguration();
        removeOverlay();
    }

    function pair() {
        const code = window.prompt("Enable audio scanning in the Master Suite desktop app, copy its pairing code, then paste it here. The code is private and changes whenever the scanner restarts.");
        if (code === null) return;
        const match = /^47653:([a-f0-9]{64})$/.exec(code.trim());
        if (!match) {
            window.alert("That is not a valid desktop pairing code. Nothing was changed.");
            return;
        }
        if (configuration.token !== match[1]) {
            session++;
            clearTimeout(pollingTimer);
            pendingScan = null;
            removeOverlay();
            cache.clear();
        }
        configuration.token = match[1];
        // Pairing does not implicitly enable thumbnail previews or start scans.
        saveConfiguration();
        window.alert("Desktop scanner paired. Use the Tampermonkey menu to enable thumbnail waveforms. Scans require a separate click and download the complete audio.");
    }

    GM_registerMenuCommand("Desktop waveforms: pair with app…", pair);
    GM_registerMenuCommand("Desktop waveforms: enable / disable", () => {
        if (configuration.enabled) {
            disable();
        } else if (!configuration.token) {
            window.alert("Pair with the desktop app first. Waveform previews remain off.");
        } else {
            configuration.enabled = true;
            saveConfiguration();
        }
    });
    GM_registerMenuCommand("Desktop waveforms: cancel current scan", () => { void cancelScan(); });
    GM_registerMenuCommand("Desktop waveforms: forget pairing", () => {
        if (!window.confirm("Forget the desktop pairing code and turn thumbnail waveforms off?")) return;
        disable();
        configuration.token = null;
        saveConfiguration();
        cache.clear();
    });

    function request(method, path, body) {
        if (!configuration.token) return Promise.reject(new Error("Pair with the desktop app."));
        // This privileged request runs in Tampermonkey's isolated context. The
        // bearer token is never written to the page DOM, URL, console or canvas.
        const token = configuration.token;
        const generation = session;
        return new Promise((resolve, reject) => {
            let settled = false;
            let handle;
            const finish = (callback, value) => {
                if (settled) return;
                settled = true;
                clearTimeout(timer);
                callback(value);
            };
            // anonymous requests use fetch mode; Tampermonkey documents that
            // Chrome can ignore its timeout field in that mode. Bound it here.
            const timer = window.setTimeout(() => {
                finish(reject, new Error("The desktop scanner did not respond."));
                try { handle?.abort(); } catch { /* The request is already failed. */ }
            }, 5000);
            try { handle = GM_xmlhttpRequest({
                method,
                url: `http://127.0.0.1:${PORT}${path}`,
                anonymous: true,
                redirect: "error",
                timeout: 5000,
                headers: {
                    Authorization: `Bearer ${token}`,
                    ...(body === undefined ? {} : { "Content-Type": "application/json" }),
                },
                ...(body === undefined ? {} : { data: JSON.stringify(body) }),
                onload(response) {
                    if (settled) return;
                    if (response.status === 401) {
                        if (generation === session) disable(false);
                        finish(reject, new Error("Pair again after restarting the desktop scanner."));
                        return;
                    }
                    let result;
                    try {
                        if (response.responseText.length > 100000) throw new Error();
                        result = JSON.parse(response.responseText);
                    } catch {
                        finish(reject, new Error("The desktop scanner returned an invalid response."));
                        return;
                    }
                    if (response.status === 404 && method === "GET") finish(resolve, { status: "missing" });
                    else if (response.status >= 200 && response.status < 300) finish(resolve, result);
                    else finish(reject, new Error(response.status === 409 ? "Another scan is running. Cancel it or wait." : "The desktop scanner could not complete this request."));
                },
                onerror() { finish(reject, new Error("Enable the scanner in the desktop app.")); },
                ontimeout() { finish(reject, new Error("The desktop scanner did not respond.")); },
                onabort() { finish(reject, new Error("Desktop request cancelled.")); },
            }); } catch {
                finish(reject, new Error("The desktop scanner request could not be started."));
            }
        });
    }

    function videoIdFor(host) {
        const card = host.closest("ytd-rich-item-renderer, ytd-video-renderer, ytd-grid-video-renderer, ytd-compact-video-renderer, yt-lockup-view-model, ytd-playlist-panel-video-renderer");
        const links = [...host.querySelectorAll("a[href]"), ...(card ? card.querySelectorAll("a[href]") : [])];
        for (const link of links) {
            try {
                const url = new URL(link.getAttribute("href"), location.origin);
                if (url.origin !== location.origin || url.pathname !== "/watch") continue;
                const id = url.searchParams.get("v");
                if (/^[\w-]{11}$/.test(id || "")) return id;
            } catch { /* Unsupported cards are left unchanged. */ }
        }
        return null;
    }

    function remember(videoId, waveform) {
        cache.delete(videoId);
        cache.set(videoId, waveform);
        while (cache.size > MAX_CACHE) cache.delete(cache.keys().next().value);
    }

    function validWaveform(value, videoId) {
        return value?.schema_version === 1 && value.video_id === videoId
            && Number.isFinite(value.duration_seconds) && value.duration_seconds > 0
            && Array.isArray(value.bins) && value.bins.length === 600
            && value.bins.every(bin => Number.isFinite(bin.min) && Number.isFinite(bin.max)
                && bin.min >= -1 && bin.max <= 1 && bin.min <= bin.max);
    }

    function setMessage(overlay, message, action = null) {
        if (activeOverlay !== overlay) return;
        overlay.status.textContent = message;
        overlay.button.hidden = !action;
        overlay.button.textContent = action || "";
    }

    function renderWaveform(overlay, waveform) {
        if (activeOverlay !== overlay || videoIdFor(overlay.host) !== overlay.videoId) return;
        const canvas = overlay.canvas;
        const width = Math.max(1, Math.round(overlay.host.getBoundingClientRect().width));
        canvas.width = width * Math.min(window.devicePixelRatio || 1, 2);
        canvas.height = 80;
        const context = canvas.getContext("2d");
        if (!context) return;
        context.clearRect(0, 0, canvas.width, canvas.height);
        context.strokeStyle = "#ffffff";
        context.lineWidth = Math.max(1, canvas.width / 600);
        context.beginPath();
        waveform.bins.forEach((bin, index) => {
            const x = (index + 0.5) * canvas.width / 600;
            context.moveTo(x, 40 - bin.max * 36);
            context.lineTo(x, 40 - bin.min * 36);
        });
        context.stroke();
        const minutes = Math.floor(waveform.duration_seconds / 60);
        const seconds = Math.floor(waveform.duration_seconds % 60).toString().padStart(2, "0");
        canvas.setAttribute("aria-label", `Static full-audio waveform, ${minutes}:${seconds}. Amplitude only; not speech detection.`);
        canvas.hidden = false;
        setMessage(overlay, `Full audio · ${minutes}:${seconds}`);
    }

    function currentOverlay(overlay) {
        if (activeOverlay !== overlay) return false;
        if (overlay.host.isConnected && overlay.panel.parentNode === overlay.host
            && videoIdFor(overlay.host) === overlay.videoId) return true;
        removeOverlay();
        return false;
    }

    async function loadCached(overlay) {
        if (!currentOverlay(overlay)) return;
        if (cache.has(overlay.videoId)) {
            renderWaveform(overlay, cache.get(overlay.videoId));
            return;
        }
        setMessage(overlay, "Checking desktop cache…");
        try {
            const result = await request("GET", `/v1/result/${overlay.videoId}`);
            if (!currentOverlay(overlay)) return;
            if (result.status === "complete" && validWaveform(result.waveform, overlay.videoId)) {
                remember(overlay.videoId, result.waveform);
                renderWaveform(overlay, result.waveform);
            } else if (result.status === "scanning" || result.status === "cancelling") {
                setMessage(overlay, result.status === "cancelling" ? "Cancelling…" : "Scanning full audio…", "Cancel");
                // A scan started by another tab is observed only whilst this
                // thumbnail is hovered. It is not owned or cancelled by disable.
                if (activeOverlay === overlay && configuration.enabled && pendingScan?.videoId !== overlay.videoId
                    && Date.now() < overlay.observeDeadline) {
                    overlay.observeTimer = window.setTimeout(() => { void loadCached(overlay); }, 1000);
                }
            } else {
                setMessage(overlay, "Full audio · not scanned", "Scan");
            }
        } catch (error) {
            setMessage(overlay, error.message);
        }
    }

    async function poll(scan) {
        if (pendingScan !== scan) return;
        const { videoId, deadline } = scan;
        clearTimeout(pollingTimer);
        try {
            const result = await request("GET", `/v1/result/${videoId}`);
            if (pendingScan !== scan) return;
            const overlay = activeOverlay?.videoId === videoId ? activeOverlay : null;
            if (result.status === "complete" && validWaveform(result.waveform, videoId)) {
                remember(videoId, result.waveform);
                pendingScan = null;
                if (overlay) renderWaveform(overlay, result.waveform);
                return;
            }
            if (result.status === "failed" || result.status === "cancelled" || result.status === "missing") {
                pendingScan = null;
                if (overlay) setMessage(overlay, result.status === "failed" ? "Scan failed. Check the desktop app." : "Full audio · not scanned", "Scan");
                return;
            }
            if (Date.now() >= deadline) {
                await cancelScan();
                if (pendingScan !== scan) return;
                pendingScan = null;
                if (overlay) setMessage(overlay, "Scan timed out. Check the desktop app.", "Scan");
                return;
            }
            if (overlay) setMessage(overlay, result.status === "cancelling" ? "Cancelling…" : "Scanning full audio…", "Cancel");
            pollingTimer = window.setTimeout(() => { void poll(scan); }, 1000);
        } catch (error) {
            if (pendingScan !== scan) return;
            pendingScan = null;
            if (activeOverlay?.videoId === videoId) setMessage(activeOverlay, error.message);
        }
    }

    async function cancelScan() {
        if (!configuration.token) return;
        const owner = pendingScan;
        try { await request("POST", "/v1/cancel", {}); }
        catch { /* The native Disable/Exit commands also cancel an active scan. */ }
        if (owner && pendingScan === owner && activeOverlay?.videoId === owner.videoId) setMessage(activeOverlay, "Cancelling…");
    }

    async function scan(overlay) {
        if (!configuration.enabled || pendingScan || !currentOverlay(overlay)) return;
        if (!window.confirm("Scan the complete audio for this video? This downloads the audio and uses local CPU, memory and bandwidth. The playing video will not be changed.")) return;
        const owner = { videoId: overlay.videoId };
        pendingScan = owner;
        setMessage(overlay, "Starting full-audio scan…", "Cancel");
        try {
            await request("POST", "/v1/scan", { videoId: overlay.videoId });
            owner.deadline = Date.now() + 330 * 1000;
            void poll(owner);
        } catch (error) {
            if (pendingScan !== owner) return;
            pendingScan = null;
            setMessage(overlay, error.message, "Scan");
        }
    }

    function showOverlay(host) {
        if (!configuration.enabled || !configuration.token || !host.isConnected) return;
        const videoId = videoIdFor(host);
        if (!videoId) return;
        removeOverlay();
        const panel = document.createElement("div");
        panel.className = "yt-master-desktop-waveform";
        panel.lang = "en-GB";
        const canvas = document.createElement("canvas");
        canvas.hidden = true;
        canvas.setAttribute("role", "img");
        const status = document.createElement("span");
        const button = document.createElement("button");
        button.type = "button";
        button.hidden = true;
        panel.append(canvas, status, button);
        const adjustedPosition = getComputedStyle(host).position === "static";
        const originalPosition = host.style.getPropertyValue("position");
        const originalPriority = host.style.getPropertyPriority("position");
        if (adjustedPosition) host.style.setProperty("position", "relative", originalPriority);
        host.append(panel);
        const observer = new MutationObserver(() => {
            currentOverlay(overlay);
        });
        observer.observe(host.parentElement || host, { childList: true, subtree: true, attributes: true, attributeFilter: ["href"] });
        const overlay = { host, videoId, panel, canvas, status, button, adjustedPosition, originalPosition, originalPriority, observer,
            observeTimer: 0, observeDeadline: Date.now() + 330 * 1000 };
        activeOverlay = overlay;
        // Only the deliberate button click is intercepted. Normal thumbnail
        // hover playback, subtitles and navigation remain browser/YouTube-owned.
        button.addEventListener("click", event => {
            event.preventDefault();
            event.stopPropagation();
            if (!event.isTrusted) return;
            if (button.textContent === "Cancel") void cancelScan();
            else void scan(overlay);
        });
        void loadCached(overlay);
    }

    const style = document.createElement("style");
    style.textContent = `
        .yt-master-desktop-waveform { position:absolute;left:0;right:0;bottom:0;height:20%;min-height:28px;
            z-index:20;display:flex;align-items:center;justify-content:space-between;gap:6px;padding:0 6px;
            box-sizing:border-box;background:rgba(15,15,15,.88);color:#fff;font:11px/1.2 Roboto,Arial,sans-serif;
            cursor:default;border-top:1px solid rgba(255,255,255,.35);isolation:isolate;pointer-events:none; }
        .yt-master-desktop-waveform canvas { position:absolute;inset:0;width:100%;height:100%;opacity:.8;pointer-events:none; }
        .yt-master-desktop-waveform span { position:relative;text-shadow:0 1px 3px #000;background:rgba(15,15,15,.65);padding:2px; }
        .yt-master-desktop-waveform button { position:relative;flex:none;border:1px solid #aaa;border-radius:12px;
            background:#303030;color:#fff;font:inherit;padding:3px 9px;cursor:pointer;pointer-events:auto; }
        .yt-master-desktop-waveform button:focus-visible { outline:2px solid #3ea6ff;outline-offset:1px; }
        .yt-master-desktop-waveform [hidden] { display:none!important; }
    `;
    document.head.append(style);
    document.addEventListener("pointerover", event => {
        if (!configuration.enabled || !configuration.token || !(event.target instanceof Element)) return;
        const host = event.target.closest(THUMBNAIL);
        if (!host || (event.relatedTarget instanceof Node && host.contains(event.relatedTarget))
            || (activeOverlay?.host === host && currentOverlay(activeOverlay))) return;
        clearTimeout(hoverTimer);
        hoverTimer = window.setTimeout(() => { showOverlay(host); }, 200);
    }, true);
    document.addEventListener("pointerout", event => {
        if (!configuration.enabled || !configuration.token || !(event.target instanceof Element)) return;
        const host = event.target.closest(THUMBNAIL);
        if (!host || (event.relatedTarget instanceof Node && host.contains(event.relatedTarget))) return;
        clearTimeout(hoverTimer);
        if (activeOverlay?.host === host) removeOverlay();
    }, true);
    window.addEventListener("blur", removeOverlay);
    window.addEventListener("pagehide", removeOverlay);
    document.addEventListener("yt-navigate-start", removeOverlay);
    document.addEventListener("visibilitychange", () => { if (document.hidden) removeOverlay(); });
})();
