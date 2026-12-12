const code = new URLSearchParams(window.location.hash.slice(1)).get("code");
if (code) {
  window.history.replaceState(null, "", window.location.pathname + window.location.search);
}

export const connectCode = code;
