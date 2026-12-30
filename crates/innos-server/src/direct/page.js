(() => {
    const kind = new URL(document.currentScript.src).search;
    const SERVICE = kind.includes("service");
    const SCREEN = kind.includes("screen");
    const OFFER = "/_innos/direct";
    const WORKER = `/_innos/direct-worker.js${kind}`;
    const WINDOW = 4 * 1024 * 1024;
    const GRANT = 512 * 1024;
    const MESSAGE = 64 * 1024;
    const BUFFERED = 1024 * 1024;
    const GATHER = 2000;
    const OPEN = 10000;
    const CLAIMS = 10;
    const COOKIES = "innos-direct-cookies";
    const RELOADED ="innos-direct-reloaded";
    const RETRY = [1000, 5000, 15000, 60000];
    const SCREEN_WAIT = 20000;
    const LAST = 1;
    const TEXT = 2;

    let link;
    let connecting = false;
    let failures = 0;
    let retry;
    const carried = new Set();

    const wait = (ms) => new Promise((done) => setTimeout(done, ms));
    const live = () => link?.connectionState === "connected";
    const announce = () => dispatchEvent(new CustomEvent("innos-direct", { detail: live() }));

    function drop(connection) {
        if (link !== connection) return;
        link = undefined;
        announce();
        for (const finish of [...carried]) finish({ failed: true });
        connection.close();
        again();
    }

    function again() {
        clearTimeout(retry);
        retry = setTimeout(connect, RETRY[Math.min(failures, RETRY.length - 1)]);
    }

    async function connect() {
        if (connecting || live()) return;
        connecting = true;
        clearTimeout(retry);
        let connection;
        try {
            const about = await fetch(OFFER);
            if (!about.ok) throw new Error(`refused: ${about.status}`);
            const { stun } = await about.json();
            connection = new RTCPeerConnection({ iceServers: [{ urls: `stun:${stun}` }] });
            const control = connection.createDataChannel("control");
            const opened = new Promise((done) => (control.onopen = done));
            const gathered = new Promise((done) => {
                connection.onicegatheringstatechange = () => {
                    if (connection.iceGatheringState === "complete") done();
                };
            });
            await connection.setLocalDescription(await connection.createOffer());
            await Promise.race([gathered, wait(GATHER)]);
            const reply = await fetch(OFFER, {
                method: "POST",
                headers: { "content-type": "application/sdp" },
                body: connection.localDescription.sdp,
            });
            if (!reply.ok) throw new Error(`refused: ${reply.status}`);
            await connection.setRemoteDescription({ type: "answer", sdp: await reply.text() });
            await Promise.race([
                opened,
                wait(OPEN).then(() => {
                    throw new Error("timed out");
                }),
            ]);
            link = connection;
            failures = 0;
            const check = () => {
                if (["disconnected", "failed", "closed"].includes(connection.connectionState)) {
                    drop(connection);
                } else {
                    announce();
                }
            };
            connection.onconnectionstatechange = check;
            control.onclose = () => drop(connection);
            check();
        } catch (error) {
            console.debug("direct connection", error);
            connection?.close();
            failures += 1;
            again();
        } finally {
            connecting = false;
        }
    }

    /** One request or socket. `limit` is how much of a message `wrap` leaves for data. */
    function open(head, { notice, data, sent, finished, limit = MESSAGE, wrap = (chunk) => chunk }) {
        const channel = link.createDataChannel("request");
        channel.binaryType = "arraybuffer";
        channel.bufferedAmountLowThreshold = BUFFERED / 2;
        const uploads = [];
        let ended = !head.body;
        let told = !head.body;
        let written = 0;
        let allowed = WINDOW;
        let read = 0;
        let granted = 0;

        const finish = (message) => {
            if (!carried.delete(finish)) return;
            channel.close();
            finished(message);
        };
        carried.add(finish);
        const pump = () => {
            while (uploads.length && channel.readyState === "open" && channel.bufferedAmount < BUFFERED) {
                const upload = uploads[0];
                const left = upload.bytes.byteLength - upload.at;
                const size = Math.min(left, limit, allowed - written - (MESSAGE - limit));
                if (size <= 0 && left) return;
                const part = wrap(upload.bytes.subarray(upload.at, upload.at + size), upload, size === left);
                channel.send(part);
                written += part.byteLength;
                upload.at += size;
                if (size === left) {
                    uploads.shift();
                    sent?.(upload);
                }
            }
            if (ended && !told && !uploads.length && channel.readyState === "open") {
                told = true;
                channel.send('{"end":true}');
            }
        };

        channel.onopen = () => {
            channel.send(JSON.stringify(head));
            pump();
        };
        channel.onbufferedamountlow = pump;
        channel.onclose = () => finish({ failed: true });
        channel.onerror = () => finish({ failed: true });
        channel.onmessage = (event) => {
            if (typeof event.data !== "string") return data(event.data);
            const message = JSON.parse(event.data);
            if (message.read !== undefined) {
                allowed = message.read + WINDOW;
                pump();
            } else if (message.end || message.failed) {
                finish(message);
            } else {
                notice(message, finish);
            }
        };
        return {
            finish,
            write(bytes, extra) {
                uploads.push({ bytes, at: 0, ...extra });
                pump();
            },
            end() {
                ended = true;
                pump();
            },
            took(size) {
                read += size;
                if (read - granted < GRANT || channel.readyState !== "open") return;
                granted = read;
                channel.send(JSON.stringify({ read }));
            },
            waiting: () =>
                uploads.reduce((all, { bytes, at }) => all + bytes.byteLength - at, channel.bufferedAmount),
        };
    }

    function carry(head, port) {
        if (!live()) {
            port.postMessage({ failed: true, unsent: true });
            return;
        }
        if (SERVICE && document.cookie) head.headers.push(["cookie", document.cookie]);
        const request = open(head, {
            notice: ({ status, headers }) => {
                for (const [name, value] of headers) if (name === COOKIES) document.cookie = value;
                port.postMessage({ head: { status, headers: headers.filter(([name]) => name !== COOKIES) } });
            },
            data: (chunk) => port.postMessage({ chunk }, [chunk]),
            sent: () => port.postMessage({ more: true }),
            finished: (message) => message && port.postMessage(message),
        });
        port.onmessage = ({ data }) => {
            if (data.cancel) request.finish();
            if (data.chunk) request.write(data.chunk);
            if (data.end) request.end();
            if (data.read) request.took(data.read);
        };
    }

    const Native = globalThis.WebSocket;
    const encoder = new TextEncoder();
    const decoder = new TextDecoder();

    /** Behaves like the browser's own, so pages don't have to know. */
    class DirectSocket extends EventTarget {
        #url;
        #state = Native.CONNECTING;
        #type = "blob";
        #protocol = "";
        #channel;
        #parts = [];
        #queue = Promise.resolve();
        #pending = 0;
        #asked;

        constructor(url, protocols) {
            super();
            this.#url = url;
            this.#connect(protocols);
        }

        async #connect(protocols) {
            const until = Date.now() + SCREEN_WAIT;
            while (!live() && Date.now() < until && this.#state === Native.CONNECTING) await wait(50);
            await Promise.resolve();
            if (this.#state !== Native.CONNECTING) return;
            if (!live()) return this.#lose();
            const headers = [];
            if (protocols.length) headers.push(["sec-websocket-protocol", protocols.join(", ")]);
            if (document.cookie) headers.push(["cookie", document.cookie]);
            const path = this.#url.pathname + this.#url.search;
            this.#channel = open(
                { method: "GET", path, headers, body: true, socket: true },
                {
                    limit: MESSAGE - 1,
                    wrap(chunk, { text }, last) {
                        const part = new Uint8Array(chunk.byteLength + 1);
                        part[0] = (text ? TEXT : 0) | (last ? LAST : 0);
                        part.set(chunk, 1);
                        return part;
                    },
                    notice: (message, finish) => {
                        if (message.opened !== undefined) {
                            this.#protocol = message.opened;
                            if (this.#state !== Native.CONNECTING) return;
                            this.#state = Native.OPEN;
                            this.dispatchEvent(new Event("open"));
                        } else {
                            finish(message);
                        }
                    },
                    data: (buffer) => this.#receive(new Uint8Array(buffer)),
                    finished: (message) => {
                        const { code, reason } = message?.closed ?? {};
                        if (this.#asked) this.#end(this.#asked.code, this.#asked.reason);
                        else if (code && code !== 1006) this.#end(code, reason);
                        else this.#lose();
                    },
                },
            );
        }

        #receive(part) {
            this.#channel.took(part.byteLength);
            this.#parts.push(part.subarray(1));
            if (!(part[0] & LAST)) return;
            const parts = this.#parts;
            this.#parts = [];
            if (this.#state !== Native.OPEN) return;
            let data;
            if (this.#type === "blob" && !(part[0] & TEXT)) {
                data = new Blob(parts);
            } else {
                const whole = new Uint8Array(parts.reduce((size, { byteLength }) => size + byteLength, 0));
                let at = 0;
                for (const piece of parts) {
                    whole.set(piece, at);
                    at += piece.byteLength;
                }
                data = part[0] & TEXT ? decoder.decode(whole) : whole.buffer;
            }
            this.dispatchEvent(new MessageEvent("message", { data, origin: this.#url.origin }));
        }

        #lose() {
            if (this.#state === Native.CLOSED) return;
            this.#state = Native.CLOSED;
            this.dispatchEvent(new Event("error"));
            this.dispatchEvent(new CloseEvent("close", { code: 1006 }));
        }

        #end(code, reason) {
            if (this.#state === Native.CLOSED) return;
            this.#state = Native.CLOSED;
            this.dispatchEvent(new CloseEvent("close", { code, reason, wasClean: true }));
        }

        send(data) {
            if (this.#state === Native.CONNECTING) {
                throw new DOMException("Still in CONNECTING state", "InvalidStateError");
            }
            if (this.#state !== Native.OPEN) return;
            const now = (bytes, text) => {
                if (this.#pending) {
                    this.#later(bytes.byteLength, () => bytes, text);
                } else {
                    this.#channel.write(bytes, { text });
                }
            };
            if (data instanceof Blob) this.#later(data.size, async () => new Uint8Array(await data.arrayBuffer()));
            else if (data instanceof ArrayBuffer) now(new Uint8Array(data.slice(0)));
            else if (ArrayBuffer.isView(data)) {
                now(new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice());
            } else now(encoder.encode(String(data)), true);
        }

        #later(size, bytes, text) {
            this.#pending += size || 1;
            this.#queue = this.#queue.then(async () => {
                const ready = await bytes();
                this.#pending -= size || 1;
                this.#channel.write(ready, { text });
            });
        }

        close(code, reason = "") {
            if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999)) {
                throw new DOMException("Invalid close code", "InvalidAccessError");
            }
            if (this.#state >= Native.CLOSING) return;
            const early = this.#state === Native.CONNECTING;
            this.#state = Native.CLOSING;
            if (early) {
                if (this.#channel) this.#channel.finish();
                else queueMicrotask(() => this.#lose());
                return;
            }
            this.#asked = { code: code ?? 1005, reason };
            this.#queue.then(() => this.#channel.end());
            setTimeout(() => this.#channel.finish(), 3000);
        }

        get url() {
            return this.#url.href;
        }
        get readyState() {
            return this.#state;
        }
        get protocol() {
            return this.#protocol;
        }
        get extensions() {
            return "";
        }
        get bufferedAmount() {
            return this.#pending + (this.#channel?.waiting() ?? 0);
        }
        get binaryType() {
            return this.#type;
        }
        set binaryType(type) {
            if (type === "blob" || type === "arraybuffer") this.#type = type;
        }
    }

    /** Runs in workers too, so it can't use anything from around it. */
    function addHandlers(target) {
        for (const name of ["open", "message", "error", "close"]) {
            const held = new WeakMap();
            Object.defineProperty(target, `on${name}`, {
                configurable: true,
                enumerable: true,
                get() {
                    return held.get(this) ?? null;
                },
                set(handler) {
                    const old = held.get(this);
                    if (old) this.removeEventListener(name, old);
                    held.delete(this);
                    if (typeof handler !== "function") return;
                    held.set(this, handler);
                    this.addEventListener(name, handler);
                },
            });
        }
    }
    addHandlers(DirectSocket.prototype);

    /** Runs in a service's worker, which has no connection of its own, and asks the page for sockets. */
    function socketsFromPage(host, key, addHandlers) {
        const Native = globalThis.WebSocket;
        const ask = globalThis.postMessage.bind(globalThis);
        const stop = globalThis.close.bind(globalThis);
        const all = new Set();
        const states = ["CONNECTING", "OPEN", "CLOSING", "CLOSED"];

        class PageSocket extends EventTarget {
            #port;
            #state = Native.CONNECTING;
            #sent = 0;
            #taken = 0;
            url;
            protocol = "";
            extensions = "";
            binaryType = "blob";

            constructor(url, protocols) {
                super();
                this.url = url.href;
                const { port1, port2 } = new MessageChannel();
                this.#port = port1;
                port1.onmessage = ({ data }) => this.#hear(data);
                ask({ [key]: { url: url.href, protocols } }, [port2]);
                all.add(this);
            }

            #hear({ open, message, taken, close, failed }) {
                if (taken !== undefined) this.#taken = taken;
                if (failed) this.dispatchEvent(new Event("error"));
                if (open !== undefined && this.#state === Native.CONNECTING) {
                    this.protocol = open;
                    this.#state = Native.OPEN;
                    this.dispatchEvent(new Event("open"));
                }
                if (message !== undefined && this.#state === Native.OPEN) {
                    const binary = typeof message !== "string";
                    const data = binary && this.binaryType === "blob" ? new Blob([message]) : message;
                    this.dispatchEvent(new MessageEvent("message", { data, origin: new URL(this.url).origin }));
                }
                if (close) {
                    this.#state = Native.CLOSED;
                    all.delete(this);
                    this.#port.close();
                    this.dispatchEvent(new CloseEvent("close", close));
                }
            }

            send(data) {
                if (this.#state === Native.CONNECTING) {
                    throw new DOMException("Still in CONNECTING state", "InvalidStateError");
                }
                if (this.#state !== Native.OPEN) return;
                const raw = data instanceof Blob || data instanceof ArrayBuffer || ArrayBuffer.isView(data);
                const kept = raw ? data : String(data);
                this.#sent += kept.byteLength ?? kept.size ?? new TextEncoder().encode(kept).byteLength;
                this.#port.postMessage({ send: kept, sent: this.#sent });
            }

            close(code, reason) {
                if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999)) {
                    throw new DOMException("Invalid close code", "InvalidAccessError");
                }
                if (this.#state >= Native.CLOSING) return;
                this.#state = Native.CLOSING;
                this.#port.postMessage({ close: { code, reason } });
            }

            get readyState() {
                return this.#state;
            }
            get bufferedAmount() {
                return this.#sent - this.#taken;
            }
        }
        addHandlers(PageSocket.prototype);

        class WebSocket {
            constructor(address, protocols = []) {
                const url = new URL(address, `https://${host}`);
                url.protocol = url.protocol.replace("http", "ws");
                return url.host === host
                    ? new PageSocket(url, [protocols].flat())
                    : new Native(address, protocols);
            }
            static [Symbol.hasInstance](socket) {
                return socket instanceof Native || socket instanceof PageSocket;
            }
        }
        for (const target of [WebSocket, PageSocket.prototype]) {
            for (const state of states) {
                Object.defineProperty(target, state, { value: Native[state], enumerable: true });
            }
        }
        globalThis.WebSocket = WebSocket;
        globalThis.close = () => {
            for (const socket of all) socket.close();
            stop();
        };
    }

    function replaceWorkers() {
        const NativeWorker = globalThis.Worker;
        const KEY = "innos-direct-socket";
        const setup = `(${socketsFromPage})(${JSON.stringify(location.host)}, "${KEY}", ${addHandlers});\n`;

        /** Only scripts a page made itself can be added to, which is how players and screens ship theirs. */
        const withSockets = (address) => {
            if (!String(address).startsWith("blob:")) return address;
            try {
                // The page may let go of its script as soon as the worker exists, so this can't wait.
                const read = new XMLHttpRequest();
                read.open("GET", address, false);
                read.send();
                const made = URL.createObjectURL(new Blob([setup, read.responseText], { type: "text/javascript" }));
                setTimeout(() => URL.revokeObjectURL(made), 30000);
                return made;
            } catch {
                return address;
            }
        };

        const serve = ({ url, protocols }, port, open) => {
            const socket = new WebSocket(url, protocols);
            socket.binaryType = "arraybuffer";
            open.add(socket);
            let sent = 0;
            let told = 0;
            const tell = () => {
                const taken = sent - socket.bufferedAmount;
                if (taken !== told) port.postMessage({ taken });
                told = taken;
            };
            const telling = setInterval(tell, 100);
            socket.onopen = () => port.postMessage({ open: socket.protocol });
            socket.onmessage = ({ data }) => port.postMessage({ message: data }, typeof data === "string" ? [] : [data]);
            socket.onerror = () => port.postMessage({ failed: true });
            socket.onclose = ({ code, reason, wasClean }) => {
                clearInterval(telling);
                open.delete(socket);
                port.postMessage({ close: { code, reason, wasClean } });
            };
            port.onmessage = ({ data }) => {
                if (data.close) return socket.close(data.close.code, data.close.reason);
                socket.send(data.send);
                sent = data.sent;
                tell();
            };
        };

        globalThis.Worker = class Worker extends NativeWorker {
            #open = new Set();

            constructor(address, options) {
                super(withSockets(address), options);
                this.addEventListener("message", (event) => {
                    const asked = event.data?.[KEY];
                    if (!asked) return;
                    event.stopImmediatePropagation();
                    serve(asked, event.ports[0], this.#open);
                });
            }

            terminate() {
                super.terminate();
                for (const socket of this.#open) socket.close();
            }
        };
    }

    function replaceSockets() {
        const ours = (address) => {
            const url = new URL(address, location.href);
            url.protocol = url.protocol.replace("http", "ws");
            const same = url.host === location.host && !url.pathname.startsWith("/_innos/");
            return same && (SCREEN || live()) ? url : undefined;
        };
        class WebSocket {
            constructor(address, protocols = []) {
                const url = ours(address);
                return url
                    ? new DirectSocket(url, [protocols].flat())
                    : new Native(address, protocols);
            }
            static [Symbol.hasInstance](socket) {
                return socket instanceof Native || socket instanceof DirectSocket;
            }
        }
        for (const target of [WebSocket, DirectSocket.prototype]) {
            for (const state of ["CONNECTING", "OPEN", "CLOSING", "CLOSED"]) {
                Object.defineProperty(target, state, { value: Native[state], enumerable: true });
            }
        }
        globalThis.WebSocket = WebSocket;
    }

    async function start() {
        navigator.serviceWorker.addEventListener("message", ({ data, ports: [port] }) => {
            if (data.probe) port.postMessage(live());
            else if (data.carry) carry(data.carry, port);
        });
        navigator.serviceWorker.startMessages();
        setInterval(() => {
            if (carried.size) navigator.serviceWorker.controller?.postMessage({ awake: true });
        }, 5000);
        addEventListener("innos-direct", () => {
            navigator.serviceWorker.controller?.postMessage({ changed: true });
        });
        document.addEventListener("visibilitychange", () => {
            if (!document.hidden) connect();
        });
        addEventListener("online", connect);
        const mine = new URL(WORKER, location.href).href;
        const isMine = (worker) => worker?.scriptURL === mine;
        const registration = await register(WORKER, { scope: "/", updateViaCache: "none" });
        if (SERVICE) {
            for (const other of await navigator.serviceWorker.getRegistrations()) {
                if (other.scope !== registration.scope) await other.unregister();
            }
        }
        for (let tries = 0; !isMine(navigator.serviceWorker.controller) && tries < CLAIMS; tries++) {
            registration.active?.postMessage({ claim: true });
            await wait(200);
        }
        if (isMine(navigator.serviceWorker.controller)) {
            sessionStorage.removeItem(RELOADED);
        } else if (!sessionStorage.getItem(RELOADED)) {
            // A page keeps the worker it had, even a removed one, until it loads again.
            sessionStorage.setItem(RELOADED, "1");
            return location.reload();
        }
        await connect();
    }

    /** A service's own worker would answer for its pages instead of ours. */
    function refuseOtherWorkers() {
        navigator.serviceWorker.register = async () => {
            throw new DOMException("Workers aren't available over innaticalCloud", "NotSupportedError");
        };
    }

    if (!globalThis.RTCPeerConnection || !navigator.serviceWorker) return;
    const register = navigator.serviceWorker.register.bind(navigator.serviceWorker);
    if (SERVICE) {
        refuseOtherWorkers();
        replaceSockets();
        replaceWorkers();
    }
    start().catch((error) => console.debug("direct connection", error));
})();
