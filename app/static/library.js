const libraryUrl = "/api/library";
const libraryDialog = $("#libraryDialog");
const parameters = [
  ["layer_height", "层高", "mm", 0.04, 0.6, 0.001],
  ["wall_loops", "墙层数", "层", 1, 20, 1],
  ["sparse_infill_density", "填充密度", "%", 0, 100, 1],
  ["nozzle_temperature", "常规层喷嘴温度", "°C", 150, 320, 1],
  ["filament_flow_ratio", "流量比例", "", 0.8, 1.2, 0.001],
  ["filament_max_volumetric_speed", "最大体积流量", "mm³/s", 1, 60, 0.001]
];
let library;
let currentFile;
let lastJobId;
let pending = false;
let revision = 0;
let plateRequest;
let chosenParts;
let selectionReady;

const filePath = id => libraryUrl + "/files/" + encodeURIComponent(id);
const jobPath = id => libraryUrl + "/jobs/" + encodeURIComponent(id);
const fileSize = bytes => bytes >= 1048576 ? (bytes / 1048576).toFixed(1) + " MB" : Math.ceil(bytes / 1024) + " KB";
const localTime = value => new Date(value).toLocaleString("zh-CN", { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
const post = (url, body) => api(url, { method: "POST", body: JSON.stringify(body) });
const warning = text => text ? `<p class="warning">${icon("circle-alert")}${esc(text)}</p>` : "";
const profile = file => [file.machine, file.nozzle && file.nozzle + " mm", file.material].filter(Boolean).map(esc).join(" · ");
const download = (path, label) => `<a class="button button-secondary" href="${path}/download" download>${icon("download")}${label}</a>`;
const U1 = "Snapmaker U1";
const KX = "Anycubic Kobra X";
const isKxJob = job => job.kx === true || job.machine === KX;
const U1_BEDS = new Map([
  ["Textured PEI Plate", "纹理 PEI 钢板"],
  ["High Temp Plate", "光面 PEI 钢板"],
  ["Graphic Effect Plate", "图案效果板"]
]);

function bedChoice(id, current) {
  const selected = current == null ? "Textured PEI Plate" : current;
  const options = library.u1_beds.map(bed => {
    if (!U1_BEDS.has(bed)) throw new Error("无法识别 U1 打印板，请刷新网页。");
    return `<option value="${esc(bed)}" ${bed === selected ? "selected" : ""}>${U1_BEDS.get(bed)}</option>`;
  });
  if (!library.u1_beds.includes(selected)) options.unshift('<option value="">请按实物选择打印板</option>');
  return `<label class="bed-choice">U1 打印板<select id="${id}" required>${options.join("")}</select>
    <small>请按实物选板。此处显示切片设置，未检测机身装板。</small></label>`;
}

function bedDetails(job) {
  if (job.machine !== U1 && !isKxJob(job) && !job.bed_type) return "";
  const info = [job.bed_type ? U1_BEDS.get(job.bed_type) || job.bed_type : "历史任务未记录板型"];
  if (job.first_layer_bed_temp != null) info.push(`首层热床 ${job.first_layer_bed_temp} °C`);
  if (job.first_layer_height != null) info.push(`首层高度 ${job.first_layer_height} mm`);
  return `<p class="bed-details">切片设定 · ${info.map(esc).join(" · ")}</p>`;
}

function preview(id, plate) {
  if (!plate?.thumbnail) return icon("box");
  return `<img loading="lazy" alt="" src="${filePath(id)}/plates/${plate.number}.png">`;
}

function showDialog(title, content) {
  libraryDialog.innerHTML = `
    <div class="modal-header"><h2 id="libraryDialogTitle">${esc(title)}</h2>
      <button class="icon-button" data-close aria-label="关闭">${icon("x")}</button>
    </div>
    <div class="modal-content">${content}<div class="form-error" role="alert"></div></div>`;
  libraryDialog.showModal();
}

async function loadLibrary(selectId = currentFile?.id) {
  const request = ++revision;
  try {
    const data = await api(libraryUrl);
    if (request !== revision) return;
    const previous = library;
    library = data;
    const choice = library.files.find(f => f.id === selectId) || library.files[0];
    if (!currentFile || choice?.id !== currentFile.id) selectFile(choice);
    else {
      renderFiles();
      if (currentFile.editable && JSON.stringify(previous.presets) !== JSON.stringify(data.presets)) {
        renderPresets($("#presetId").value);
      }
    }
    $("#jobList").innerHTML = library.jobs.length ? library.jobs.map(jobCard).join("") : `
      <div class="empty-state">
        <div class="empty-graphic">${icon("history")}</div>
        <h3>暂无任务</h3><p>在工作台生成工程或切片后，可从这里查看参数、下载或再次打开</p>
        <button class="button button-secondary" data-go="library">打开工作台</button>
      </div>`;
    const result = library.jobs.find(j => j.id === lastJobId);
    if (result) $("#buildResult").innerHTML = jobCard(result);
  } catch (error) {
    toast(error.message, "error");
  }
}

function renderFiles() {
  const query = $("#fileSearch").value.trim().toLowerCase();
  $("#fileCount").textContent = library.files.length;
  const filtered = library.files.filter(f => f.name.toLowerCase().includes(query));
  $("#fileList").innerHTML = filtered.length ? filtered.map(file => `
    <button class="file-item" data-file="${esc(file.id)}" aria-pressed="${file.id === currentFile.id}">
      <span class="thumbnail">${preview(file.id, file.plates[0])}</span>
      <span><strong>${esc(file.name)}</strong><small>${({ studio: "Studio", upload: "上传", generated: "新工程", cloud: "拓竹云", mesh:"模型转工程" })[file.source]} · ${file.plates.length} 盘 · ${fileSize(file.size)}</small></span>
    </button>`).join("") : `<p class="muted">${query ? "没有匹配的文件" : "暂无文件"}</p>`;
}

function selectFile(file) {
  plateRequest?.abort();
  currentFile = file;
  renderFiles();
  lastJobId = null;
  $("#buildResult").replaceChildren();
  const editor = $("#projectEditor");
  if (!file) {
    editor.innerHTML = `<button class="empty-state drop-area" data-upload>
      <span class="empty-graphic">${icon("file-box")}</span><strong>上传 3MF 或 STL</strong>
      <span>拖放文件到这里，或点击选择文件</span>
      <small>仅使用可信来源的文件，原件保存在本机</small></button>`;
    return;
  }
  const original = file.machine !== U1 && file.machine !== KX;
  const target = file.machine === KX ? "kx" : file.machine === U1 ? "u1" :
    library.studio ? "original" : library.u1_slicer ? "u1" : library.kx_slicer ? "kx" : "original";
  editor.innerHTML = `<div class="editor-head">
      <div><h2>${esc(file.name)}</h2><p>${profile(file)}</p></div>
      <div class="button-row">${download(filePath(file.id), file.source === "mesh" ? "转换工程" : "原件")}</div>
    </div>
    ${warning(file.warning)}
    ${file.source === "mesh" ? '<p class="form-hint">已按 A1、0.4 mm 喷嘴、PLA 和纹理 PEI 板建立工程。请按实机选择设备，核对材料和支撑。</p>' : ""}
    <h3>选择打印盘</h3>
    <div class="plates">${file.plates.map(plate => `
      <button class="plate" data-plate="${plate.number}" aria-pressed="false">
        <span class="plate-preview">${preview(file.id, plate)}</span>
        <strong>第 ${plate.number} 盘</strong><small>${plate.objects.length ? plate.objects.length + " 项" : "空盘"}${plate.name ? " · " + esc(plate.name) : ""}</small>
      </button>`).join("")}</div>
    ${!file.editable ? '<p class="muted">该文件仅支持预览和下载，请选择包含模型和参数的完整 3MF 工程。</p>' : `
    <form id="buildForm">
      <label class="slice-target">选择在线设备
        <select id="preferredPrinter"><option value="">先切片，稍后选择设备</option></select>
      </label>
      <p class="form-hint" id="preferredHint" hidden></p>
      <section id="partPicker" aria-label="零件和新盘数量"></section>
      <label class="slice-target">切片机型
        <select id="sliceTarget">
          ${original ? `<option value="original">原机型 · ${esc(file.machine)}</option>` : ""}
          <option value="u1" ${target === "u1" ? "selected" : ""} ${library.u1_slicer ? "" : "disabled"}>快造 U1${library.u1_slicer ? "" : " · 切片器未就绪"}</option>
          <option value="kx" ${target === "kx" ? "selected" : ""} ${library.kx_slicer ? "" : "disabled"}>纵维立方 KX · Kobra X${library.kx_slicer ? "" : " · 切片器未就绪"}</option>
        </select>
      </label>
      <p class="form-hint" id="bambuHint" hidden>重新排盘并使用目标机型标准工艺、0.4 mm 喷嘴和纹理 PEI 板。仅限单耗材 PLA 或 PETG，切片后请复核支撑和排布。</p>
      ${library.u1_slicer ? bedChoice("u1BedType", file.machine === U1 ? file.bed_type : null) : ""}
      <p class="form-hint" id="u1Hint" hidden>将用快造 U1 参数重新切片，不套用原机型的预设。核对喷头和耗材后才能发送。</p>
      <p class="form-hint" id="kxHint" hidden>按 0.4 mm 硬化钢喷嘴、纹理 PEI 板和 KX 耗材参数重新切片。支持 PLA、PETG 和单色外置 TPU 95A。可下载 G-code，或核对设备、盘面和料槽后发送打印。</p>
      <div id="sourceSettings">
      <div class="preset-heading">
        <label>工艺与耗材<select id="presetId"></select></label>
        <button type="button" id="editPreset" class="button button-secondary">${icon("sliders-horizontal")}编辑</button>
        <button type="button" data-preset="new" class="button button-secondary">${icon("plus")}新建预设</button>
      </div>
      <div id="parameterList"></div>
      <p class="muted">耗材参数仅应用于第 1 槽。请使用可信工程，打印前复核切片。</p>
      </div>
      <p id="slicerIssue" class="warning" hidden></p>
      <details class="quick-tune">
        <summary>${icon("sliders-horizontal")}本次微调<span>不保存为预设</span></summary>
        <div>${parameters.map(([key,label,unit,min,max,step]) => `<label>${label} ${unit}
          <input name="${key}" type="number" inputmode="decimal" placeholder="沿用" min="${min}" max="${max}" step="${step}"></label>`).join("")}</div>
        <p class="muted">留空沿用切片配置。耗材参数只修改第一种耗材。</p>
      </details>
      <div class="build-actions">
        <button class="button button-secondary" type="submit" value="project">${icon("file-box")}生成新工程</button>
        <button class="button button-primary" type="submit" value="slice">${icon("layers")}切片并选择打印机</button>
      </div>
    </form>`}`;
  if (file.plates.length) choosePlate((file.plates.find(p => p.objects.length) || file.plates[0]).number);
  if (file.editable) {
    refreshModelPrinters();
    $("#preferredPrinter").onchange = event => {
      const printer = state.dashboard.printers.find(p => p.id === event.target.value);
      $("#preferredHint").hidden = !printer;
      if (!printer) return;
      $("#sliceTarget").value = printer.model === U1 ? "u1" : printer.model === KX ? "kx" :
        printer.model === file.machine ? "original" : printer.model;
      $("#preferredHint").textContent = printer.availability === "ready" ? "发送前会重新检查设备和盘面。" : printer.availability_reason;
      lastJobId = null;
      $("#buildResult").replaceChildren();
      updateSliceTarget();
    };
    $("#sliceTarget").onchange = () => {
      $("#preferredPrinter").value = "";
      $("#preferredHint").hidden = true;
      lastJobId = null;
      $("#buildResult").replaceChildren();
      updateSliceTarget();
    };
    renderPresets();
    $("#presetId").onchange = renderParameters;
    $("#buildForm").onsubmit = build;
  }
}

function refreshModelPrinters() {
  const choice = $("#preferredPrinter");
  if (!choice || !currentFile) return;
  const online = state.dashboard.printers.filter(p => availability(p) !== "offline");
  const target = $("#sliceTarget");
  for (const p of online) {
    if (p.model === currentFile.machine || !library.bambu_targets?.includes(p.model)) continue;
    if (![...target.options].some(option => option.value === p.model)) {
      target.add(new Option(p.model + " · 0.4 mm", p.model));
    }
  }
  const choices = online.map(p => {
    const supported = p.model === currentFile.machine || p.model === U1 || p.model === KX || library.bambu_targets?.includes(p.model);
    const status = supported ? fleetLabels[p.availability] : "需同机型工程";
    return `<option value="${esc(p.id)}" ${supported ? "" : "disabled"}>${esc(p.name)} · ${esc(p.model)} · ${esc(p.serial_masked)} · ${status}</option>`;
  }).join("");
  if (choice.dataset.devices === choices) return;
  const previous = choice.value;
  choice.dataset.devices = choices;
  choice.innerHTML = '<option value="">先切片，稍后选择设备</option>' + choices;
  if (!previous) return;
  const device = online.find(p => p.id === previous);
  if (device) choice.value = previous;
  else choice.value = "";
  $("#preferredHint").hidden = false;
  $("#preferredHint").textContent = !device ? "原设备已离线，保留切片机型，请重新选机。" :
    device.availability === "ready" ? "发送前会重新检查设备和盘面。" : device.availability_reason;
}
window.addEventListener("printdock:dashboard",refreshModelPrinters);

function updateSliceTarget() {
  const target = $("#sliceTarget").value;
  const u1 = target === "u1", kx = target === "kx";
  const converted = !u1 && !kx && target !== "original";
  const ready = kx ? library.kx_slicer : u1 ? library.u1_slicer : library.studio;
  const bed = $("#u1BedType");
  if (bed) {
    bed.disabled = !u1;
    bed.closest("label").hidden = !u1;
  }
  $("#sourceSettings").hidden = converted || (u1 && currentFile.machine !== U1) || (kx && currentFile.machine !== KX);
  $("#bambuHint").hidden = !converted;
  $("#u1Hint").hidden = !u1 || currentFile.machine === U1;
  $("#kxHint").hidden = !kx;
  $("#slicerIssue").hidden = ready;
  $("#slicerIssue").textContent = kx ? "本机未配置纵维立方 KX 切片器。" : u1 ? "本机未配置快造 U1 切片器。" : "本机未配置原机型切片器。";
  $('.build-actions [value="project"]').hidden = u1 || kx || converted;
  $('.build-actions [value="slice"]').innerHTML = icon("layers") + (kx
    ? (chosenParts ? "生成 KX 新盘切片" : "生成 KX 切片")
    : (chosenParts ? "新盘切片并选机" : "切片并选择打印机"));
  for (const button of $$(".build-actions button")) {
    button.disabled = button.hidden || !ready || !selectionReady;
  }
}

function choosePlate(number) {
  if ($('.plate[aria-pressed="true"]')?.dataset.plate === String(number)) return;
  plateRequest?.abort();
  plateRequest = new AbortController();
  $$(".plate").forEach(button => button.setAttribute("aria-pressed", Number(button.dataset.plate) === number));
  if (!currentFile.editable) return;
  const plate = currentFile.plates.find(p => p.number === number);
  partPicker($("#partPicker"), plate, currentFile.id, plateRequest.signal, (ready, custom, parts) => {
    if (lastJobId) {
      lastJobId = null;
      $("#buildResult").replaceChildren();
    }
    selectionReady = ready;
    chosenParts = custom ? parts : null;
    $('.build-actions [value="project"]').innerHTML = icon("file-box") + (custom ? "只生成新盘" : "生成新工程");
    updateSliceTarget();
  });
}

function renderPresets(id) {
  $("#presetId").innerHTML = '<option value="">使用工程原参数</option>' + library.presets.map(preset => {
    const checkMaterial = parameters.slice(3).some(([key]) => preset.settings[key] != null);
    const compatible = currentFile.machine === preset.machine && currentFile.nozzle === preset.nozzle
      && (!checkMaterial || currentFile.material === preset.material);
    return `<option value="${esc(preset.id)}" ${compatible ? "" : "disabled"}>${esc(preset.name)}${compatible ? "" : " · 不兼容 " + profile(preset)}</option>`;
  }).join("");
  if (id && Array.from($("#presetId").options).some(option => option.value === id && !option.disabled)) $("#presetId").value = id;
  renderParameters();
}

function settingsGrid(settings) {
  return `<dl class="parameter-list">${parameters.map(([key, label, unit]) =>
    `<div><dt>${label}</dt><dd>${settings[key] == null ? "—" : esc(settings[key]) + " " + unit}</dd></div>`).join("")}</dl>`;
}

function selectedPreset() {
  return library.presets.find(p => p.id === $("#presetId").value);
}

function renderParameters() {
  const preset = selectedPreset();
  $("#editPreset").hidden = !preset;
  const settings = { ...currentFile.settings };
  if (preset) for (const [key, value] of Object.entries(preset.settings)) {
    if (value != null) settings[key] = value;
  }
  $("#parameterList").innerHTML = settingsGrid(settings);
}

function editPreset(existing) {
  const preset = selectedPreset();
  const values = preset ? preset.settings : currentFile.settings;
  showDialog(existing ? "编辑预设" : "新建预设", `
    <form id="presetForm">
      <label>预设名称<input name="name" required maxlength="50" placeholder="例如 PLA 精细打印" value="${existing ? esc(preset.name) : ""}"></label>
      <p class="muted">${profile(existing ? preset : currentFile)} · 留空的参数沿用目标工程值</p>
      <div class="two-col">${parameters.map(([key, label, unit, min, max, step], index) => `
        ${index % 3 === 0 ? `<h3>${index ? "耗材 · 第 1 槽" : "打印工艺"}</h3>` : ""}
        <label>${label} ${unit}<input name="${key}" type="number" inputmode="decimal" min="${min}" max="${max}" step="${step}" placeholder="${min} – ${max}" ${values[key] == null ? "" : `value="${esc(values[key])}"`}></label>`).join("")}</div>
      <div class="modal-actions"><button type="button" data-close class="button button-secondary">取消</button>
        <button type="submit" class="button button-primary">${icon("save")}保存并应用</button></div>
    </form>`);
  $("#presetForm").onsubmit = event => {
    event.preventDefault();
    const fields = event.currentTarget.elements;
    const settings = {};
    for (const [key] of parameters) settings[key] = fields[key].value === "" ? null : fields[key].valueAsNumber;
    const payload = { name: fields.namedItem("name").value.trim(), file_id: currentFile.id, settings };
    runTask("保存预设", async () => {
      const saved = await api(libraryUrl + "/presets" + (existing ? "/" + encodeURIComponent(preset.id) : ""), {
        method: existing ? "PUT" : "POST", body: JSON.stringify(payload)
      });
      library.presets = [saved, ...library.presets.filter(p => p.id !== saved.id)];
      renderPresets(saved.id);
      libraryDialog.close();
      toast("预设已保存，将在生成时应用", "success");
    });
  };
}

function jobInfo(job) {
  const objects = library.files.find(file => file.id === job.file_id)?.plates.find(p => p.number === job.plate)?.objects;
  function partLabel(item) {
    const parent = item.id.split(":")[0];
    const i = objects?.findIndex(o => o.id === parent);
    if (i == null || i < 0) return `${item.name} × ${item.copies}`;
    const j = objects[i].parts?.findIndex(p => p.id === item.id);
    const label = j >= 0 ? `${i + 1}.${j + 1}` : String(i + 1);
    return `${label} · ${item.name} × ${item.copies}`;
  }
  const selected = job.selections?.length
    ? job.selections.map(partLabel).join("、")
    : job.object_id ? `${job.object_name} × ${job.copies}` : "整盘";
  const parts = [job.machine, `第 ${job.plate} 盘`, selected];
  if (job.preset_name) parts.push(job.preset_name);
  else if (isKxJob(job)) parts.push("KX 参数");
  else if (job.machine === U1) parts.push("U1 参数");
  else if (job.bed_type) parts.push("目标机型参数");
  else if (!job.overrides) parts.push("工程原参数");
  if (job.overrides) parts.push(...parameters.filter(([key]) => key in job.overrides)
    .map(([key,label,unit]) => label + " " + job.settings[key] + " " + unit));
  if (isKxJob(job) && job.print_material) parts.push(job.print_material);
  if (job.seconds != null) parts.push("预计 " + Math.ceil(job.seconds / 60) + " 分钟");
  if (job.grams != null) parts.push(Number(job.grams.toFixed(2)) + "\u00a0g");
  if (job.printer_name) parts.push(job.printer_name);
  return parts.map(esc).join(" · ");
}

function jobPreview(job, output) {
  if (output?.plates[0]?.thumbnail || job.object_id || job.selections?.length) return preview(job.output_id, output?.plates[0]);
  const original = library.files.find(f => f.id === job.file_id);
  const plate = original?.plates.find(p => p.number === job.plate);
  return plate?.thumbnail ? `<img alt="原盘示意图" src="${filePath(job.file_id)}/plates/${job.plate}.png">` : icon("box");
}

function jobNote(job) {
  if (job.warning && (isKxJob(job) || job.machine === U1 && job.printable)) return `<p class="muted">${esc(job.warning)}</p>`;
  return warning(job.warning);
}

function reviewButton(job) {
  return `<button type="button" class="button button-secondary" data-path-job="${esc(job.id)}">${icon("layers")}预览切片</button>`;
}

function kxDownload(job, primary = false) {
  return `<a class="button ${primary ? "button-primary" : "button-secondary"}" href="${jobPath(job.id)}/gcode" download>${icon("download")}下载 G-code</a>`;
}

function canResliceKx(job) {
  return library.kx_slicer && job.kx === true && job.machine === KX && job.status === "发送失败"
    && /^(?:Kobra X|KX) .+，未启动打印。?$/.test(job.error);
}

function jobCard(job) {
  if (job.storage) return `<article class="job-card">
    <div class="job-heading"><span class="thumbnail">${icon("printer")}</span>
      <div><h3>${esc(job.name)}</h3><small>${localTime(job.created_at)}</small></div>
      <span class="badge ${job.error ? "warn" : "good"}">${esc(job.status)}</span>
    </div><p>机内文件 · ${esc(job.printer_name)} · 第 ${esc(job.plate)} 盘</p>
    ${bedDetails(job)}${warning(job.error)}
  </article>`;
  const output = library.files.find(f => f.id === job.output_id);
  const kx = isKxJob(job);
  const sendable = job.sliced && job.status === "已切片" && (!kx || job.printable === true);
  const retry = canResliceKx(job);
  return `<article class="job-card">
    <div class="job-heading">
      <span class="thumbnail">${jobPreview(job, output)}</span>
      <div><h3>${esc(job.name)}</h3><small>${localTime(job.created_at)}</small></div>
      <span class="badge ${job.error ? "warn" : "good"}">${esc(job.status)}</span>
    </div>
    <p>${jobInfo(job)}</p>
    ${bedDetails(job)}${jobNote(job)}${warning(job.error)}
    <details><summary>参数快照</summary>${settingsGrid(job.settings)}</details>
    <div class="button-row">
      <button class="button button-secondary" data-file="${esc(job.output_id || job.file_id)}">${icon("box")}查看工程</button>
      ${output ? download(filePath(output.id), "工程") : ""}
      ${job.sliced && !kx ? download(jobPath(job.id), "切片") : ""}
      ${job.sliced ? reviewButton(job) : ""}
      ${kx && job.sliced ? kxDownload(job, !sendable && !retry) : ""}
      ${retry ? `<button class="button button-primary" data-reslice-kx="${esc(job.id)}">${icon("layers")}重新切片并选机</button>` : ""}
      ${job.machine === U1 && library.u1_slicer && ["发送失败", "已切片"].includes(job.status) ? `<button class="button button-secondary" data-reslice="${esc(job.id)}">${icon("layers")}重新切片</button>` : ""}
      ${sendable ? `<button class="button button-primary" data-print="${esc(job.id)}">${icon("printer")}发送打印</button>` : ""}
    </div>
  </article>`;
}

function swatch(color) {
  return /^#[0-9a-f]{6}([0-9a-f]{2})?$/i.test(color)
    ? `<i class="filament-color" style="background-color:${color.slice(0, 7)}" aria-hidden="true"></i>` : "";
}

function reviewReslice(job, toolMap = job.tools.slice().sort((a, b) => a.id - b.id).map(t => t.tool)) {
  showDialog("重新切片", `
    <h3>${esc(job.name)}</h3><p>${jobInfo(job)}</p>
    ${bedDetails(job)}
    <form id="resliceForm">
      ${bedChoice("resliceBed", job.bed_type)}
      <p>保留原盘、对象、份数、预设和喷头分配。生成新任务后需另行确认打印。</p>
      <div class="modal-actions">
        <button type="button" data-close class="button button-secondary">取消</button>
        <button type="submit" id="resliceSubmit" class="button button-primary">${icon("layers")}生成新切片</button>
      </div>
    </form>`);
  libraryDialog.scrollTop = 0;
  $("#resliceForm").onsubmit = event => {
    event.preventDefault();
    sliceForU1(job, toolMap, $("#resliceBed").value);
  };
}

function jobSelection(job) {
  return job.selections?.length ? { selections: job.selections.map(({id,copies}) => ({id,copies})) }
    : { object_id: job.object_id, copies: job.copies };
}

function sliceForU1(job, toolMap, bedType) {
  const payload = {
    plate: job.plate, ...jobSelection(job),
    preset_id: toolMap ? job.preset_id : null, slice: true, u1: true, bed_type: bedType
  };
  if (toolMap) payload.tool_map = toolMap;
  if (job.overrides) payload.overrides = job.overrides;
  return runTask("按 U1 参数重新切片，尚未发送", async () => {
    const next = await post(filePath(job.file_id) + "/build", payload);
    if (currentFile?.id === job.file_id) lastJobId = next.id;
    await loadLibrary();
    await confirmPrint(next);
  });
}

function slotName(slot) {
  return `AMS ${slot.ams_id + 1}-${slot.slot_id + 1}`;
}

function mappingRows(tools, printer, u1, kx = false) {
  return tools.map(tool => {
    let options;
    if (u1) {
      options = printer.heads.map(head =>
        `<option value="${head.tool}" ${head.tool === tool.tool ? "selected" : ""}
          ${head.ready && head.material === tool.material ? "" : "disabled"}>喷头 ${head.tool + 1} · ${head.material ? esc(head.material) : "未报材料"}</option>`).join("");
    } else if (kx) {
      options = '<option value="">选择 KX 料槽</option>' + printer.kx_slots
        .filter(s => s.material === tool.material)
        .map(s => `<option value="${s.index}">${esc(s.label)} · ${esc(s.color)}</option>`).join("");
    } else {
      const slots = printer.slots.filter(s => s.material === tool.material && swatch(s.color));
      const exact = slots.filter(s => s.color.toUpperCase() === tool.color?.toUpperCase());
      const unique = tools.filter(t => t.material === tool.material && t.color === tool.color).length === 1;
      options = '<option value="">选择同材质料槽</option>';
      if (tools.length === 1) options += `<option value="external" ${slots.length ? "" : "selected"}>外置料架</option>`;
      for (const slot of slots) {
        const selected = unique && exact.length === 1 && exact[0] === slot;
        options += `<option value="${printer.slots.indexOf(slot)}" ${selected ? "selected" : ""}>${slotName(slot)} · ${esc(slot.color)}</option>`;
      }
    }
    return `<div class="material-row">
      <div>${swatch(tool.color)}<span>耗材 ${esc(tool.id)} · ${esc(tool.material)}<small>${swatch(tool.color) ? esc(tool.color) : "未标注颜色"}</small></span></div>
      <div><span class="selected-color"></span><select required aria-label="耗材 ${esc(tool.id)} 对应${u1 ? "喷头" : "料槽"}">${options}</select></div>
    </div>`;
  }).join("");
}

function inspectBedAction(id) {
  return `<button type="button" class="mini-button" data-bed-camera="${esc(id)}" aria-haspopup="dialog">${icon("camera")}检查盘面</button>`;
}

window.addEventListener("printdock:dashboard", () => {
  const form = $("#printForm");
  if (!form || form.hidden || !libraryDialog.open || pending) return;
  const chooser = form.elements.printer_id;
  for (const option of Array.from(chooser.options)) {
    if (!option.value) continue;
    const p = state.dashboard.printers.find(item => item.id === option.value);
    if (p?.availability === "ready") continue;
    if (option.selected && chooser.onchange) {
      chooser.value = "";
      chooser.onchange();
      $("#sendStatus").textContent = p ? p.availability_reason + "，请刷新设备后重新选择。" : "目标设备已移除。";
    }
    option.remove();
  }
});

function configurePrint(job, tools, printers) {
  const u1 = job.machine === U1;
  const kx = isKxJob(job);
  const form = $("#printForm");
  const chooser = form.elements.printer_id;
  const consent = form.elements.confirm;
  const send = $("#sendPrint");
  let printer;

  function checkMapping() {
    const choices = $$(".material-row select", form);
    const selected = choices.map(select => select.value);
    const changed = u1 && selected.some((value, i) => Number(value) !== tools[i].tool);
    let issue = "";
    let differentColor = false;
    const slots = [];
    const kxSlots = [];
    const occupied = new Set();
    for (const [index, value] of selected.entries()) {
      const tool = tools[index];
      if (u1) {
        const head = printer.heads.find(h => String(h.tool) === value);
        choices[index].previousElementSibling.innerHTML = swatch(head?.color);
        if (!head?.ready || head.material !== tool.material) issue = `请为耗材 ${tool.id} 选择已装 ${tool.material} 的喷头。`;
        if (head?.color?.toUpperCase() !== tool.color.toUpperCase()) differentColor = true;
        if (occupied.has(value)) issue = "每种耗材需使用不同的物理喷头，请调整重复项。";
        occupied.add(value);
        continue;
      }
      const slot = kx ? printer.kx_slots.find(s => String(s.index) === value)
        : value !== "" && value !== "external" ? printer.slots[Number(value)] : null;
      choices[index].previousElementSibling.innerHTML = slot ? swatch(slot.color) : "";
      if (!kx && value === "external" && tools.length === 1) continue;
      if (!slot || slot.material !== tool.material || !swatch(slot.color)) {
        issue = `请为耗材 ${tool.id} 选择 ${tool.material} 料槽。`;
        continue;
      }
      const key = kx ? slot.index : slotName(slot);
      if (occupied.has(key)) issue = "不能重复使用同一个料槽。";
      occupied.add(key);
      if (slot.color.toUpperCase() !== tool.color?.toUpperCase()) differentColor = true;
      if (kx) kxSlots.push({ id: tool.id, index: slot.index, color: slot.color });
      else slots.push({ id: tool.id, ams_id: slot.ams_id, slot_id: slot.slot_id, color: slot.color });
    }
    if (!u1 && (kx || tools.length > 1)) {
      const supply = kx ? printer.kx_slots : printer.slots;
      const missing = tools.find(t => supply.filter(s => s.material === t.material && swatch(s.color)).length
        < tools.filter(other => other.material === t.material).length);
      if (missing) issue = `设备报告的 ${missing.material} 料槽不足。请核对 ${kx ? "KX" : "AMS"} 耗材后刷新设备。`;
    }
    $("#mappingNote").textContent = issue || (changed ? "喷头已调整，须重新切片后再确认。" :
      differentColor ? "设备上报的颜色与切片不一致，请核对实际装料。若选用替代色，成品将使用所选颜色。" : "");
    $("#safetyCheck").hidden = changed;
    consent.required = !changed;
    consent.disabled = !!issue;
    send.textContent = changed ? "按新喷头重新切片" : kx ? "确认发送打印" : "确认发送并打印";
    send.disabled = !!issue || (!changed && !consent.checked);
    return { changed, slots, kxSlots, toolMap: selected.map(Number) };
  }

  chooser.onchange = () => {
    printer = printers.find(p => p.id === chooser.value);
    consent.checked = false;
    $("#materialSetup").hidden = !printer;
    if (!printer) return;
    $("#reviewBed").dataset.bedCamera = printer.id;
    $("#slotList").innerHTML = u1 ? printer.heads.map(h =>
      `<span>${swatch(h.color)}喷头 ${h.tool + 1} · ${h.ready && h.material ? esc(h.material) : "未就绪"}</span>`).join("") : (kx ? printer.kx_slots : printer.slots).map(s =>
      `<span>${swatch(s.color)}${kx ? esc(s.label) : slotName(s)} · ${esc(s.material)}</span>`).join("");
    $("#mappingRows").innerHTML = mappingRows(tools, printer, u1, kx);
    checkMapping();
  };
  $("#mappingRows").onchange = () => { consent.checked = false; checkMapping(); };
  consent.onchange = checkMapping;
  form.onsubmit = event => {
    event.preventDefault();
    if (!printer || printer.id !== chooser.value || printer.model !== job.machine || printer.reason !== "") return;
    const { changed, slots, kxSlots, toolMap } = checkMapping();
    if (send.disabled) return;
    if (changed && !library.u1_beds.includes(job.bed_type)) return reviewReslice(job, toolMap);
    if (changed) return sliceForU1(job, toolMap, job.bed_type);
    if (!consent.checked) return;
    runTask("发送打印任务", async () => {
      send.disabled = true;
      try {
        const payload = { printer_id: printer.id, slots, confirm: true };
        if (kx) payload.kx_slots = kxSlots;
        const result = await post(jobPath(job.id) + "/print", payload);
        libraryDialog.close();
        toast(result.message, "success");
      } finally {
        await loadLibrary();
        await loadDashboard();
        if (libraryDialog.open) {
          form.hidden = true;
          $("#sendStatus").textContent = "请先核对设备状态，再刷新打印机列表。";
        }
      }
    });
  };
}

window.addEventListener("printdock:bed-confirmed", event => {
  const review = $("#printReview", libraryDialog);
  if (libraryDialog.open && review && !pending) {
    const job = library.jobs.find(item => item.id === review.dataset.job);
    if (job) confirmPrint(job, event.detail);
  }
});

async function confirmPrint(job, confirmedPrinter, preferred) {
  const kx = isKxJob(job);
  if (kx && !job.printable) return;
  const u1 = job.machine === U1;
  const output = library.files.find(f => f.id === job.output_id);
  showDialog("发送打印", `
    <div id="printReview" data-job="${esc(job.id)}">
      <div class="job-heading">
        <span class="thumbnail">${jobPreview(job, output)}</span>
        <div><h3>${esc(job.name)}</h3><small>${jobInfo(job)}</small></div>
      </div>
      ${bedDetails(job)}${jobNote(job)}
      ${kx ? `<div class="button-row">${reviewButton(job)}${kxDownload(job)}</div>` : reviewButton(job)}
      <details><summary>切片参数 · 喷嘴 ${esc([...new Set(job.nozzle.split(" / "))].join(" / "))} mm</summary>${settingsGrid(job.settings)}</details>
      <div class="target-heading"><h3>目标打印机</h3><button class="text-button" id="refreshTargets">${icon("refresh-cw")}刷新设备</button></div>
      <p id="sendStatus" role="status">正在读取设备和耗材，尚未发送任务。</p>
      <div id="targetOptions"></div>
      ${!u1 && !kx && library.u1_slicer ? `<div class="convert-action">
        <div>${bedChoice("convertBed")}<p>保留原盘、对象和份数，使用 U1 参数重新切片。</p></div>
        <button id="convertU1" class="button button-secondary">${icon("layers")}转为 U1 切片</button>
      </div>` : ""}
    </div>`);
  libraryDialog.scrollTop = 0;
  if ($("#convertU1")) $("#convertU1").onclick = () => {
    if ($("#convertBed").reportValidity()) sliceForU1(job, null, $("#convertBed").value);
  };
  const container = $("#targetOptions");
  const status = $("#sendStatus");
  $("#refreshTargets").onclick = () => runTask("刷新打印机", async () => {
    await loadLibrary();
    await confirmPrint(library.jobs.find(j => j.id === job.id), undefined, preferred);
  });
  if (!job.sliced || job.status !== "已切片") {
    status.textContent = `任务状态为“${job.status}”，不能重复发送。请核对打印机状态。`;
    return;
  }
  try {
    const targets = await api(jobPath(job.id) + "/targets");
    if (!libraryDialog.open || !container.isConnected) return;
    const tools = targets.tools.slice().sort((a, b) => a.id - b.id);
    if (kx) for (const p of targets.printers) {
      if (p.reason !== "") continue;
      const slots = p.kx_slots;
      if (p.availability !== "ready") p.reason = "设备还不可安排，请刷新状态。";
      else if (!Array.isArray(slots) || !slots.length || slots.some(s => !Number.isSafeInteger(s.index)
        || !s.label || !s.material || !swatch(s.color)) || new Set(slots.map(s => s.index)).size !== slots.length) {
        p.reason = "KX 料槽信息不完整，请核对耗材后刷新设备。";
      }
    }
    const available = targets.printers.filter(p => p.reason === "" && p.model === job.machine);
    const blocked = targets.printers.filter(p => !available.includes(p));
    container.innerHTML = blocked.map(p => `<div class="target-reason">
      <strong>${esc(p.name)}${p.name.includes(p.serial_masked) ? "" : " · " + esc(p.serial_masked)}</strong><small>${esc(p.reason || "机型与切片不匹配")}</small>
      ${kx && p.kx_slots?.length ? `<div class="button-row">${p.kx_slots.map(slot => `<span>${swatch(slot.color)} ${esc(slot.label)} · ${esc(slot.material)}</span>`).join("")}</div>` : ""}
      ${["occupied","checking","attention"].includes(p.availability) ? `<div class="bed-options">${inspectBedAction(p.id)}${manualBedAction(p.id,p.manual_check_id)}</div>` : ""}</div>`).join("");
    if (targets.warning || !job.printable) {
      status.textContent = targets.warning || "此切片不支持直接发送，请重新切片。";
      return;
    }
    if (!available.length) {
      status.textContent = blocked.some(p => p.manual_check_id)
        ? "摄像头无法确认整盘。请到机旁核实后，点「手动确认清盘」。"
        : `暂无可安排的 ${job.machine}。盘面检查通过后，请点「刷新设备」。`;
      return;
    }
    if (!tools.length || new Set(tools.map(t => t.id)).size !== tools.length || tools.some(t => !t.material)
        || (kx && tools.some(t => !Number.isSafeInteger(t.id) || t.id < 1))
        || (u1 && tools.some(t => !Number.isInteger(t.tool) || t.tool < 0 || t.tool > 3))) {
      status.textContent = "切片中的耗材或喷头信息不完整，请重新切片。";
      return;
    }
    status.textContent = "当前仅在网页核对设置，确认前不会发送打印任务。";
    container.insertAdjacentHTML("beforeend", `<form id="printForm">
      <select name="printer_id" aria-label="目标打印机" required><option value="">选择可用的打印机</option>
        ${available.map(p => `<option value="${esc(p.id)}">${esc(p.name)} · ${esc(p.model)} · ${esc(p.serial_masked)}</option>`).join("")}
      </select>
      <div id="materialSetup" hidden>
        <h3>${kx ? "切片耗材与 KX 料槽" : u1 ? "耗材与物理喷头" : "切片耗材与供料位置"}</h3>
        <div id="slotList"></div>
        <div id="mappingRows"></div>
        <p id="mappingNote" role="status"></p>
        <div id="safetyCheck">
          <button type="button" class="button button-secondary" id="reviewBed" aria-haspopup="dialog">${icon("camera")}检查盘面</button>
          <p>${kx ? "更换耗材后，请刷新设备并重新选择料槽。" : "自动调平，关闭流量校准与延时摄影。"}</p>
          <label class="consent"><input name="confirm" type="checkbox" required>${kx
            ? "已核对实机使用 0.4 mm 硬化钢喷嘴和纹理 PEI 板，确认每种耗材的料槽与颜色、盘面已清空且现场安全。"
            : `已核对${u1 ? "实际板型与切片设定、" : ""}切片来源、喷嘴、耗材位置与颜色，确认打印盘已清空且现场安全。`}</label>
        </div>
        <div class="modal-actions">
          <button class="button button-secondary" type="button" data-close>取消</button>
          <button class="button button-primary" id="sendPrint" type="submit" disabled>确认发送并打印</button>
        </div>
      </div>
    </form>`);
    configurePrint(job, tools, available);
    const selected = confirmedPrinter || preferred;
    if (available.some(p => p.id === selected)) {
      const chooser = $("#printForm").elements.printer_id;
      chooser.value = selected;
      chooser.onchange();
      status.textContent = confirmedPrinter ? "已手动确认清盘，请继续核对喷嘴、耗材和打印设置。" : "已选中指定设备，请核对盘面与耗材。";
    } else if (preferred) {
      status.textContent = "指定设备暂不可用，请检查其状态或手动选择其他设备。";
    }
  } catch (error) {
    status.textContent = error.message;
  }
}

async function runTask(label, work) {
  if (pending) return;
  pending = true;
  const inDialog = libraryDialog.open;
  const target = inDialog ? $(".form-error", libraryDialog) : $("#libraryStatus");
  const form = $("form", libraryDialog);
  const areas = inDialog ? [form || $(".modal-content", libraryDialog)] : [$("#projectSpace"), $("#fileList"), $("#jobList"), $("#libraryView .heading-actions")];
  for (const element of areas) element.inert = true;
  target.classList.remove("failed");
  target.textContent = "正在" + label + "…";
  if (inDialog) target.classList.add("busy");
  try {
    await work();
    target.textContent = "";
  } catch (error) {
    target.classList.add("failed");
    target.textContent = error.message;
    if (!inDialog || !libraryDialog.open) toast(error.message, "error");
  } finally {
    target.classList.remove("busy");
    for (const element of areas) element.inert = false;
    pending = false;
  }
}

function build(event) {
  event.preventDefault();
  if (!event.submitter || event.submitter.disabled || !selectionReady) return;
  const slice = event.submitter.value === "slice";
  const u1 = $("#sliceTarget").value === "u1";
  const kx = $("#sliceTarget").value === "kx";
  if (kx && (!slice || !library.kx_slicer)) return;
  const payload = {
    plate: Number($('.plate[aria-pressed="true"]').dataset.plate),
    ...(chosenParts ? {selections: chosenParts} : {object_id: null, copies: 1}),
    preset_id: $("#sourceSettings").hidden ? null : $("#presetId").value || null,
    slice, u1
  };
  if (u1) payload.bed_type = $("#u1BedType").value;
  if (kx) payload.kx = true;
  if (!kx && !u1 && $("#sliceTarget").value !== "original") payload.bambu_target = $("#sliceTarget").value;
  const overrides = {};
  for (const input of $$(".quick-tune input")) if (input.value !== "") overrides[input.name] = input.valueAsNumber;
  if (Object.keys(overrides).length) payload.overrides = overrides;
  lastJobId = null;
  $("#buildResult").replaceChildren();
  return buildFile(currentFile.id, payload, undefined, $("#preferredPrinter").value);
}

function buildFile(fileId, payload, previousId, preferred) {
  const { slice, kx } = payload;
  return runTask(kx ? "按纵维立方 KX 参数切片" : slice ? "在本机切片，完成后请选择打印机" : "生成新工程", async () => {
    const job = await post(filePath(fileId) + "/build", payload);
    if (!job.id || job.id === previousId) throw new Error("未收到新的任务编号，请检查任务历史。");
    if (currentFile?.id === fileId) lastJobId = job.id;
    await loadLibrary();
    if ($("#libraryView.active")) $("#buildResult").scrollIntoView({ block: "nearest" });
    if (slice) {
      const next = kx ? library.jobs.find(item => item.id === job.id) : job;
      if (!next) throw new Error("未读取到新切片，请刷新任务历史。");
      await confirmPrint(next, undefined, preferred);
    }
  });
}

function importFile(id, file) {
  runTask("导入工程", async () => {
    let data;
    if (file) {
      if (!/\.(3mf|stl)$/i.test(file.name)) throw new Error("请选择 3MF 或 STL 文件");
      if (file.size > 256 * 1024 * 1024) throw new Error("模型不能超过 256 MB");
      const body = new FormData();
      body.append("file", file);
      data = await api(libraryUrl + "/files", { method: "POST", body });
    } else {
      data = await post(libraryUrl + "/recent/" + encodeURIComponent(id));
      libraryDialog.close();
    }
    $("#fileSearch").value = "";
    await loadLibrary(data.id);
    toast("工程已导入文件库", "success");
  });
}

$("#fileSearch").oninput = () => { if (library) renderFiles(); };
function chooseProject() {
  if (androidApp) location.assign("/_app/pick");
  else $("#projectInput").click();
}
$("#uploadButton").onclick = chooseProject;
$("#projectInput").onchange = event => {
  const file = event.target.files[0];
  if (file) importFile(null, file);
  event.target.value = "";
};
$("#libraryView").ondragover = event => event.preventDefault();
$("#libraryView").ondrop = event => {
  event.preventDefault();
  if (event.dataTransfer.files.length !== 1) return toast("请一次上传一个模型", "error");
  importFile(null, event.dataTransfer.files[0]);
};
$("#recentButton").onclick = () => runTask("读取 Studio 最近项目", async () => {
  const recent = await api(libraryUrl + "/recent");
  showDialog("Studio 最近项目", recent.length ? `
    <p>选择可信的本机工程导入文件库</p>
    ${recent.map(f => `<button class="recent-item" data-recent="${esc(f.id)}">${icon("file-box")}<span>${esc(f.name)}</span><small>${fileSize(f.size)}</small>${icon("chevron-right")}</button>`).join("")}`
    : "<p>未找到可用的最近项目，请直接上传本机 3MF 文件。</p>");
});
libraryDialog.oncancel = event => {
  event.preventDefault();
  if (!pending) dismiss(libraryDialog, () => libraryDialog.close());
};
document.addEventListener("click", async event => {
  const button = event.target.closest("button");
  if (!button || pending) return;
  const data = button.dataset;
  if ("close" in data) dismiss(libraryDialog, () => libraryDialog.close());
  if ("upload" in data) chooseProject();
  if (data.recent) importFile(data.recent);
  if (data.cloudHistory) cloudHistory(data.cloudHistory);
  if (data.cloudFile) runTask("导入云端文件", async () => {
    const file = await post(data.cloudFile);
    libraryDialog.close();
    $("#fileSearch").value = "";
    await loadLibrary(file.id);
    location.hash = "library";
  });
  if (data.file) {
    selectFile(library.files.find(f => f.id === data.file));
    if (location.hash !== "#library") location.hash = "library";
    else if (matchMedia("(max-width: 820px)").matches) $("#projectEditor").scrollIntoView();
  }
  if (data.plate) choosePlate(Number(data.plate));
  if (data.preset || button.id === "editPreset") editPreset(button.id === "editPreset");
  if (data.print) confirmPrint(library.jobs.find(j => j.id === data.print));
  if (data.pathJob) {
    const job = library.jobs.find(j => j.id === data.pathJob);
    import("/static/toolpath.js").then(({openPreview}) => openPreview(null, job))
      .catch(error => toast(error.message, "error"));
  }
  if (data.reslice) reviewReslice(library.jobs.find(j => j.id === data.reslice));
  if (data.resliceKx) {
    const job = library.jobs.find(j => j.id === data.resliceKx);
    if (!job || !canResliceKx(job)) return;
    button.textContent = "正在重新切片…";
    await buildFile(job.file_id, {
      plate: job.plate, ...jobSelection(job), preset_id: job.preset_id, slice: true, kx: true, u1: false,
      ...(job.overrides ? {overrides: job.overrides} : {})
    }, job.id);
    if (button.isConnected) button.innerHTML = icon("layers") + "重新切片并选机";
  }
});

function cloudHistory(accountId) {
  const path = "/api/accounts/" + encodeURIComponent(accountId) + "/history";
  showDialog("云打印历史", '<div id="recentCloud"></div>');
  runTask("读取打印历史", async () => {
    const jobs = await api(path);
    $("#recentCloud").innerHTML = jobs.length ? `
      <p>最近 20 条记录。云端不一定保留原件，下载链接也可能过期。</p>
      ${jobs.map(item => `<button class="recent-item" ${item.can_import ? "" : "disabled"} data-cloud-file="${path}/${encodeURIComponent(item.id)}/import">
        ${icon("file-box")}
        <span>${esc(item.title)}<small>${esc(item.device)} · ${esc(item.start)}${item.plate ? " · 第 " + esc(item.plate) + " 盘" : ""}</small></span>
        <small>${item.can_import ? "导入" : "无文件"}</small>
      </button>`).join("")}` : "<p>该账号暂无可见的历史记录。</p>";
  });
}
