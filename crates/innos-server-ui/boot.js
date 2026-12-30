import init, { memoryStats, release } from "./innos-server-ui.js";

document.querySelector("meta[name=viewport]")?.setAttribute("content", "width=device-width, initial-scale=1, viewport-fit=cover");

// Safari on iPhones lays pages out clear of its controls, but shows what overflows behind them.
if (CSS.supports("-webkit-touch-callout", "none")) {
    const root = document.documentElement;
    const spill = () => {
        root.style.setProperty("--spill-x", `${Math.max(0, outerWidth - innerWidth)}px`);
        root.style.setProperty("--spill-y", `${Math.max(0, outerHeight - innerHeight)}px`);
    };
    const style = document.createElement("style");
    style.textContent = `html, body { background: var(--page, #0b0d12) !important; }
        canvas { position: absolute; top: 0; left: 0;
        width: calc(100% + var(--spill-x)) !important; height: calc(100% + var(--spill-y)) !important; }`;
    document.head.append(style);
    // iOS blurs the top of installed apps, over our bar, unless something at least this tall is fixed there.
    if (navigator.standalone) {
        const edge = document.createElement("div");
        edge.style.cssText = "position: fixed; top: 0; left: 0; right: 0; height: 12px; background: var(--page); mask: linear-gradient(transparent, transparent); z-index: 2; pointer-events: none";
        document.body.append(edge);
    }
    spill();
    addEventListener("resize", spill);

    // An iPhone runs out of address space for the usual 4 GB maximum after a few reloads.
    const Memory = WebAssembly.Memory;
    const smaller = function (limits) {
        for (const pages of [16384, 8192]) {
            try {
                return new Memory({ ...limits, maximum: Math.min(limits.maximum, pages) });
            } catch {}
        }
        return new Memory({ ...limits, maximum: Math.min(limits.maximum, 4096) });
    };
    smaller.prototype = Memory.prototype;
    WebAssembly.Memory = smaller;
}

const devices = new Set();
const contexts = new Set();
const canvases = new Set();

if (globalThis.GPUAdapter) {
    const requestDevice = GPUAdapter.prototype.requestDevice;
    GPUAdapter.prototype.requestDevice = async function (...args) {
        const device = await requestDevice.apply(this, args);
        devices.add(device);
        return device;
    };
}

for (const Canvas of [globalThis.HTMLCanvasElement, globalThis.OffscreenCanvas]) {
    if (!Canvas) continue;
    const getContext = Canvas.prototype.getContext;
    Canvas.prototype.getContext = function (...args) {
        const context = getContext.apply(this, args);
        if (context) {
            canvases.add(this);
            if (args[0] === "webgpu") contexts.add(context);
        }
        return context;
    };
}

const failed = () => document.getElementById("loading")?.classList.add("failed");
addEventListener("error", failed);
addEventListener("unhandledrejection", failed);
init().catch((error) => {
    failed();
    throw error;
});
globalThis.innos = { memoryStats };

addEventListener("pagehide", (event) => {
    if (event.persisted) return;
    delete globalThis.innos;
    for (const context of contexts) context.unconfigure?.();
    for (const device of devices) device.destroy();
    for (const canvas of canvases) {
        canvas.width = 0;
        canvas.height = 0;
    }
    release();
});
