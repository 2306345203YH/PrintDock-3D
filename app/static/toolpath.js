import * as THREE from "./three-viewer.js";

const dialog = $("#toolpath");
const slider = $("#pathSlider");
const libraryChoice = $("#pathLibrary");
const stage = $("#pathScene");
const files = $("#pathFiles");
const ghost = $("#pathGhost");
let endpoint;
let request;
let libraryRequest;
let timer;
let viewer;
let path;
let liveStatus;
let follow;

function createViewer(points) {
  const canvas = document.createElement("canvas");
  // Android WebView's multisample line rasterizer can drop whole G-code segments.
  const antialias = !document.body.classList.contains("android-app");
  const context = canvas.getContext("webgl2", { antialias });
  if (!context) throw new Error("此浏览器不支持 WebGL 2，请启用硬件加速或更换浏览器。");
  const renderer = new THREE.WebGLRenderer({ canvas, context, antialias });
  stage.replaceChildren(canvas);
  renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
  renderer.setClearColor(0xf5f8fe);
  const scene = new THREE.Scene();
  const positions = new THREE.BufferAttribute(points, 3);
  const bounds = new THREE.Box3().setFromBufferAttribute(positions);
  const center = bounds.getCenter(new THREE.Vector3());
  const extent = bounds.getSize(new THREE.Vector3());
  const diameter = extent.length();
  const camera = new THREE.OrthographicCamera(-1, 1, 1, -1, 0.01, diameter * 10);
  camera.up.set(0, 0, 1);
  const controls = new THREE.OrbitControls(camera, canvas);
  controls.minZoom = 0.25;
  controls.maxZoom = 80;
  controls.maxPolarAngle = Math.PI / 2 - 0.001;
  controls.target.copy(center);

  const gridSize = Math.ceil(Math.max(extent.x, extent.y, 20) / 10) * 20;
  const grid = new THREE.GridHelper(gridSize, Math.min(50, gridSize / 10), 0xc4d1e6, 0xd7e1ef);
  grid.rotation.x = Math.PI / 2;
  grid.position.set(center.x, center.y, Math.min(0, bounds.min.z) - 0.02);
  scene.add(grid);

  // All ranges share one vertex buffer. Changing layers does not copy the job.
  function lines(color, opacity) {
    const geometry = new THREE.BufferGeometry();
    geometry.setAttribute("position", positions);
    geometry.setDrawRange(0, 0);
    const material = new THREE.LineBasicMaterial({ color, opacity, transparent: opacity < 1 });
    const line = new THREE.LineSegments(geometry, material);
    line.frustumCulled = false;
    scene.add(line);
    return line;
  }
  // Shade by the segment's XY direction so densely packed walls retain depth.
  const shades = new Uint8Array(points.length);
  for (let i = 0; i < points.length; i += 6) {
    const dx = points[i + 3] - points[i], dy = points[i + 4] - points[i + 1];
    const direction = (dx * 0.93 + dy * 0.37) ** 2 / Math.max(1e-8, dx * dx + dy * dy);
    const z = (points[i + 2] - bounds.min.z) / diameter;
    const light = 0.17 + 0.67 * direction + 0.15 * z;
    shades[i] = shades[i + 3] = 12 * light;
    shades[i + 1] = shades[i + 4] = 62 * light;
    shades[i + 2] = shades[i + 5] = 238 * light;
  }
  const lower = lines(0xffffff, 1);
  lower.geometry.setAttribute("color", new THREE.BufferAttribute(shades, 3, true));
  lower.material.vertexColors = true;
  const current = lines(0xde5d0a, 1);
  const upper = lines(0x8ba0bf, 0.18);
  let frame;
  let lastLayer, lastGhost;
  function draw() {
    if (!frame) frame = requestAnimationFrame(() => {
      frame = null;
      renderer.render(scene, camera);
    });
  }
  function resize() {
    const { clientWidth: w, clientHeight: h } = stage;
    if (!w || !h) return;
    const unit = diameter * 0.55 / Math.min(w, h);
    camera.left = -unit * w;
    camera.right = unit * w;
    camera.top = unit * h;
    camera.bottom = -unit * h;
    camera.updateProjectionMatrix();
    renderer.setSize(w, h, false);
    draw();
  }
  function reset() {
    camera.position.set(1.2, -1.5, 1.25).normalize().multiplyScalar(diameter * 3).add(center);
    controls.target.copy(center);
    camera.zoom = 1;
    controls.update();
    resize();
  }
  controls.addEventListener("change", draw);
  const observer = new ResizeObserver(resize);
  observer.observe(stage);
  reset();
  return {
    reset,
    show(layer, showUpper) {
      if (layer === lastLayer && showUpper === lastGhost) return;
      lastLayer = layer;
      lastGhost = showUpper;
      const { start, count } = layer;
      lower.geometry.setDrawRange(0, start * 2);
      current.geometry.setDrawRange(start * 2, count * 2);
      const stop = (start + count) * 2;
      upper.geometry.setDrawRange(stop, showUpper ? positions.count - stop : 0);
      draw();
    },
    dispose() {
      cancelAnimationFrame(frame);
      observer.disconnect();
      controls.dispose();
      for (const object of scene.children) {
        object.geometry.dispose();
        object.material.dispose();
      }
      renderer.dispose();
      renderer.forceContextLoss();
      canvas.remove();
    }
  };
}

function decode(buffer) {
  const headerSize = new DataView(buffer).getUint32(0, true);
  const data = JSON.parse(new TextDecoder().decode(new Uint8Array(buffer, 4, headerSize)));
  const points = new Float32Array(buffer, 4 + headerSize);
  const last = data.layers.at(-1);
  if (data.encoding !== "delta-um" || !last || !points.length || (last.start + last.count) * 6 !== points.length) {
    throw new Error("切片路径不完整，请检查文件。");
  }
  // Reuse the downloaded buffer for the final WebGL coordinates.
  const deltas = new Int32Array(buffer, points.byteOffset);
  const xyz = [0, 0, 0];
  for (let i = 0; i < points.length; i++) {
    xyz[i % 3] += deltas[i];
    points[i] = xyz[i % 3] / 1000;
  }
  return { data, points };
}

function clearPath() {
  clearTimeout(timer);
  request?.abort();
  viewer?.dispose();
  viewer = null;
  path = null;
  liveStatus = null;
  $("#pathTelemetry").hidden = true;
  $("#pathResult").hidden = true;
}

function message(text, failed = false) {
  const target = $("#pathMessage");
  target.textContent = text;
  target.classList.toggle("path-error", failed);
}

function alignmentIssue() {
  if (!liveStatus) return "暂时无法更新设备状态，仅可浏览切片。";
  if (!liveStatus.online) return "设备离线，仅可浏览切片。";
  if (liveStatus.total_layers > 0 && liveStatus.total_layers !== path.layers.length) {
    return `设备报告 ${liveStatus.total_layers} 层，切片有 ${path.layers.length} 层。层数不匹配，已停止跟随。`;
  }
  if (!liveStatus.key) return "设备未报告任务标识，仅可浏览切片。";
  if (!Number.isInteger(liveStatus.current_layer) || liveStatus.current_layer < 1 || liveStatus.current_layer > path.layers.length) {
    return "设备暂未报告有效层号，仅可浏览切片。";
  }
  return "";
}

function drawLayer() {
  const issue = path.review ? "" : alignmentIssue();
  const tracking = follow && !issue;
  if (tracking) slider.value = liveStatus.current_layer;
  const selected = path.layers[slider.valueAsNumber - 1];
  viewer.show(selected, ghost.checked);
  const active = $("#pathFollow");
  active.disabled = !!issue;
  active.setAttribute("aria-pressed", String(tracking));
  active.textContent = tracking ? "正在跟随" : "跟随设备";
  $("#pathCaption").textContent = `第 ${selected.number} / ${path.layers.length} 层 · Z ${Number(selected.z.toFixed(3))} mm`;
  $("#pathNote").textContent = issue || (selected.count === 0 ? "本层没有可显示的挤出路径。" : "");
  const names = tracking ? ["已打印", "当前层", "未打印"] : ["下方层", "浏览层", "上方层"];
  $("#pathLegend").innerHTML = names.slice(0, ghost.checked ? 3 : 2).map(label => `<span>${label}</span>`).join("");
  $("#pathStatus").textContent = path.review ? path.source === "storage" ? "机内切片预览" : "新盘预览" : telemetry();
}

function telemetry() {
  if (!liveStatus?.online) return liveStatus ? "设备离线" : "状态暂不可用";
  const label = { running:"打印中", prepare:"准备中", pause:"已暂停", paused:"已暂停", idle:"空闲", finish:"已完成", failed:"打印失败" }[liveStatus.state];
  const total = liveStatus.total_layers > 0 ? " / " + liveStatus.total_layers : "";
  const layer = liveStatus.current_layer > 0 ? ` · 第 ${liveStatus.current_layer}${total} 层` : "";
  const progress = Number.isFinite(liveStatus.progress) ? ` · ${Math.round(liveStatus.progress)}%` : "";
  return `${label || liveStatus.state}${layer}${progress}`;
}

function poll(signal, delay = 2500) {
  timer = setTimeout(async () => {
    if (signal.aborted) return;
    if (!document.hidden) {
      try {
        const update = await api(endpoint + "/status", { signal });
        if (signal.aborted) return;
        if (path && update.key && update.key !== path.key) {
          clearPath();
          message("设备任务已切换。请重新读取当前任务或关联对应切片。", true);
          files.open = true;
          return;
        }
        liveStatus = update;
      } catch (error) {
        if (signal.aborted) return;
        liveStatus = null;
      }
      if (viewer) drawLayer();
      else {
        $("#pathTelemetry").textContent = telemetry();
        $("#pathTelemetry").hidden = false;
      }
    }
    poll(signal);
  }, delay);
}

async function loadPath(source) {
  const plate = $("#pathPlate");
  const manual = source === "library" || source === "upload";
  if (manual && !plate.reportValidity()) return;
  clearPath();
  request = new AbortController();
  const { signal } = request;
  const options = { signal };
  if (source !== "review") poll(signal, 0);
  let url = endpoint;
  if (manual) {
    options.method = "POST";
    if (source === "library") {
      url += "/library/" + encodeURIComponent(libraryChoice.value);
    } else {
      options.body = new FormData();
      options.body.append("file", $("#pathInput").files[0]);
    }
    if (plate.value) url += "?plate=" + plate.valueAsNumber;
  }
  $("#pathWarning").textContent = "";
  $("#pathRetry").hidden = true;
  message(source === "device" ? "正在查找当前任务的切片，首次读取可能需要约一分钟。" : "正在解析切片路径…");
  try {
    const response = await fetch(url, options);
    if (!response.ok) {
      const body = await response.json();
      throw new Error(body.detail);
    }
    const buffer = await response.arrayBuffer();
    if (signal.aborted) return;
    const { data, points } = decode(buffer);
    path = data;
    liveStatus = data;
    follow = !data.review;
    slider.max = path.layers.length;
    slider.value = data.review ? path.layers.length : 1;
    const origin = { storage: "机内文件", device: "打印机", job: "PrintDock 任务", kx: "KX 本机归档", library: "文件库", upload: "本机上传", studio: "Studio 匹配副本" }[data.source];
    $("#pathOrigin").textContent = data.source === "kx" ? "按设备、任务文件名和总层数匹配本机归档，未校验机内文件内容。"
      : data.source === "studio" ? "按任务名、机型、盘号和层数匹配，设备未提供文件校验值。"
      : ["upload", "library"].includes(data.source) ? "切片由你手动选择，请核对文件和盘号是否与当前任务一致。" : "";
    const plateLabel = (source === "device" || data.source === "storage") && data.plate ? ` · 第 ${data.plate} 盘` : "";
    $("#pathSource").textContent = `${origin} · ${data.name}${plateLabel}`;
    files.open = false;
    $("#pathResult").hidden = false;
    viewer = createViewer(points);
    drawLayer();
    $("#pathTelemetry").hidden = true;
    message("");
    dialog.scrollTop = 0;
  } catch (error) {
    if (signal.aborted) return;
    viewer?.dispose();
    viewer = path = null;
    $("#pathResult").hidden = true;
    message(error.message, true);
    files.open = source !== "review";
    if (error.message.includes("多个切片")) {
      $("#pathRetry").hidden = source !== "upload";
      plate.focus();
    }
  }
}

async function loadChoices() {
  if (libraryRequest) return;
  libraryRequest = new AbortController();
  const { signal } = libraryRequest;
  try {
    const { files } = await api("/api/library", { signal });
    if (signal.aborted) return;
    const sorted = files.slice().sort((a,b) => Number(b.sliced) - Number(a.sliced));
    libraryChoice.options[0].textContent = sorted.length ? "选择含切片的工程" : "暂无文件";
    for (const file of sorted) {
      const label = file.sliced || file.name.toLowerCase().endsWith(".gcode.3mf") ? "已切片" : "工程";
      libraryChoice.add(new Option(`${label} · ${file.name}`, file.id));
    }
  } catch (error) {
    if (!signal.aborted) $("#pathWarning").textContent = error.message;
  }
}

export function openPreview(printer, job, storage) {
  if (dialog.open) return;
  endpoint = storage ? "/api/printers/" + encodeURIComponent(printer.id) + "/files/" + encodeURIComponent(storage.ticket) + "/toolpath?plate=" + storage.plate
    : job ? "/api/library/jobs/" + encodeURIComponent(job.id) + "/toolpath"
    : "/api/printers/" + encodeURIComponent(printer.id) + "/toolpath";
  $("#pathTitle").textContent = storage ? "机内切片预览" : job ? "新盘切片预览" : "3D 打印进度";
  $("#pathPrinter").textContent = job ? job.machine : printer.name;
  $("#pathFollow").hidden = files.hidden = !!(job || storage);
  libraryChoice.length = 1;
  libraryChoice.options[0].textContent = "正在读取文件库…";
  $("#pathSelect").disabled = true;
  $("#pathInput").value = "";
  $("#pathPlate").value = "";
  ghost.checked = false;
  files.open = false;
  dialog.showModal();
  loadPath(job || storage ? "review" : "device");
}

function closePreview() {
  dismiss(dialog, () => dialog.close());
}
dialog.oncancel = event => { event.preventDefault(); closePreview(); };
dialog.onclose = () => {
  clearPath();
  libraryRequest?.abort();
  libraryRequest = null;
  $("#pathInput").value = "";
};
$("#pathClose").onclick = closePreview;
$("#pathReset").onclick = () => viewer.reset();
slider.oninput = () => { follow = false; drawLayer(); };
ghost.onchange = drawLayer;
$("#pathFollow").onclick = () => { follow = !follow; drawLayer(); };
files.ontoggle = () => { if (files.open) loadChoices(); };
libraryChoice.onchange = () => { $("#pathSelect").disabled = !libraryChoice.value; };
$("#pathFetch").onclick = () => loadPath("device");
$("#pathRetry").onclick = () => loadPath("upload");
$("#pathUpload").onclick = () => {
  $("#pathRetry").hidden = true;
  $("#pathInput").value = "";
  $("#pathInput").click();
};
$("#pathInput").onchange = event => { if (event.target.files.length) loadPath("upload"); };
$("#pathSelect").onclick = () => loadPath("library");
