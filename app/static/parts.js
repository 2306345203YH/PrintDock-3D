// Quantities belong to one source plate. Editing a row always opts into a new plate.
function partPicker(root, plate, fileId, signal, update) {
  const objects = plate.objects;
  const entries = new Map();
  let custom = false;
  let showOnMap;
  let markedIds = [];
  if (!objects.length) {
    root.innerHTML = '<p class="part-empty">这个盘没有可打印的零件，请选择其他盘。</p>';
    update(false, false);
    return;
  }

  function row(item, index, parent = null) {
    const children = item.parts?.length;
    const label = `${index} · ${item.name}`;
    entries.set(item.id, { item, parent });
    return `<div class="part-row${parent ? " subpart" : ""}" data-part-id="${esc(item.id)}">
      <button type="button" class="part-name" aria-pressed="false" title="${esc(label)}">
        <span class="part-number">${index}</span>
        <span class="part-title">${esc(item.name)}${!parent && item.count > 1 ? `<small>原盘 ${item.count} 件</small>` : ""}</span>
      </button>
      ${children ? `<button class="part-expand" type="button" aria-expanded="false" aria-label="展开 ${esc(label)} 的部件">${children} 部件${icon("chevron-right")}</button>` : ""}
      <div class="stepper">
        <button type="button" data-step="-1" disabled aria-label="减少 ${esc(label)}">${icon("minus")}</button>
        <input type="number" value="0" step="1" min="0" max="50" required inputmode="numeric" aria-label="${esc(label)} 新盘数量">
        <button type="button" data-step="1" aria-label="增加 ${esc(label)}">${icon("plus")}</button>
      </div>
    </div>`;
  }

  root.innerHTML = `<div class="part-head">
      <h3>选择零件</h3>
      <div class="part-modes" role="group" aria-label="打印范围">
        <button type="button" data-mode="whole" aria-pressed="true">整盘打印</button>
        <button type="button" data-mode="custom" aria-pressed="false">选件新盘</button>
      </div>
    </div>
    <div class="part-work">
      <div class="part-figure" hidden>
        <div class="part-map"></div><small>点图选取或取消零件</small>
      </div>
      <div class="part-items">
        <div class="part-items-head"><span>第 ${plate.number} 盘 · ${objects.length} 项</span><span>新盘数量</span></div>
        <div class="part-list">${objects.map((o, i) =>
          row(o, i + 1) + (o.parts?.length ? `<div class="subparts" hidden>${o.parts.map((p, j) => row(p, `${i + 1}.${j + 1}`, o.id)).join("")}</div>` : "")
        ).join("")}</div>
      </div>
    </div>
    <div class="part-total"><span role="status"></span><button type="button" data-reset hidden>清空</button></div>
    <p class="part-caution" hidden>已单独取出部件，请在切片后检查朝向和支撑。</p>`;

  const list = $(".part-list", root);
  const modes = $$("[data-mode]", root);
  const totalBox = $(".part-total", root);
  const reset = $("[data-reset]", root);
  for (const el of $$(".part-row", root)) {
    const entry = entries.get(el.dataset.partId);
    entry.el = el;
    entry.input = $("input", el);
  }

  function sync() {
    const picks = [];
    const marked = new Set();
    let total = 0;
    let invalid = false;
    let detached = false;
    for (const {item, parent, el, input} of entries.values()) {
      const count = input.valueAsNumber;
      const active = count > 0 && input.validity.valid;
      if (!input.validity.valid) invalid = true;
      if (active) {
        total += count;
        picks.push({id: item.id, copies: count});
        marked.add(parent || item.id);
        if (parent) detached = true;
      }
      el.classList.toggle("chosen", active);
      $(".part-name", el).setAttribute("aria-pressed", String(active));
      $('[data-step="-1"]', el).disabled = !(count > 0);
      $('[data-step="1"]', el).disabled = count >= 50;
    }
    for (const mode of modes) mode.setAttribute("aria-pressed", String((mode.dataset.mode === "custom") === custom));
    const issue = invalid ? "请输入 0 到 50 的整数" : total > 50 ? "新盘最多 50 件，请减少数量" : "";
    const summary = !custom ? "保留整盘原排布。点零件或加号可另建新盘。" :
      total ? `新盘 · ${picks.length} 项，共 ${total} 件` : "请选择零件并设置数量，0 件不加入新盘。";
    $("span", totalBox).textContent = issue || summary;
    totalBox.classList.toggle("part-error", !!issue);
    reset.hidden = !custom || (!total && !invalid);
    $(".part-caution", root).hidden = !detached;
    markedIds = [...marked];
    showOnMap?.(markedIds);
    update(!issue && (!custom || total > 0), custom, picks);
  }

  function edit(entry) {
    custom = true;
    if (entry.input.valueAsNumber > 0) {
      // A whole assembly and its individual children are mutually exclusive.
      if (entry.parent) entries.get(entry.parent).input.value = 0;
      else if (entry.item.parts) for (const child of entry.item.parts) entries.get(child.id).input.value = 0;
    }
    sync();
  }
  function toggle(entry) {
    entry.input.value = entry.input.valueAsNumber > 0 ? 0 : 1;
    edit(entry);
  }
  function reveal(entry) {
    const y = entry.el.getBoundingClientRect().top - list.getBoundingClientRect().top;
    const bottom = y + entry.el.offsetHeight - list.clientHeight;
    if (y < 0) list.scrollTop += y;
    else if (bottom > 0) list.scrollTop += bottom;
  }
  list.oninput = event => {
    if (event.target.matches("input")) edit(entries.get(event.target.closest(".part-row").dataset.partId));
  };
  list.onfocusin = event => { if (event.target.matches("input")) event.target.select(); };
  root.onclick = event => {
    const button = event.target.closest("button");
    if (!button) return;
    if (button.dataset.mode || button === reset) {
      custom = button.dataset.mode !== "whole";
      if (!custom || button === reset) for (const entry of entries.values()) entry.input.value = 0;
      sync();
      return;
    }
    const el = button.closest(".part-row");
    if (!el) return;
    const entry = entries.get(el.dataset.partId);
    if (button.classList.contains("part-expand")) {
      const parts = el.nextElementSibling;
      parts.hidden = !parts.hidden;
      button.setAttribute("aria-expanded", String(!parts.hidden));
      if (!parts.hidden) reveal(entries.get(entry.item.parts[0].id));
    } else if (button.dataset.step) {
      if (button.dataset.step === "1") entry.input.stepUp();
      else entry.input.stepDown();
      edit(entry);
    } else toggle(entry);
  };
  sync();

  const figure = $(".part-figure", root);
  const url = filePath(fileId) + "/plates/" + plate.number + "/selection";
  import("/static/plate-pick.js").then(async ({mount}) => {
    if (signal.aborted) return;
    const highlight = await mount($(".part-map", figure), url, id => {
      const entry = entries.get(id);
      if (signal.aborted || !entry || entry.parent || pending) return;
      toggle(entry);
      reveal(entry);
    }, signal);
    if (signal.aborted || !highlight) return;
    showOnMap = highlight;
    figure.hidden = false;
    showOnMap(markedIds);
  }).catch(error => {
    if (!signal.aborted) {
      figure.textContent = "俯视图载入失败，请从清单选择。";
      figure.hidden = false;
      console.warn(error.message);
    }
  });
}
