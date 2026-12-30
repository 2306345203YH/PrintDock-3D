(() => {
  const labels = {
    capturing: "正在取图", checking: "正在识别", present: "疑似有残件",
    clear: "未见残件", uncertain: "无法判断", printing: "打印中",
    unavailable: "相机不可用", expired: "画面已过期", manual: "已手动确认清盘"
  };
  const ttl = 5 * 60 * 1000;
  const isPrinting = p => ["running", "prepare", "pause", "paused"].includes(p.state);
  const inProgress = status => status === "capturing" || status === "checking";
  function expired(check) {
    if (check.status === "manual") return Date.now() >= Date.parse(check.confirmed_at) + ttl;
    const stamp = Date.parse(check.captured_at);
    if (check.status === "clear" || check.status === "present") {
      if (!check.frame_id || !Number.isFinite(stamp)) return true;
    }
    return Number.isFinite(stamp) && Date.now() >= stamp + ttl;
  }

  function badge(check, printing) {
    if (printing) return ["printing", "任务画面"];
    if (!check || (check.status === "expired" && !check.captured_at)) return ["none", "盘面未检查"];
    if (expired(check)) return ["expired", labels.expired];
    if (!Object.hasOwn(labels, check.status)) return ["uncertain", labels.uncertain];
    return [check.status, labels[check.status]];
  }

  function manualBedAction(id, check) {
    return check ? `<button type="button" class="mini-button manual-bed" data-manual-bed="${esc(id)}" data-check="${esc(check)}" aria-haspopup="dialog">手动确认清盘</button>` : "";
  }

  function confirmBed(button) {
    if ($("#manualBedDialog")) return;
    const id = button.dataset.manualBed;
    const printer = state.dashboard.printers.find(p => p.id === id);
    if (!printer) return toast("设备已移除，请刷新列表。", "error");
    const dialog = document.createElement("dialog");
    dialog.className = "modal";
    dialog.id = "manualBedDialog";
    dialog.setAttribute("aria-labelledby", "manualBedTitle");
    dialog.innerHTML = `
      <div class="modal-header"><h2 id="manualBedTitle">手动确认清盘</h2></div>
      <div class="modal-content">
        <strong>${esc(printer.name)} · ${esc(printer.serial_masked)}</strong>
        <p>请在这台机器旁检查整块打印板，确认已取走打印件、支撑和残料，打印板已正确装回。</p>
        <div class="form-hint">本次确认仅供这台机器在 5 分钟内提交一次任务。确认后不会自动开打。</div>
        <div class="form-error" role="alert"></div>
        <div class="modal-actions"><button class="button button-secondary" autofocus>取消</button>
          <button class="button button-primary">确认已清盘</button></div>
      </div>`;
    const [cancel, approve] = $$("button", dialog);
    const close = () => dismiss(dialog, () => dialog.close());
    cancel.onclick = close;
    dialog.oncancel = event => { event.preventDefault(); if (!cancel.disabled) close(); };
    dialog.onclose = () => dialog.remove();
    approve.onclick = async () => {
      approve.disabled = cancel.disabled = true;
      try {
        const result = await api("/api/printers/" + encodeURIComponent(id) + "/camera/confirm", {
          method: "POST", body: JSON.stringify({ check_id: button.dataset.check, confirm: true })
        });
        close();
        $("#bedDialog")?.close();
        toast(result.message, "success");
        await loadDashboard();
        window.dispatchEvent(new CustomEvent("printdock:bed-confirmed", { detail: id }));
      } catch (error) {
        $(".form-error", dialog).textContent = prettyError(error);
        cancel.disabled = false;
        loadDashboard();
      }
    };
    document.body.append(dialog);
    dialog.showModal();
  }

  function bedButton(p) {
    const printing = isPrinting(p);
    const [status, label] = badge(p.bed_check, printing);
    const check = p.bed_check;
    const text = printing ? label : check?.lighting === "retrying" ? "正在补光重拍"
      : check?.lighting === "used" ? "已补光 · " + label
      : check?.lighting === "failed" ? "补光未完成" : label;
    const stamp = status === "manual" ? check.confirmed_at : check?.captured_at;
    const image = check?.frame_id && Number.isFinite(Date.parse(stamp)) && !expired(check);
    const time = image || status === "manual" ? `<time datetime="${esc(stamp)}">${status === "manual" ? "确认于" : "拍摄于"} ${new Date(stamp).toLocaleTimeString("zh-CN", { hour12: false })}</time>` : "";
    const recheck = p.availability === "occupied" ? `<button type="button" class="mini-button" data-bed-refresh="${esc(p.id)}" aria-haspopup="dialog">清盘后复查</button>` : "";
    return `<div class="bed-row" data-bed-status="${status}">
      <span>${icon("camera")}<span>${text}${time}</span></span>
      <div><button type="button" class="mini-button" data-bed-camera="${esc(p.id)}"
        aria-haspopup="dialog">${printing || image || inProgress(status) ? "查看画面" : "检查盘面"}</button>${recheck}${manualBedAction(p.id,p.manual_check_id)}</div>
    </div>`;
  }

  function openBed(printer, retake = false) {
    if (document.getElementById("bedDialog")) return;
    if (availability(printer) === "offline") return toast("设备离线，暂时无法检查盘面。", "error");
    const endpoint = "/api/printers/" + encodeURIComponent(printer.id) + "/camera";
    const dialog = document.createElement("dialog");
    dialog.className = "modal";
    dialog.id = "bedDialog";
    dialog.setAttribute("aria-labelledby", "bedTitle");
    dialog.innerHTML = `
      <div class="modal-header">
        <div><h2 id="bedTitle">盘面检查</h2><p>${esc(printer.name)} · ${esc(printer.model)}</p></div>
        <button type="button" class="icon-button" aria-label="关闭盘面检查">${icon("x")}</button>
      </div>
      <div class="bed-body">
        <div class="bed-view"></div>
        <div class="bed-summary" role="status">
          <div><strong></strong><time hidden></time></div>
          <p></p>
        </div>
        <div class="bed-actions">
          <small>仅供参考，请在打印前确认盘面已清空。</small>
          <button class="button button-secondary" type="button">${icon("refresh-cw")}${isPrinting(printer) ? "刷新画面" : "重新拍摄并检查"}</button>
          <span class="manual-action"></span>
        </div>
      </div>`;
    const view = dialog.querySelector(".bed-view");
    const title = dialog.querySelector(".bed-summary strong");
    const time = dialog.querySelector("time");
    const message = dialog.querySelector(".bed-summary p");
    const refresh = dialog.querySelector(".bed-actions button");
    let request, poll, timeout, expiry, frame, checkId;

    function cancel() {
      request?.abort();
      clearTimeout(poll);
      clearTimeout(timeout);
      clearTimeout(expiry);
    }
    function status(code, detail) {
      dialog.dataset.bedStatus = code;
      title.textContent = labels[code];
      message.textContent = detail;
      refresh.disabled = inProgress(code);
    }
    function blank(text) {
      view.innerHTML = `<div class="bed-empty">${icon("camera")}<span>${esc(text)}</span></div>`;
      time.hidden = true;
    }
    function stop(code, detail) {
      cancel();
      frame = null;
      status(code, detail);
      blank(labels[code]);
    }
    function capture(retake) {
      cancel();
      frame = null;
      checkId = null;
      request = new AbortController();
      const { signal } = request;
      const unavailable = text => stop("unavailable", text);
      const expire = () => stop("expired", "画面已过期或打印任务已改变，请重新检查。");
      status("capturing", retake ? "正在从打印机读取当前画面。" : "正在读取最近的盘面检查。");
      blank("正在取图");
      timeout = setTimeout(() => unavailable("检查超时，请重新获取画面。"), 180000);

      async function receive(method, first = false) {
        try {
          const check = await api(endpoint, { method, signal });
          if (signal.aborted) return;
          const { status: code, frame_id: id, captured_at: stamp } = check;
          if (!Object.hasOwn(labels, code)) throw new Error("无法识别检查结果。");
          if (first && method === "GET" && (code === "expired" || code === "unavailable")) return receive("POST");
          if (method === "POST" || !inProgress(code) && (!first || printer.bed_check?.status !== code || printer.bed_check?.frame_id !== id)) loadDashboard();
          if (code === "expired" || expired(check)) return expire();
          if (code === "manual") {
            stop("manual", check.message);
            blank("已手动确认，重新拍摄会替换本次确认。");
            return;
          }
          if (checkId && check.check_id !== checkId) return expire();
          checkId = check.check_id;
          if (code === "unavailable") return unavailable(check.message);
          if (code !== "capturing" && id && id !== frame) {
            if (!stamp || !Number.isFinite(Date.parse(stamp))) return expire();
            if (frame && (!checkId || check.lighting !== "used")) return expire();
            clearTimeout(expiry);
            const image = new Image();
            image.alt = "打印机摄像头拍摄的盘面";
            image.src = endpoint + "/" + encodeURIComponent(id);
            try {
              await image.decode();
            } catch {
              if (!signal.aborted) unavailable("无法读取本次画面，请刷新后再判断。");
              return;
            }
            if (signal.aborted) return;
            if (expired(check)) return expire();
            frame = id;
            view.replaceChildren(image);
            time.dateTime = stamp;
            time.textContent = "拍摄于 " + new Date(stamp).toLocaleString("zh-CN", { hour12: false });
            time.hidden = false;
            expiry = setTimeout(expire, Date.parse(stamp) + ttl - Date.now());
          }
          if (frame && id !== frame) return expire();
          if (!frame && !inProgress(code)) return unavailable("未取得本次拍摄的画面，请重新检查。");
          status(code, check.lighting === "used" ? "已补光重拍并恢复原灯光。" + check.message : check.message);
          if (check.lighting === "retrying") title.textContent = "正在补光重拍";
          if (inProgress(code)) poll = setTimeout(() => receive("GET"), 1200);
          else clearTimeout(timeout);
        } catch (error) {
          if (!signal.aborted) unavailable(error.message);
        }
      }
      receive(retake ? "POST" : "GET", true);
    }
    function syncDevice() {
      const device = state.dashboard.printers.find(p => p.id === printer.id);
      $(".manual-action", dialog).innerHTML = manualBedAction(printer.id, device?.manual_check_id);
      if (!device || availability(device) === "offline") {
        stop("unavailable", "打印机已离线，等待重新连接。");
        refresh.disabled = true;
      } else if (frame && device.bed_check?.frame_id !== frame &&
        !(checkId && device.bed_check?.check_id === checkId && device.bed_check.lighting === "used")) {
        stop("expired", "盘面检查已更新或设备状态已改变，请重新查看。");
      } else if (!frame && !inProgress(dialog.dataset.bedStatus)) {
        refresh.disabled = false;
      }
    }
    window.addEventListener("printdock:dashboard", syncDevice);
    function close() {
      cancel();
      dismiss(dialog, () => dialog.close());
    }
    dialog.querySelector(".icon-button").onclick = close;
    dialog.oncancel = event => { event.preventDefault(); close(); };
    dialog.onclose = () => {
      cancel();
      window.removeEventListener("printdock:dashboard", syncDevice);
      dialog.remove();
      loadDashboard();
    };
    refresh.onclick = () => capture(true);
    document.body.append(dialog);
    dialog.showModal();
    syncDevice();
    capture(retake);
  }

  window.bedButton = bedButton;
  window.manualBedAction = manualBedAction;
  window.openBed = openBed;
  document.addEventListener("click", event => {
    const manual = event.target.closest("[data-manual-bed]");
    if (manual) return confirmBed(manual);
    const button = event.target.closest("[data-bed-camera],[data-bed-refresh]");
    if (!button) return;
    const printer = state.dashboard.printers.find(p => p.id === (button.dataset.bedCamera || button.dataset.bedRefresh));
    if (printer) openBed(printer, "bedRefresh" in button.dataset);
    else toast("设备状态已改变，请刷新后再试。", "error");
  });
})();
