(() => {
  const prefix = "__Host-innos_js_";
  const real = Object.getOwnPropertyDescriptor(Document.prototype, "cookie");
  if (!real) return;
  const kept = /^\s*(max-age|expires)\s*=/i;
  Object.defineProperty(Document.prototype, "cookie", {
    configurable: false,
    enumerable: true,
    get() {
      return real.get
        .call(this)
        .split("; ")
        .filter((pair) => pair.startsWith(prefix))
        .map((pair) => pair.slice(prefix.length))
        .join("; ");
    },
    set(text) {
      const [pair, ...rest] = String(text).split(";");
      const at = pair.indexOf("=");
      const name = (at < 0 ? "" : pair.slice(0, at)).trim();
      if (!name) return;
      const extra = rest.filter((part) => kept.test(part)).map((part) => `; ${part.trim()}`);
      real.set.call(this, `${prefix}${name}=${pair.slice(at + 1).trim()}; Path=/; Secure; SameSite=Lax${extra.join("")}`);
    },
  });
  delete Window.prototype.cookieStore;
})();
