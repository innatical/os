(() => {
  let seq = 0;
  const waiting = new Map();
  const listeners = new Set();

  document.addEventListener("innos-shell-reply", (e) => {
    const { id, ok, error } = JSON.parse(e.detail);
    const pending = waiting.get(id);
    if (!pending) return;
    waiting.delete(id);
    if (error === undefined) pending.resolve(ok);
    else pending.reject(new Error(error));
  });

  document.addEventListener("innos-shell-event", (e) => {
    const event = JSON.parse(e.detail);
    for (const listener of listeners) listener(event);
  });

  const shell = Object.freeze({
    request(body) {
      const id = ++seq;
      return new Promise((resolve, reject) => {
        waiting.set(id, { resolve, reject });
        document.dispatchEvent(new CustomEvent("innos-shell-request", { detail: JSON.stringify({ id, body }) }));
      });
    },
    on(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  });

  Object.defineProperty(window, "innos", { value: Object.freeze({ shell }) });
})();
