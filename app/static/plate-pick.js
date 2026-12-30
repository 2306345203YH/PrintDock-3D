// The top view and the instance mask share a camera in Bambu Studio.
// Never infer a hit from the order of the images or from object names.
function canvas(width, height) {
  const element = document.createElement("canvas");
  element.width = width;
  element.height = height;
  return element.getContext("2d");
}

async function fetchLayer(url, kind, signal) {
  const response = await fetch(url + "/" + kind, { signal });
  if (!response.ok) throw new Error("无法读取俯视图，请从零件列表选择。");
  if (kind === "index") return response.json();
  const blob = await response.blob();
  return createImageBitmap(blob, { colorSpaceConversion: "none", premultiplyAlpha: "none" });
}

export async function mount(container, url, onPick, signal) {
  const entries = await fetchLayer(url, "index", signal);
  if (!entries || signal.aborted) return null;
  const top = await fetchLayer(url, "top", signal);
  try {
    const mask = await fetchLayer(url, "pick", signal);
    try {
      if (signal.aborted || top.width !== mask.width || top.height !== mask.height) return null;
      return draw(container, top, mask, entries, onPick, signal);
    } finally {
      mask.close();
    }
  } finally {
    top.close();
  }
}

function draw(container, top, mask, entries, onPick, signal) {
  const { width, height } = top;
  const image = canvas(width, height);
  image.drawImage(mask, 0, 0);
  const pixels = image.getImageData(0, 0, width, height).data;
  image.clearRect(0, 0, width, height);
  image.drawImage(top, 0, 0);
  const original = image.getImageData(0, 0, width, height);
  const colors = new Map(entries);
  const objects = [...new Set(colors.values())];
  const bounds = new Map();
  let left = width, right = 0, upper = height, lower = 0;
  const key = i => pixels[i] | pixels[i + 1] << 8 | pixels[i + 2] << 16;
  for (let i = 0; i < pixels.length; i += 4) {
    if (!pixels[i + 3]) continue;
    const color = key(i);
    if (!colors.has(color) || pixels[i + 3] !== 255 || !original.data[i + 3]) return null;
    const x = i / 4 % width, y = Math.floor(i / 4 / width);
    if (!bounds.has(color)) bounds.set(color, { x, y, x2: x, y2: y });
    const box = bounds.get(color);
    box.x = Math.min(box.x, x);
    box.x2 = Math.max(box.x2, x);
    box.y2 = y;
    left = Math.min(left, x);
    right = Math.max(right, x);
    upper = Math.min(upper, y);
    lower = y;
  }
  if (!bounds.size || bounds.size !== colors.size) return null;

  // Crop empty bed margins, preserving aspect ratio even on very sparse plates.
  const scale = 216 / Math.max(right - left + 1, (lower - upper + 1) * 0.85);
  const viewHeight = Math.max(152, Math.ceil((lower - upper + 1) * scale + 40));
  const dx = (256 - (left + right + 1) * scale) / 2;
  const dy = (viewHeight - (upper + lower + 1) * scale) / 2;
  const view = canvas(768, viewHeight * 3);
  view.scale(3, 3);
  const panel = view.canvas;
  panel.style.cssText = "display:block;width:100%;height:auto;border-radius:10px;background:#f4f7fd;touch-action:manipulation";
  panel.setAttribute("aria-hidden", "true");
  const badges = [];
  // Use the same object numbering as the list. Leave crowded pieces unobstructed.
  const footprints = [...bounds];
  for (const [color, box] of footprints) {
    if (bounds.size > 64) break;
    const id = colors.get(color);
    const cx = dx + (box.x + box.x2 + 1) * scale / 2;
    const cy = dy + (box.y + box.y2 + 1) * scale / 2;
    const w = (box.x2 - box.x + 1) * scale, h = (box.y2 - box.y + 1) * scale;
    const places = Math.min(w, h) >= 32 ? [[cx, cy]] :
      [[cx, cy + h / 2 + 15], [cx, cy - h / 2 - 15], [cx + w / 2 + 15, cy], [cx - w / 2 - 15, cy]];
    const point = places.find(([x,y]) => x >= 11 && x <= 245 && y >= 11 && y <= viewHeight - 11
      && !badges.some(b => Math.hypot(b.x - x, b.y - y) < 23)
      && !footprints.some(([other, b]) => other !== color
        && x > dx + b.x * scale - 10 && x < dx + b.x2 * scale + 10
        && y > dy + b.y * scale - 10 && y < dy + b.y2 * scale + 10));
    if (point) badges.push({ id, x: point[0], y: point[1], cx, cy, n: objects.indexOf(id) + 1 });
  }

  const painted = image.createImageData(width, height);
  let previous;
  function setSelected(ids) {
    const active = new Set(ids);
    if (previous?.size === active.size && ids.every(id => previous.has(id))) return;
    previous = active;
    painted.data.set(original.data);
    if (active.size) {
      for (let i = 0; i < pixels.length; i += 4) {
        if (!pixels[i + 3] || !active.has(colors.get(key(i)))) continue;
        painted.data[i] = original.data[i] * .25 + 18;
        painted.data[i + 1] = original.data[i + 1] * .25 + 77;
        painted.data[i + 2] = original.data[i + 2] * .25 + 187;
      }
    }
    image.putImageData(painted, 0, 0);
    view.clearRect(0, 0, 256, viewHeight);
    view.drawImage(image.canvas, dx, dy, width * scale, height * scale);
    view.textAlign = "center";
    view.textBaseline = "middle";
    view.font = "bold 13px Segoe UI, sans-serif";
    view.lineWidth = 1.25;
    for (const {id, n, x, y, cx, cy} of badges) {
      const chosen = active.has(id);
      view.strokeStyle = chosen ? "#1f5ce1" : "#8397b6";
      view.beginPath(); view.moveTo(cx, cy); view.lineTo(x, y); view.stroke();
      view.beginPath(); view.arc(x, y, 10, 0, 2 * Math.PI);
      view.fillStyle = chosen ? "#1f5ce1" : "#fff";
      view.fill(); view.stroke();
      view.fillStyle = chosen ? "#fff" : "#162443";
      view.fillText(n, x, y, 16);
    }
  }

  function hit(event) {
    const rect = panel.getBoundingClientRect();
    const x = (event.clientX - rect.left) * 256 / rect.width;
    const y = (event.clientY - rect.top) * viewHeight / rect.height;
    const badge = badges.find(b => Math.hypot(x - b.x, y - b.y) <= 10);
    if (badge) return badge.id;
    const u = Math.floor((x - dx) / scale), v = Math.floor((y - dy) / scale);
    if (u < 0 || u >= width || v < 0 || v >= height) return;
    const i = (v * width + u) * 4;
    if (pixels[i + 3]) return colors.get(key(i));
  }
  panel.addEventListener("pointermove", event => {
    panel.style.cursor = hit(event) ? "pointer" : "default";
  }, { signal });
  panel.addEventListener("click", event => {
    const id = hit(event);
    if (id) onPick(id);
  }, { signal });
  container.replaceChildren(panel);
  setSelected([]);
  if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
    panel.animate([{ opacity: 0, transform: "scale(.98)" }, {opacity: 1, transform: "scale(1)"}], { duration: 165, easing: "ease-out" });
  }
  return setSelected;
}
