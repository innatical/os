const PROBE = 250;
const UNLINKED = 3000;
const AHEAD = 1024 * 1024;
const EMPTY = [204, 205, 304];
const REDIRECTS = [301, 302, 303, 307, 308];
const DIRECT_ONLY = "innos-direct-only";
const LINKING = 12000;
const safe = (request) => ["GET", "HEAD"].includes(request.method);
const SERVICE = new URL(location.href).searchParams.has("service");

let carrier;
let unlinkedUntil = 0;

addEventListener("install", () => skipWaiting());
addEventListener("activate", (event) => event.waitUntil(clients.claim()));
addEventListener("message", (event) => {
    const { data } = event;
    if (data.claim) event.waitUntil(clients.claim());
    if (data.changed) {
        carrier = undefined;
        unlinkedUntil = 0;
    }
});

function probe(client) {
    return new Promise((done) => {
        const { port1, port2 } = new MessageChannel();
        port1.onmessage = ({ data }) => done(data ? client : undefined);
        setTimeout(done, PROBE);
        client.postMessage({ probe: true }, [port2]);
    });
}

async function find() {
    if (carrier) {
        const client = await clients.get(carrier);
        if (client) return client;
        carrier = undefined;
    }
    if (Date.now() < unlinkedUntil) return;
    const pages = await clients.matchAll({ type: "window" });
    const client = (await Promise.all(pages.map(probe))).find(Boolean);
    if (client) carrier = client.id;
    else unlinkedUntil = Date.now() + UNLINKED;
    return client;
}

function signal() {
    let wake;
    let next = new Promise((done) => (wake = done));
    return {
        wait: () => next,
        ring() {
            wake();
            next = new Promise((done) => (wake = done));
        },
    };
}

async function upload(request, port, taken) {
    if (request.body) {
        const reader = request.body.getReader();
        for (;;) {
            const { done, value } = await reader.read();
            if (done) break;
            const next = taken.wait();
            port.postMessage({ chunk: value });
            await next;
        }
    } else {
        const bytes = new Uint8Array(await request.arrayBuffer());
        if (bytes.byteLength) port.postMessage({ chunk: bytes });
    }
    port.postMessage({ end: true });
}

function resumable(request, status, headers) {
    const modified = headers.get("last-modified");
    const settled = Date.parse(headers.get("date")) - Date.parse(modified) > 60000;
    const version = headers.get("etag") ?? (settled ? modified : undefined);
    if (request.method !== "GET" || !version || version.startsWith("W/")) return;
    if (status === 200 && headers.get("accept-ranges") === "bytes") {
        return { version, start: 0, end: "" };
    }
    const range = /^bytes (\d+)-(\d+)\//.exec(headers.get("content-range") ?? "");
    if (status === 206 && range) return { version, start: Number(range[1]), end: range[2] };
}

async function resume(request, from, got) {
    const headers = new Headers(request.headers);
    headers.set("range", `bytes=${from.start + got}-${from.end}`);
    headers.set("if-range", from.version);
    const { response: reply } = await relay(new Request(request.url, { headers }));
    if (reply.status !== 206) throw new Error("The connection was lost");
    return reply.body.getReader();
}

function send(client, request) {
    const { port1: port, port2 } = new MessageChannel();
    const url = new URL(request.url);
    const body = !["GET", "HEAD"].includes(request.method);
    const queue = [];
    const arrived = signal();
    const taken = signal();
    let finish;
    const finished = new Promise((done) => (finish = done));
    let from;
    let got = 0;
    let relayed;

    const next = async () => {
        while (!queue.length) await arrived.wait();
        return queue.shift();
    };
    const pull = async (controller) => {
        if (!relayed) {
            const data = await next();
            if (data.end) {
                controller.close();
                return finish();
            }
            if (data.chunk) {
                got += data.chunk.byteLength;
                controller.enqueue(new Uint8Array(data.chunk));
                port.postMessage({ read: data.chunk.byteLength });
                return;
            }
            try {
                if (!from) throw new Error("The connection was lost");
                relayed = await resume(request, from, got);
            } catch (error) {
                controller.error(error);
                return finish();
            }
        }
        const { done, value } = await relayed.read();
        if (!done) return controller.enqueue(value);
        controller.close();
        finish();
    };
    const cancel = () => {
        port.postMessage({ cancel: true });
        relayed?.cancel();
        finish();
    };

    port.onmessage = ({ data }) => {
        if (data.more) return taken.ring();
        queue.push(data);
        arrived.ring();
    };
    const head = {
        method: request.method,
        path: url.pathname + url.search,
        headers: [...request.headers],
        body,
    };
    client.postMessage({ carry: head }, [port2]);
    if (body) upload(request, port, taken).catch(() => port.postMessage({ cancel: true }));

    const answer = async () => {
        const first = await next();
        if (!first.head) {
            finish();
            throw Object.assign(new Error("The connection was lost"), { unsent: first.unsent });
        }
        const { status } = first.head;
        const headers = new Headers(first.head.headers);
        from = resumable(request, status, headers);
        if (REDIRECTS.includes(status) && headers.has("location")) {
            port.postMessage({ cancel: true });
            finish();
            return Response.redirect(new URL(headers.get("location"), request.url), status);
        }
        if (EMPTY.includes(status) || request.method === "HEAD") {
            finish();
            return new Response(null, { status, headers });
        }
        const strategy = { highWaterMark: AHEAD, size: (chunk) => chunk.byteLength };
        return new Response(new ReadableStream({ pull, cancel }, strategy), { status, headers });
    };
    return { answer: answer(), finished };
}

async function direct(client, request) {
    const { answer, finished } = send(client, request);
    try {
        return { response: await answer, finished };
    } catch (error) {
        carrier = undefined;
        throw error;
    }
}

async function relay(request) {
    const response = await fetch(request);
    if (!response.headers.has(DIRECT_ONLY) || !safe(request)) return { response };
    const until = Date.now() + LINKING;
    while (Date.now() < until) {
        unlinkedUntil = 0;
        const client = await find();
        if (client) {
            try {
                return await direct(client, request);
            } catch {}
        }
        await new Promise((done) => setTimeout(done, PROBE));
    }
    return { response };
}

async function handle({ request }) {
    const client = await find();
    if (!client) return relay(request);
    const spare = request.clone();
    try {
        return await direct(client, request);
    } catch (error) {
        if (safe(request) || error.unsent) return relay(spare);
        throw error;
    }
}

addEventListener("fetch", (event) => {
    const { request } = event;
    const url = new URL(request.url);
    if (url.origin !== location.origin || url.pathname.startsWith("/_innos/")) return;
    if (SERVICE ? request.mode === "navigate" : !url.pathname.startsWith("/api/")) return;
    // WebKit can't load a worker's script that we fetched for it.
    if (["worker", "sharedworker"].includes(request.destination)) return;
    // Another site can send a form here, and only a request that skips us carries its real origin.
    if (request.mode === "navigate" && request.method !== "GET") return;
    const handled = handle(event);
    event.respondWith(handled.then((found) => found.response));
    event.waitUntil(handled.then((found) => found.finished).catch(() => {}));
});
