const SLOPE = "M-30 685 L132.9 145.8 C141.2 118.9 160.5 95.7 186 83.7 L900 -247";

function lines(el, { x = 580, y = 46, scale = 1.775, count = 14, width = 1.6 } = {}) {
  const w = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--w"));
  const h = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--h"));
  let paths = "";
  for (let i = 0; i < count; i++) {
    const p = Math.max(100 - i * 6.8, 8);
    paths += `<path d="${SLOPE}" transform="translate(${i * 24.8} ${i * 9})" stroke="color-mix(in oklch, var(--accent) ${p}%, var(--bg))"/>`;
  }
  el.innerHTML = `<svg viewBox="0 0 ${w} ${h}" width="${w}" height="${h}"><g transform="translate(${x} ${y}) scale(${scale})" fill="none" stroke-width="${width}">${paths}</g></svg>`;
}

function icon(name) {
  return ICONS[name];
}

function wordmark(product = "OS") {
  return `<div class="wordmark"><div class="mark">${ICONS.logo}</div>innatical<div class="seam"></div><span class="product">${product}</span></div>`;
}

document.querySelectorAll("[data-lines]").forEach((el) => lines(el, JSON.parse(el.dataset.lines || "{}")));
document.querySelectorAll("[data-icon]").forEach((el) => (el.innerHTML = icon(el.dataset.icon)));
document.querySelectorAll("[data-wordmark]").forEach((el) => (el.innerHTML = wordmark(el.dataset.wordmark || "OS")));
