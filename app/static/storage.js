window.openStorage = function openStorage(printer) {
  if ($("#storageDialog")) return;
  const base = "/api/printers/" + encodeURIComponent(printer.id) + "/files";
  const u1 = printer.model === U1;
  const readOnly = printer.adapter === "anycubic";
  const dialog = document.createElement("dialog");
  dialog.id = "storageDialog";
  dialog.className = "modal";
  dialog.setAttribute("aria-labelledby", "storageTitle");
  dialog.innerHTML = `
    <div class="modal-header">
      <div><div class="eyebrow">${esc(printer.name)} · ${esc(printer.model)}</div><h2 id="storageTitle">机内文件</h2></div>
      <button class="icon-button" aria-label="关闭">${icon("x")}</button>
    </div>
    <div class="modal-content">
      <section class="storage-browser">
        <div class="storage-bar">
          <div class="search-box">${icon("search")}<input type="search" placeholder="搜索文件或目录" aria-label="搜索机内文件"></div>
          <select aria-label="排序方式"><option value="new">最新修改</option><option value="old">最早修改</option><option value="name">按文件名</option></select>
          <button class="icon-button" aria-label="刷新机内文件">${icon("refresh-cw")}</button>
        </div>
        <p role="status"></p><div class="storage-list"></div>
      </section>
      <section class="storage-detail" hidden>
        <button class="text-button" type="button">${icon("folder-open")}返回文件列表</button>
        <h3></h3><div class="storage-plates"></div><div class="storage-review"></div>
      </section>
      <div class="form-error" role="alert"></div>
    </div>`;
  const browser = $(".storage-browser", dialog);
  const search = $("input", browser);
  const sort = $("select", browser);
  const status = $("p", browser);
  const refresh = $("button", browser);
  const list = $(".storage-list", browser);
  const detail = $(".storage-detail", dialog);
  const back = $("button", detail);
  const plates = $(".storage-plates", detail);
  const review = $(".storage-review", detail);
  const error = $(".form-error", dialog);
  const close = $(".modal-header button", dialog);
  let files, request, selected, currentFile;

  function renderList() {
    if (!files) return;
    const query = search.value.trim().toLowerCase();
    const visible = files.filter(f => f.name.toLowerCase().includes(query));
    visible.sort((a, b) => {
      if (sort.value !== "name" && a.modified !== b.modified) {
        if (a.modified == null) return 1;
        if (b.modified == null) return -1;
        return sort.value === "new" ? b.modified - a.modified : a.modified - b.modified;
      }
      return a.name.localeCompare(b.name, "zh-CN", { numeric: true });
    });
    const internal = file => file.list_only;
    const hint = readOnly ? "选择文件查看缩略图和耗材" :
      visible.some(internal) ? "固件仅开放内置目录，请在机身重打或使用 U 盘" : "选择文件后可核对盘号和预览刀路";
    status.textContent = visible.length ? `${visible.length} 个文件 · ${hint}` :
      files.length ? "没有匹配的文件，请更换关键词。" : "设备上没有可读取的切片文件。";
    list.innerHTML = visible.map((file, index) => {
      const size = file.size == null ? "大小未知" : fileSize(file.size);
      const modified = file.modified == null ? "修改时间未知" : localTime(file.modified * 1000);
      const info = `<span class="thumbnail">${icon("file-box")}</span>
        <span><strong>${esc(file.name)}</strong><small>${size} · ${modified}</small></span>`;
      return internal(file) ? `<div class="file-item">${info}<span class="badge">仅目录</span></div>` :
        `<button class="file-item" data-index="${index}">${info}${icon("chevron-right")}</button>`;
    }).join("");
    list.onclick = event => {
      const button = event.target.closest("button");
      if (button) readFile(visible[button.dataset.index], button);
    };
  }

  async function loadFiles() {
    request = new AbortController();
    const { signal } = request;
    files = null;
    refresh.disabled = true;
    list.replaceChildren();
    error.textContent = "";
    status.textContent = "正在读取机内文件…";
    try {
      files = await api(base, { signal });
      if (!signal.aborted) renderList();
    } catch (e) {
      if (!signal.aborted) {
        status.textContent = "";
        error.textContent = prettyError(e);
      }
    } finally {
      refresh.disabled = false;
    }
  }

  async function readFile(file, button, plateNumber) {
    currentFile = file;
    selected = button;
    browser.hidden = true;
    detail.hidden = false;
    $("h3", detail).textContent = file.name;
    plates.textContent = "正在读取切片和设备状态，尚未发送打印…";
    review.replaceChildren();
    dialog.scrollTop = 0;
    back.focus();
    request = new AbortController();
    const { signal } = request;
    try {
      const data = await api(base + "/" + encodeURIComponent(file.key), { signal });
      if (signal.aborted) return;
      if (readOnly) {
        plates.replaceChildren();
        const count = data.objects == null ? "设备未报告对象数量" : `${data.objects} 个对象`;
        const rows = data.materials.map(m => {
          const amount = m.used > 0 ? m.used.toFixed(2) + " g" : "用量未估算";
          return `<p>${swatch(m.color)} ${esc(m.type || "未报告材料")} ${esc(m.color)} · ${amount}</p>`;
        }).join("");
        const local = data.archive;
        review.innerHTML = `<div class="kx-file"><div><strong>${count}</strong>${rows || "<p>设备未报告耗材</p>"}</div></div>
          ${local ? `<p>本机归档 · ${esc(local.name)}${local.material ? " · " + esc(local.material) : ""}${local.grams != null ? " · " + local.grams.toFixed(2) + " g" : ""}</p>
            <p class="form-hint">设备、文件名和大小匹配。预览来自本机，未校验机内文件内容。</p>
            <button class="button button-secondary" type="button" data-kx-preview>${icon("layers")}预览本机切片</button>` : ""}
          <p class="form-hint">Kobra X 未提供完整刀路和喷嘴参数。请在机旁核对盘面、喷嘴和料槽。</p>`;
        if (local) $("[data-kx-preview]", review).onclick = () => import("/static/toolpath.js")
          .then(({openPreview}) => openPreview(null, local)).catch(e => { error.textContent = prettyError(e); });
        if (data.preview) {
          const img = new Image();
          img.alt = "机内切片缩略图";
          img.src = data.preview;
          $(".kx-file", review).prepend(img);
        }
        return;
      }
      if (!data.plates.length) throw new Error("此文件没有已切片的打印盘。");
      plates.innerHTML = `<select aria-label="选择打印盘">${data.plates.map((plate, i) =>
        `<option value="${i}">第 ${esc(plate.number)} 盘${plate.layers == null ? "" : " · " + esc(plate.layers) + " 层"}</option>`).join("")}</select>
        <button class="button button-secondary" aria-haspopup="dialog">${icon("layers")}预览刀路</button>`;
      const choice = $("select", plates);
      if (plateNumber != null) {
        const index = data.plates.findIndex(plate => plate.number === plateNumber);
        if (index < 0) throw new Error("原盘号已变更，请重新选择机内文件。");
        choice.selectedIndex = index;
      }
      const current = () => data.plates[choice.value];
      $("button", plates).onclick = () => window.previewStorage(printer, data.ticket, current().number);
      choice.onchange = () => {
        choice.dataset.plate = current().number;
        showPlate(current(), data.ticket);
      };
      choice.onchange();
    } catch (e) {
      if (signal.aborted) return;
      plates.replaceChildren();
      error.textContent = prettyError(e);
    }
  }

  function headRows(plate) {
    const sizes = plate.nozzle.split("/").map(Number);
    return plate.tools.map(tool => {
      const logical = tool.id - 1;
      const size = sizes.length === 1 ? sizes[0] : sizes[logical];
      const options = plate.heads.map(head => {
        const valid = head.ready && head.material === tool.material && head.nozzle === size;
        return `<option value="${esc(head.tool)}" ${valid ? logical === head.tool ? "selected" : "" : "disabled"}>
          T${esc(head.tool)} · ${head.ready ? esc(head.material) + " · " + esc(head.nozzle) + " mm" : "未就绪"}</option>`;
      });
      return `<div class="material-row">
        <div>${swatch(tool.color)}<span>T${esc(logical)} · ${esc(tool.material)}<small>${esc(size)} mm</small></span></div>
        <div><span class="selected-color"></span><select required aria-label="T${esc(logical)} 对应物理喷头">
          <option value="">选择喷头</option>${options.join("")}</select></div>
      </div>`;
    }).join("");
  }

  function recheck(reason, check) {
    review.innerHTML = warning(reason) + `
      <div class="button-row">${inspectBedAction(printer.id)}${manualBedAction(printer.id,check)}
      <button class="button button-secondary" type="button" data-reload-file>${icon("refresh-cw")}刷新文件与设备</button></div>`;
    $("[data-reload-file]", review).onclick = () => readFile(currentFile, selected, Number($("select", plates).dataset.plate));
  }

  function onBedConfirmed(event) {
    if (event.detail === printer.id && !detail.hidden) $("[data-reload-file]", review)?.click();
  }

  function onDashboard() {
    if (detail.hidden || detail.inert || !$("form", review)) return;
    const p = state.dashboard.printers.find(item => item.id === printer.id);
    if (!p || p.availability !== "ready") {
      $("select", plates).disabled = true;
      recheck(p ? p.availability_reason : "目标设备已移除", p?.manual_check_id);
    }
  }

  function showPlate(plate, ticket) {
    const { tools } = plate;
    const bed = u1 && U1_BEDS.has(plate.bed_type) ? U1_BEDS.get(plate.bed_type) : plate.bed_type;
    const nozzle = plate.nozzle === "未核实" ? "喷嘴未核实" : plate.nozzle && plate.nozzle + " mm";
    const settings = [plate.machine, nozzle, bed].filter(Boolean);
    review.innerHTML = settings.length ? `<p class="form-hint">切片设定 · ${settings.map(esc).join(" · ")}</p>` : "";
    if (plate.reason || !tools.length) {
      if (["occupied","checking","attention"].includes(plate.availability)) {
        recheck(plate.reason, plate.manual_check_id);
        return;
      }
      review.insertAdjacentHTML("beforeend", warning(plate.reason || "缺少切片耗材信息，仅可预览。"));
      return;
    }
    review.insertAdjacentHTML("beforeend", `
      <form>
        <h3>${u1 ? "切片喷头与物理喷头" : "切片耗材与供料位置"}</h3>
        ${u1 ? headRows(plate) : mappingRows(tools, plate, false)}
        <p class="storage-note" role="status"></p>
        <label class="consent"><input type="checkbox" required>已核对机内文件、打印盘、喷嘴和耗材，确认盘面清空且现场安全。</label>
        <div class="modal-actions">
          <button class="button button-secondary" type="button" data-bed-camera="${esc(printer.id)}" aria-haspopup="dialog">${icon("camera")}检查盘面</button>
          <button class="button button-primary" type="submit" disabled>${icon("printer")}确认打印</button>
        </div>
      </form>`);
    const form = $("form", review);
    const send = $('button[type="submit"]', form);
    const consent = $("input", form);
    const note = $("p", form);
    function mapping() {
      const slots = [], map = Array(4), used = new Set();
      let issue = "", changedColor = false;
      $$("select", form).forEach((select, i) => {
        const tool = tools[i], value = select.value;
        const source = u1 ? plate.heads.find(h => String(h.tool) === value) : plate.slots[value];
        select.previousElementSibling.innerHTML = swatch(source?.color);
        if (!u1 && value === "external" && tools.length === 1) return;
        if (!source || select.selectedOptions[0].disabled || source.material !== tool.material) {
          issue = u1 ? "请选择材质和喷嘴直径一致的可用喷头。" : "请为每种耗材选择同材质料槽。";
          return;
        }
        if (used.has(value)) issue = u1 ? "物理喷头不能重复。" : "AMS 料槽不能重复。";
        used.add(value);
        if (source.color?.toUpperCase() !== tool.color?.toUpperCase()) changedColor = true;
        if (u1) map[tool.id - 1] = source.tool;
        else slots.push({ id: tool.id, ams_id: source.ams_id, slot_id: source.slot_id, color: source.color });
      });
      if (u1 && !issue) {
        const free = [0, 1, 2, 3].filter(n => !map.includes(n));
        for (let i = 0; i < 4; i++) if (map[i] == null) map[i] = free.shift();
      }
      note.textContent = issue || (changedColor ? "所选耗材与切片颜色不同，请核对实际装料。" : "");
      consent.disabled = !!issue;
      send.disabled = !!issue || !consent.checked;
      return { confirm: true, plate: plate.number, slots, tool_map: u1 ? map : [] };
    }
    form.onchange = event => {
      if (event.target !== consent) consent.checked = false;
      mapping();
    };
    mapping();
    form.onsubmit = async event => {
      event.preventDefault();
      if (send.disabled || close.disabled) return;
      const payload = mapping();
      if (send.disabled) return;
      close.disabled = true;
      detail.inert = true;
      send.disabled = true;
      note.textContent = "正在请求设备打印，请勿重复发送…";
      try {
        const result = await post(base + "/" + encodeURIComponent(ticket) + "/print", payload);
        dialog.close();
        toast(result.message, "success");
      } catch (e) {
        form.remove();
        $("select", plates).disabled = true;
        error.textContent = prettyError(e) + " 请先核对设备状态，返回列表重新读取文件。";
      } finally {
        close.disabled = false;
        detail.inert = false;
        loadDashboard();
      }
    };
  }

  search.oninput = sort.onchange = renderList;
  refresh.onclick = loadFiles;
  back.onclick = () => {
    request.abort();
    detail.hidden = true;
    browser.hidden = false;
    error.textContent = "";
    selected.focus();
  };
  close.onclick = () => {
    request.abort();
    dialog.inert = true;
    dismiss(dialog, () => dialog.close());
  };
  dialog.oncancel = event => { event.preventDefault(); close.click(); };
  window.addEventListener("printdock:dashboard", onDashboard);
  window.addEventListener("printdock:bed-confirmed", onBedConfirmed);
  dialog.onclose = () => {
    window.removeEventListener("printdock:bed-confirmed", onBedConfirmed);
    window.removeEventListener("printdock:dashboard", onDashboard);
    dialog.remove();
  };
  document.body.append(dialog);
  dialog.showModal();
  loadFiles();
};
