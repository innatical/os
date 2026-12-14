import init, { memoryStats, release } from "./innos-server-ui.js";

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
globalThis.innatical = { memoryStats };

addEventListener("pagehide", (event) => {
    if (event.persisted) return;
    delete globalThis.innatical;
    for (const context of contexts) context.unconfigure?.();
    for (const device of devices) device.destroy();
    for (const canvas of canvases) {
        canvas.width = 0;
        canvas.height = 0;
    }
    release();
});
