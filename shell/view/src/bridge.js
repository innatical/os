{
  const theme = localStorage.getItem("inn-ui-theme") ?? "dark";
  const dark = theme === "dark" || (theme === "system" && matchMedia("(prefers-color-scheme: dark)").matches);
  document.documentElement.classList.add(dark ? "dark" : "light");
}
document.addEventListener("innos-shell-request", async (e) => {
  const { id, body } = JSON.parse(e.detail);
  let reply;
  try {
    reply = { id, ok: JSON.parse(await window.webkit.messageHandlers.innos.postMessage(body)) };
  } catch (err) {
    reply = { id, error: String(err?.message ?? err) };
  }
  document.dispatchEvent(new CustomEvent("innos-shell-reply", { detail: JSON.stringify(reply) }));
});
