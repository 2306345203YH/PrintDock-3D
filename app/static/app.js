const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => [...root.querySelectorAll(selector)];
const state = { dashboard: { accounts: [], printers: [], interfaces: [] }, activeTab: "lan", scanResult: null, challenge: "" };
const androidApp = /\bPrintDockAndroid\//.test(navigator.userAgent);
document.body.classList.toggle("android-app", androidApp);
const mobileSession = "printdock.management";

async function api(path, options = {}) {
  const headers = new Headers(options.headers);
  if (!(options.body instanceof FormData)) headers.set("Content-Type", "application/json");
  const token = sessionStorage.getItem(mobileSession);
  if (token && new URL(path, location.href).origin === location.origin) headers.set("X-PrintDock-Mobile", token);
  const response = await fetch(path, { credentials: "same-origin", ...options, headers, redirect:"error" });
  let data = {};
  try { data = await response.json(); } catch { data = {}; }
  if (!response.ok) {
    const detail = Array.isArray(data.detail) ? data.detail.map(item => item.msg).join("，") : data.detail;
    throw new Error(detail || data.message || `请求失败（${response.status}）`);
  }
  return data;
}
function toast(message, type = "") {
  const node = document.createElement("div"); node.className = `toast ${type}`; node.textContent = message;
  $("#toastRegion").append(node); window.setTimeout(() => node.remove(), 4200);
}
function esc(value) { return String(value ?? "").replace(/[&<>"']/g, ch => ({"&":"&amp;","<":"&lt;",">":"&gt;","\"":"&quot;","'":"&#39;"}[ch])); }
function icon(name) { return `<svg aria-hidden="true"><use href="/static/lucide.svg#${name}"/></svg>`; }
function formatTemp(value, target) { if (value == null) return "—"; return `${Math.round(value)}° / ${target == null ? "—" : Math.round(target) + "°"}`; }
function formatSeen(value) { if (!value) return "等待首次状态"; const date = new Date(value); if (Number.isNaN(date.getTime())) return "刚刚更新"; const seconds = Math.max(0, Math.round((Date.now()-date.getTime())/1000)); return seconds < 60 ? `${seconds} 秒前更新` : `${Math.floor(seconds/60)} 分钟前更新`; }
const fleetLabels = {
  online: "全部在线", ready: "可安排", busy: "任务中", occupied: "待清盘",
  checking: "盘面检测", manual: "机身操作", attention: "需确认", offline: "离线"
};
let fleetFilter = "online";
function availability(p) {
  if (!p.online || !p.mqtt_connected) return "offline";
  if (!Object.hasOwn(fleetLabels, p.availability) || p.availability === "online") throw new Error("设备可用状态无效，请刷新。");
  return p.availability;
}
function printerMatches(p, query, filter) {
  const text = `${p.name} ${p.model} ${p.serial_masked}`.toLowerCase();
  if (query && !text.includes(query.toLowerCase())) return false;
  if (filter === "account" && p.source !== "bambu_cloud") return false;
  if (filter.startsWith("user:") && !p.account_ids.includes(filter.slice(5))) return false;
  return true;
}
function renderPrinter(p) {
  const group = availability(p);
  const online = group !== "offline";
  const head = `<div class="printer-card-head"><div class="printer-title"><div class="printer-icon">${icon("printer")}</div><div class="printer-title-text"><strong>${esc(p.name)}</strong><small>${esc(p.model || "Bambu Lab")} · ${esc(p.serial_masked)}</small></div></div><button class="card-menu" aria-label="设备详情" data-id="${esc(p.id)}" data-detail="menu">${icon("info")}</button></div>`;
  const badge = `<span class="badge fleet-status">${fleetLabels[group]}</span>`;
  const source = p.adapter === "octoprint" ? `<span class="badge cloud">OctoPrint</span>` : p.adapter === "moonraker" ? `<span class="badge cloud">Moonraker</span>` : p.source === "bambu_cloud" ? `<span class="badge cloud">账号设备</span>` : `<span class="badge">局域网</span>`;
  const reason = group === p.availability && p.availability_reason ? `<p class="fleet-reason">${esc(p.availability_reason)}</p>` : "";
  const linkButton = !state.dashboard.remote && p.adapter === "bambu" && !p.host ? `<button class="mini-button primary-mini" data-link-printer="${esc(p.id)}">绑定 LAN</button>` : "";
  const connectionError = p.connection_error && p.connection_error !== p.availability_reason ? `<div class="connection-error"><strong>连接失败</strong><span>${esc(p.connection_error)}</span></div>` : "";
  if (!online) return `<article class="printer-card" data-printer="${esc(p.id)}" data-availability="offline">
    ${head}<div class="printer-badges">${badge}${source}</div>${reason}${connectionError}
    <div class="card-footer"><span class="seen">${formatSeen(p.last_seen)}</span>${linkButton}</div></article>`;
  const printing = ["running","prepare","pause","paused"].includes(p.state.toLowerCase());
  const label = group === "busy" && !printing ? "待设备确认" :
    { running: "打印中", prepare: "准备中", pause: "已暂停", paused: "已暂停", idle: "空闲", finish: "已完成", failed: "打印失败", unknown: "等待状态" }[p.state.toLowerCase()] ?? p.state;
  const isU1 = p.adapter === "moonraker" && p.model === "Snapmaker U1";
  const kx = p.adapter === "anycubic";
  const storage = kx || isU1 || p.adapter === "bambu" && p.host;
  const activeTool = Number.isInteger(p.active_tool) ? "T" + p.active_tool : "未选择";
  const toolLabel = isU1 ? `<div class="telemetry-item"><span>当前喷头</span><strong>${activeTool}</strong></div>`
    : `<div class="telemetry-item"><span>喷嘴</span><strong>${formatTemp(p.nozzle_temp,p.nozzle_target)}</strong></div>`;
  const tools = isU1 && p.tools?.length ? `<div class="tool-temperatures">
    ${p.tools.map((tool, i) => `<div class="${i === p.active_tool ? "active-tool" : ""}"><span>T${i}</span><strong>${formatTemp(tool.temperature, tool.target)}</strong></div>`).join("")}
  </div>` : "";
  const control = p.firmware_control && (p.adapter !== "bambu" || !!p.host);
  const access = kx ? '<span class="badge good">支持发送</span>' : control ? `<span class="badge good">${p.adapter === "bambu" ? "本地可控" : "API 可控"}</span>` : p.adapter === "bambu" ? `<span class="badge warn">${p.host ? "固件限制" : "云端只读"}</span>` : "";
  const percent = Math.max(0, Math.min(100, p.progress));
  const progress = printing ? `<div class="progress-wrap"><div class="progress-head"><span>当前任务</span><strong>${Math.round(percent)}%</strong></div><div class="progress-track"><div class="progress-fill" style="transform:scaleX(${percent / 100})"></div></div></div>` : "";
  const pauseResume = control ? `<button class="mini-button" data-command="pause" data-id="${esc(p.id)}" ${p.state.toLowerCase() !== "running" ? "disabled" : ""}>暂停</button><button class="mini-button primary-mini" data-command="resume" data-id="${esc(p.id)}" ${!['pause','paused'].includes(p.state.toLowerCase()) ? "disabled" : ""}>继续</button>` : "";
  const stopButton = control ? `<button class="mini-button danger-mini" data-command="stop" data-id="${esc(p.id)}" ${!printing ? "disabled" : ""}>停止</button>` : "";
  const lightButton = control && p.adapter === "bambu" ? `<button class="mini-button" data-light="${esc(p.id)}">开灯</button>` : "";
  const actions = kx || (isU1 && !printing) ? "" : control ? `${printing ? pauseResume : ""}${lightButton}${printing ? stopButton : ""}` : p.adapter === "bambu" && p.host && !p.firmware_control ? `<button class="mini-button" data-id="${esc(p.id)}" data-detail="blocked">查看限制</button>` : state.dashboard.remote || isU1 ? "" : linkButton || `<button class="mini-button" data-id="${esc(p.id)}" data-detail="link">设置连接</button>`;
  return `<article class="printer-card" data-printer="${esc(p.id)}" data-availability="${group}">
    ${head}<div class="printer-badges">${badge}${source}${access}</div>
    ${reason}${connectionError}<div class="card-divider"></div>
    <div class="telemetry"><div class="telemetry-item"><span>状态</span><strong>${esc(label)}</strong></div><div class="telemetry-item"><span>固件</span><strong>${esc(p.firmware || "—")}</strong></div>${toolLabel}<div class="telemetry-item"><span>热床</span><strong>${formatTemp(p.bed_temp,p.bed_target)}</strong></div>${p.total_layers ? `<div class="telemetry-item"><span>层数</span><strong>${p.current_layer} / ${p.total_layers}</strong></div>` : ""}</div>
    ${tools}${progress}${storage ? bedButton(p) : ""}<div class="card-footer"><span class="seen">${formatSeen(p.last_seen)}</span><div class="card-actions">
      ${storage ? `<button class="mini-button" data-storage="${esc(p.id)}">${icon("folder-open")}机内文件</button>` : ""}
      ${kx && !printing ? "" : `<button class="mini-button preview-button" data-preview="${esc(p.id)}">${icon("layers")}3D 进度</button>`}${actions}
    </div></div></article>`;
}
function canImport(device) {
  return device.studio_saved && device.mqtt_port_reachable && !device.printdock_registered;
}

function renderDiscovery() {
  const wrapper = $("#liveDevices");
  if (!state.discovery) {
    wrapper.innerHTML = '<div class="scan-placeholder">扫描局域网广播和 Studio 活跃连接，可发现拓竹设备。</div>';
    return;
  }
  const { devices } = state.discovery;
  const matched = devices.filter(canImport);
  const automatic = $("#connectMatched");
  automatic.hidden = !matched.length;
  automatic.textContent = `接入匹配设备（${matched.length}）`;
  $("#discoveryCount").textContent = `${devices.length} 台 · ${state.lastDiscoveryAt}`;
  if (!devices.length) {
    wrapper.innerHTML = '<div class="scan-placeholder"><strong>未发现拓竹设备</strong>确认设备已唤醒且与电脑在同一网段，也可以手动添加。</div>';
    return;
  }
  function candidate(device) {
    const index = devices.indexOf(device);
    const registered = device.printdock_registered;
    const printer = registered && state.dashboard.printers.find(p => p.adapter === "bambu" && p.host === device.host);
    const source = device.discovery_method === "studio" ? "Studio TCP" : "广播 UDP";
    const connected = printer && availability(printer) !== "offline";
    const status = registered ? connected ? "在线" : "未连接" : canImport(device) ? "已匹配" : "待确认";
    const hint = registered ? printer?.connection_error || (connected ? "已建立 MQTT 连接" : "已登记，等待设备上报")
      : device.mqtt_port_reachable ? (device.studio_saved ? "可尝试 Studio 保存码" : "请填写设备凭据")
      : "MQTT 端口暂不可达，请检查网络";
    return `<article class="live-device-card">
      <div class="live-device-top"><span class="device-mark">${icon("printer")}</span>
        <div class="live-device-title"><strong>${esc(device.name || "Bambu 打印机")}</strong>
          <small>${esc(device.model || "型号待确认")} · ${source} ${esc(device.discovery_port)}</small></div>
        <span class="candidate-pill">${status}</span>
      </div>
      <div class="live-device-meta"><b>${esc(device.host)}</b><span>${device.serial_masked ? esc(device.serial_masked) : "序列号待确认"}</span></div>
      <div class="live-device-foot">${esc(device.importError || hint)}</div>
      ${registered ? "" : `<div class="live-device-actions">
        ${canImport(device) ? `<button class="button button-secondary import-studio-code" data-bind-index="${index}">单独接入</button>` : ""}
        <button class="button button-secondary" data-bind-index="${index}">手动填写</button>
      </div>`}
    </article>`;
  }
  const group = (name, list) => list.length ? `<h4>${name} · ${list.length}</h4>${list.map(candidate).join("")}` : "";
  wrapper.innerHTML = group("可尝试接入", matched)
    + group("待手动确认", devices.filter(d => !d.printdock_registered && !canImport(d)))
    + group("已登记", devices.filter(d => d.printdock_registered));
}
const fleetFilters = $("#fleetFilters");
fleetFilters.innerHTML = Object.entries(fleetLabels).map(([key, label]) =>
  `<button type="button" data-filter="${key}" aria-controls="printerGrid">${key === "offline" ? "查看离线" : label}<b></b></button>`).join("");
fleetFilters.onclick = event => {
  const button = event.target.closest("[data-filter]");
  if (!button) return;
  fleetFilter = button.dataset.filter === fleetFilter ? "online" : button.dataset.filter;
  render();
  if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
    $("#printerGrid").animate([{ opacity: 0, transform: "translateY(4px)" }, { opacity: 1, transform: "none" }], { duration: 160, easing: "ease-out" });
  }
};

function renderFleet(printers, query, filter) {
  const keys = Object.keys(fleetLabels);
  const groups = Object.fromEntries(keys.map(k => [k, []]));
  for (const p of printers) {
    if (printerMatches(p, query, filter)) groups[availability(p)].push(p);
  }
  groups.online = keys.filter(k => k !== "online" && k !== "offline").flatMap(k => groups[k]);
  fleetFilters.hidden = !printers.length;
  for (const button of $$("button", fleetFilters)) {
    const key = button.dataset.filter;
    const selected = key === fleetFilter;
    const count = groups[key].length;
    button.hidden = !count && !selected && !["online", "ready", "offline"].includes(key);
    button.setAttribute("aria-pressed", String(selected));
    $("b", button).textContent = count;
  }
  const visible = groups[fleetFilter];
  $("#printerGrid").innerHTML = visible.map(renderPrinter).join("");
  $("#emptyState").classList.toggle("hidden", printers.length !== 0);
  $("#printerGrid").classList.toggle("hidden", !visible.length);
  $("#noMatches").classList.toggle("hidden", !printers.length || !!visible.length);
  $("#noMatches").textContent = fleetFilter === "online" && !visible.length && groups.offline.length
    ? "匹配的打印机均已离线，请点击「查看离线」。" : "没有符合条件的打印机";
  $("#listCount").textContent = visible.length;
  $("#navPrinterCount").textContent = printers.length;
  $("#statTotal").textContent = printers.length;
  $("#statOnline").textContent = printers.filter(p => availability(p) !== "offline").length;
  $("#statPrinting").textContent = printers.filter(p => availability(p) === "busy").length;
}

function render() {
  const { printers = [], accounts = [], bambu_studio: studio } = state.dashboard || {};
  const searchInput = $("#searchInput");
  const filterSelect = $("#filterSelect");
  const accountFilters = $("#accountFilters");
  const userOptions = accounts.map(a => `<option value="user:${esc(a.id)}">${esc(a.email)} · ${a.printer_count} 台</option>`).join("");
  if (accountFilters.dataset.options !== userOptions) {
    const previous = filterSelect.value;
    accountFilters.hidden = accounts.length === 0;
    accountFilters.innerHTML = userOptions;
    accountFilters.dataset.options = userOptions;
    if (Array.from(filterSelect.options).some(option => option.value === previous)) filterSelect.value = previous;
  }
  const query = searchInput?.value.trim() || ""; const filter = filterSelect?.value || "all";
  if (studio && !state.dashboard.remote) {
    const registered = studio.saved_devices.filter(d => d.registered).length;
    $("#studioSavedCount").textContent = studio.saved_device_count;
    $("#studioRegisteredCount").textContent = registered;
    $("#studioSavedOnlyCount").textContent = studio.saved_device_count - registered;
    $("#bambuStudioState").textContent = studio.installed ? "已安装" : "未检测到";
    $("#bambuStudioState").classList.toggle("source-state-good", studio.installed);
    $("#studioFlags").textContent = [
      studio.network_plugin ? "网络插件已安装" : "未检测到网络插件",
      studio.flags.multi_machine ? "多机模式" : "单机模式",
      `${studio.local_binding_count} 条 LAN 绑定`
    ].join(" · ");
    $("#studioDevices").innerHTML = studio.saved_devices.length ? studio.saved_devices.map(device => `
      <div class="studio-device-row"><span>${esc(device.model || "拓竹设备")} · ${esc(device.id)}</span>
      <span class="badge ${device.online ? "good" : ""}">${device.registered ? device.online ? "已接入 · 在线" : "已接入 · 未连接" : "仅保存"}</span></div>
    `).join("") : '<div class="studio-list-empty">未找到保存的设备记录</div>';
  }
  renderFleet(printers, query, filter);
  $("#statAccounts").textContent = accounts.length;
  $("#accountCount").textContent = accounts.length;
  $("#accountList").innerHTML = accounts.map(a => `<article class="account-row"><div class="account-logo">${icon("users")}</div><div class="account-info"><strong>${esc(a.email)}</strong><small>${esc(a.region)} · UID ${esc(a.uid || "已验证")}</small></div><div class="account-row-status"><span class="status-dot"></span>已连接</div><div class="account-row-actions"><button class="mini-button" data-account-devices="${esc(a.id)}">查看 ${a.printer_count} 台设备</button><button class="mini-button" data-cloud-history="${esc(a.id)}">云打印历史</button><button class="mini-button" data-sync-account="${esc(a.id)}">同步设备</button><button class="mini-button" data-remove-account="${esc(a.id)}">移除</button></div></article>`).join("");
  $("#accountEmpty").classList.toggle("hidden", accounts.length !== 0);
}
let dashboardRefresh, dashboardRevision = 0;
async function loadDashboard() {
  clearTimeout(dashboardRefresh);
  const revision = ++dashboardRevision;
  try {
    const data = await api("/api/dashboard");
    if (revision !== dashboardRevision) return;
    if (!Array.isArray(data.printers)) throw new Error("未取得设备列表。");
    data.printers.forEach(availability);
    state.dashboard = data;
    const { remote } = state.dashboard;
    $("#mobileAccess").hidden = false;
    $("#importLan").hidden = remote || data.paired || androidApp;
    if (remote && sessionStorage.getItem(mobileSession)) {
      sessionStorage.removeItem(mobileSession);
      location.reload();
      return;
    }
    document.body.classList.toggle("remote", remote);
    document.body.classList.add("ready");
    $("#workspaceLabel").textContent = data.paired ? "手机已授权" : remote ? "远程工作区" : "本机工作区";
    render();
    window.dispatchEvent(new Event("printdock:dashboard"));
    if (!remote) renderDiscovery();
    $("#serviceStatus").textContent = "正常";
    $(".status-dot").classList.add("online");
  } catch (error) {
    if (revision !== dashboardRevision) return;
    if (state.dashboard.printers.length) {
      for (const printer of state.dashboard.printers) {
        printer.availability = "offline";
        printer.availability_reason = "本机服务连接中断，请刷新状态";
        printer.online = false;
      }
      renderFleet(state.dashboard.printers, $("#searchInput").value.trim(), $("#filterSelect").value);
      window.dispatchEvent(new Event("printdock:dashboard"));
    }
    $("#serviceStatus").textContent = "离线";
    $(".status-dot").classList.remove("online");
    toast(error.message, "error");
  } finally {
    if (revision === dashboardRevision && !document.hidden) {
      const checking = state.dashboard.printers.some(p => p.availability === "checking");
      dashboardRefresh = setTimeout(loadDashboard, checking ? 4000 : 15000);
    }
  }
}
function openModal(tab = "lan") {
  $("#modalBackdrop").classList.remove("hidden"); selectTab(tab);
}
function dismiss(element, close) {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) return close();
  const animation = element.animate([{opacity:1},{opacity:0}], {duration:140,easing:"ease-out"});
  animation.onfinish = close;
}
function closeModal() {
  if (cloudBusy) return;
  dismiss($("#modalBackdrop"), () => {
    for (const input of $$('input[type="password"],#verificationCode')) input.value = "";
    $("#modalBackdrop").classList.add("hidden");
    $("#modalTabs").classList.remove("hidden");
    $("#scanPanel").classList.add("hidden");
    $("#lanForm").classList.add("active");
    $("#localApiForm").classList.remove("active");
    $("#linkBambuForm").classList.remove("active");
    $("#cloudForm").classList.remove("active");
    $("#lanForm [name=candidate_id]").value = "";
    $("#lanForm [name=serial]").required = true;
    $("#lanForm [name=serial]").placeholder = "例如 01P00…（机身或设置中查看）";
    $("#cloudAccount").value = "";
    $("#cloudError").textContent = $("#verifyError").textContent = "";
    updateLoginMethod();
  });
}
function selectTab(tab) {
  if (cloudBusy) return;
  state.activeTab = tab;
  $$(".modal-tab").forEach(button => button.classList.toggle("active", button.dataset.tab === tab));
  $("#lanForm").classList.toggle("active", tab === "lan");
  $("#localApiForm").classList.toggle("active", tab === "local-api");
  $("#linkBambuForm").classList.toggle("active", tab === "link-bambu");
  $("#cloudForm").classList.toggle("active", tab === "account");
  $("#modalTitle").textContent = tab === "lan" ? "添加拓竹 LAN 打印机" : tab === "local-api" ? "添加本机打印服务" : tab === "link-bambu" ? "绑定拓竹设备到 LAN" : "连接拓竹账号";
  $("#modalEyebrow").textContent = tab === "lan" ? "设备接入 · LAN" : tab === "local-api" ? "设备接入 · LOCAL API" : tab === "link-bambu" ? "设备接入 · BAMBU LAN" : "设备接入 · BAMBU ACCOUNT";
  if (tab === "account") {
    if (state.challenge) $("#verificationCode").focus();
    else updateLoginMethod();
  } else {
    $("#verificationCode").value = $("#passwordLabel input").value = "";
  }
}

let cloudBusy = false;
const challengeKey = "printdock.challenge";
const challengeLabels = {
  sms_code: ["短信验证码", "请输入拓竹发送到手机的短信验证码。"],
  email_code: ["邮箱验证码", "请输入拓竹发送的邮箱验证码。"],
  two_factor: ["验证器验证码", "请在绑定的验证器中查看拓竹账号的动态验证码。"]
};
function updateLoginMethod() {
  const china = $("#cloudRegion").value === "China";
  const account = $("#cloudAccount");
  account.type = china ? "text" : "email";
  account.placeholder = china ? "11 位手机号（可带 +86）或邮箱" : "请输入拓竹账号邮箱";
  $("#accountLabel").textContent = china ? "拓竹手机号或邮箱" : "拓竹账号邮箱";
  const byCode = $("#loginMethod").value === "code";
  $("#passwordLabel").hidden = $("#passwordLabel input").disabled = byCode;
  if (byCode) $("#passwordLabel input").value = "";
  $("#cloudSubmit").textContent = byCode ? (china && !account.value.includes("@") ? "发送短信验证码" : "发送邮箱验证码") : "登录";
  $("#cloudError").textContent = "";
}
function loginStep(challenge, message) {
  state.challenge = challenge;
  $("#cloudCredentials").hidden = $("#cloudCredentials").disabled = !!challenge;
  $("#cloudChallenge").hidden = $("#cloudChallenge").disabled = !challenge;
  $("#verificationCode").value = $("#passwordLabel input").value = "";
  $("#verifyError").textContent = "";
  if (!challenge) {
    sessionStorage.removeItem(challengeKey);
    updateLoginMethod();
    return;
  }
  const [label, hint] = challengeLabels[challenge];
  $("#challengeGraphic").innerHTML = icon(challenge === "email_code" ? "mail" : "shield-check");
  $("#challengeTitle").textContent = challenge === "two_factor" ? "双重验证" : "输入" + label;
  $("#challengeMessage").textContent = message || hint;
  $("#codeLabel").textContent = label;
  $("#verificationCode").focus();
}
function restoreChallenge() {
  const saved = sessionStorage.getItem(challengeKey);
  if (!saved) return;
  const [kind, since] = saved.split(":");
  const age = Date.now() - Number(since);
  if (!Object.hasOwn(challengeLabels, kind) || !(age >= 0 && age < 30 * 60 * 1000)) {
    sessionStorage.removeItem(challengeKey);
    return;
  }
  loginStep(kind);
  openModal("account");
}
function prettyError(error) { return error?.message || "请求失败，请检查本机服务。"; }
async function scanLocalNetwork(button = null) {
  const originalLabel = button?.innerHTML;
  discoveryBusy(true);
  if (button) button.textContent = "正在扫描…";
  try {
    const response = await api("/api/lan/discover", { method: "POST" });
    state.discovery = response;
    state.lastDiscoveryAt = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    $("#connectionSummary").textContent = "";
    renderDiscovery();
    return response;
  } catch (error) {
    toast(prettyError(error), "error");
    throw error;
  } finally {
    discoveryBusy(false);
    if (button) button.innerHTML = originalLabel;
  }
}
function bindDiscoveredDevice(device) {
  openModal("lan");
  const form = $("#lanForm");
  form.elements.candidate_id.value = device.candidate_id || "";
  form.elements.host.value = device.host || "";
  form.elements.serial.value = "";
  form.elements.serial.required = !device.serial_masked;
  form.elements.serial.placeholder = device.serial_masked ? `Studio 匹配 ${device.serial_masked}，可留空` : "未匹配本机 Studio；请手动填写序列号";
  form.elements.name.value = device.name || "Bambu 打印机";
  form.elements.model.value = device.model || "";
  $("#lanError").textContent = "";
}

function navigate() {
  const view = location.hash.slice(1);
  const target = $$(".nav-item").find(item => item.dataset.view === view && (!state.dashboard.remote || view !== "accounts")) || $(".nav-item");
  const update = () => {
    $$(".nav-item").forEach(item => item.classList.toggle("active", item === target));
    $$(".view").forEach(item => item.classList.toggle("active", item.id === target.dataset.view + "View"));
    $("#crumbCurrent").textContent = target.childNodes[1].textContent.trim();
    window.scrollTo(0, 0);
  };
  const project = new URLSearchParams(location.search).get("project");
  if (!project && document.startViewTransition && !matchMedia("(prefers-reduced-motion: reduce)").matches) document.startViewTransition(update);
  else update();
  if (["library", "history"].includes(target.dataset.view)) {
    if (view === "library" && /^[a-f0-9]{32}$/.test(project)) {
      history.replaceState(null,"","/#library");
      loadLibrary(project).then(() => {
        if (currentFile?.id !== project) return toast("未找到刚导入的工程，请刷新文件库。","error");
        $("#projectEditor").scrollIntoView({block:"start"});
      });
    } else loadLibrary();
  }
}
document.addEventListener("click", event => {
  const button = event.target.closest("[data-view], [data-go]");
  if (button) location.hash = button.dataset.view || button.dataset.go;
});
window.addEventListener("hashchange", navigate);
$("#importLan").onclick = () => {
  if (pending || state.dashboard.remote || state.dashboard.paired) return;
  showDialog("导入局域网配置", `<form id="transferForm" autocomplete="off">
    <p class="form-hint">只导入可信同事分享的设备、局域网访问码和预设。已有设备和预设会跳过。请在打印机所在的局域网内使用。</p>
    <label>加密配置文件<input type="file" accept=".pdock" name="package" required></label>
    <label>迁移口令<input type="password" name="code" required maxlength="60" autocomplete="off" placeholder="粘贴同事单独发来的口令"></label>
    <div id="transferPreview" role="status"></div>
    <div class="modal-actions"><button type="button" class="button button-secondary" data-close>取消</button>
    <button class="button button-primary" type="submit">预览配置</button></div></form>`);
  const form = $("#transferForm");
  let apply = false;
  const submit = $("button[type=submit]",form);
  form.oninput = () => {
    apply = false;
    $("#transferPreview").replaceChildren();
    submit.disabled = false;
    submit.textContent = "预览配置";
  };
  form.onsubmit = event => {
    event.preventDefault();
    runTask(apply ? "导入配置" : "验证配置", async () => {
      const source = form.elements.namedItem("package").files[0];
      if (!source || source.size > 1048576) throw new Error("请选择小于 1 MB 的 .pdock 文件");
      const file = await source.text();
      const result = await api("/api/transfer/import", {method:"POST",body:JSON.stringify({file,code:form.elements.code.value.trim(),apply})});
      const count = `${result.devices} 台设备、${result.presets} 个预设，跳过 ${result.skipped} 项`;
      if (!apply) {
        $("#transferPreview").textContent = "将新增 " + count + "。" + result.names.join("、");
        submit.textContent = "确认导入";
        submit.disabled = result.devices + result.presets === 0;
        apply = true;
        return;
      }
      form.reset();
      libraryDialog.close();
      await loadDashboard();
      toast("已导入 " + count + (result.reconnect ? "，请重启后核对连接。" : "。离线设备请在「查看离线」检查。"),"success");
    });
  };
  libraryDialog.addEventListener("close",()=>form.reset(),{once:true});
};
$("#mobileAccess").onclick = () => {
  if (pending) return;
  const { remote, paired } = state.dashboard;
  const revoke = '<button class="button button-secondary" id="revokePhone">撤销管理授权</button>';
  const logout = androidApp ? '<a class="button button-secondary" href="/_app/logout">退出登录</a>' :
    '<a class="button button-secondary" href="/android.apk" download>下载 Android 安装包</a>';
  const notice = "授权后可管理设备和拓竹账号、扫描电脑所在的局域网、读取 Studio 最近项目。远程操作经过你的 HTTPS 服务器。";
  if (remote) {
    showDialog("手机管理授权", `<p>常规打印无需配对。${notice}</p>
      <form id="pairForm"><label>电脑端配对码<input name="code" required autocomplete="off" autocapitalize="none" placeholder="12 位配对码" maxlength="14"></label>
      <p class="form-hint">在电脑端 PrintDock 右上角点盾牌图标，再点「生成配对码」。</p>
      <div class="modal-actions">${logout}<button class="button button-primary">配对</button></div></form>`);
    $("#pairForm").onsubmit = event => {
      event.preventDefault();
      const code = event.currentTarget.elements.code.value.replace(/[ -]/g, "");
      runTask("核对配对码", async () => {
        const result = await api("/api/mobile/pair", {method:"POST",body:JSON.stringify({code})});
        if (!/^[a-f0-9]{32}$/.test(result.token)) throw new Error("授权响应无效");
        sessionStorage.setItem(mobileSession, result.token);
        location.reload();
      });
    };
    return;
  }
  showDialog(paired ? "手机已授权" : "授权手机管理", `<p>${notice}</p>
    <p class="form-hint">只授权自己的手机。管理权限最长 8 小时，重启电脑端服务会失效。重新生成配对码会撤销旧授权。</p>
    <div id="pairCode" role="status"></div>
    <div class="modal-actions">${logout}${revoke}${paired ? "" : '<button class="button button-primary" id="issueCode">生成配对码</button>'}</div>`);
  if (!paired) $("#issueCode").onclick = () => runTask("生成配对码", async () => {
    const {code} = await api("/api/mobile/code",{method:"POST",body:"null"});
    const output = $("#pairCode");
    output.textContent = code.match(/.{4}/g).join(" ") + " · 3 分钟有效";
    setTimeout(() => { if (output.isConnected && output.textContent.startsWith(code.slice(0,4))) output.textContent = "配对码已到期"; }, 180000);
  });
  $("#revokePhone").onclick = () => runTask("撤销授权", async () => {
    await api("/api/mobile/revoke",{method:"POST",body:"null"});
    sessionStorage.removeItem(mobileSession);
    libraryDialog.close();
    if (paired) location.reload();
    else toast("已撤销手机管理权限和配对码","success");
  });
};
$("#refreshButton").addEventListener("click", () => {
  loadDashboard();
  if ($("#libraryView.active, #historyView.active")) loadLibrary();
});
$("#refreshSources").addEventListener("click", loadDashboard);
$("#scanSidebarButton").addEventListener("click", async () => {
  const button = $("#scanSidebarButton");
  try {
    const response = await scanLocalNetwork(button);
    toast(`发现 ${response.devices.length} 台拓竹局域网设备`);
  } catch (_) { /* scanLocalNetwork already displayed an error */ }
});
$("#searchInput").addEventListener("input", render);
$("#filterSelect").addEventListener("change", render);
$("#addPrinterButton").addEventListener("click", () => openModal("lan"));
$("#emptyAddButton").addEventListener("click", () => openModal("lan"));
$("#addAccountButton").addEventListener("click", () => openModal("account"));
$("#emptyAccountButton").addEventListener("click", () => openModal("account"));
$("#closeModal").addEventListener("click", closeModal);
$("#cancelLan").addEventListener("click", closeModal);
$("#cancelLocalApi").addEventListener("click", closeModal);
$("#cancelLinkBambu").addEventListener("click", closeModal);
$("#cancelCloud").addEventListener("click", closeModal);
$("#modalBackdrop").addEventListener("click", event => { if (event.target === $("#modalBackdrop")) closeModal(); });
$$(".modal-tab").forEach(button => button.addEventListener("click", () => selectTab(button.dataset.tab)));
$("#cloudRegion").onchange = $("#loginMethod").onchange = $("#cloudAccount").oninput = updateLoginMethod;
$("#backToCredentials").addEventListener("click", () => {
  loginStep("");
  $("#cloudAccount").focus();
});

$("#lanForm").addEventListener("submit", async event => {
  event.preventDefault(); const button = $("#lanForm button[type=submit]"); button.disabled = true; $("#lanError").textContent = "";
  try {
    const form = new FormData(event.currentTarget); const result = await api("/api/printers/manual", { method: "POST", body: JSON.stringify(Object.fromEntries(form.entries())) });
    const candidate = state.discovery?.devices.find(d => d.candidate_id === form.get("candidate_id"));
    if (candidate) candidate.printdock_registered = true;
    closeModal(); toast(result.message, "success"); await loadDashboard();
  } catch (error) { $("#lanError").textContent = prettyError(error); }
  finally { button.disabled = false; }
});
const serviceForm = $("#localApiForm");
function updateServiceType() {
  const isU1 = serviceForm.elements.adapter.value === "u1";
  const kx = serviceForm.elements.adapter.value === "anycubic";
  $("#httpModel").hidden = isU1 || kx;
  for (const field of ["name", "api_key"]) serviceForm.elements[field].closest("label").hidden = kx;
  $("#findKx").hidden = !kx;
  $("#kxResults").hidden = !kx;
  serviceForm.elements.base_url.placeholder = kx ? "填写打印机的局域网 IP" : "填写设备的 HTTP 地址及服务端口";
  $("#httpHelp").textContent = kx ? "在 Kobra X 上启用局域网模式，查找设备或输入 IP 地址。" : isU1 ? "填写快造 U1 的局域网 Moonraker 服务地址，可查看四个喷头的温度。"
    : "请填写本机可访问的局域网服务地址。";
  serviceForm.elements.name.placeholder = isU1 ? "快造 U1" : "例如工作室打印机";
}
serviceForm.elements.adapter.addEventListener("change", () => {
  for (const field of ["base_url", "api_key"]) serviceForm.elements[field].value = "";
  $("#localApiError").textContent = "";
  updateServiceType();
});
$("#findKx").onclick = async event => {
  const button = event.currentTarget;
  const results = $("#kxResults");
  results.replaceChildren();
  button.disabled = true;
  button.textContent = "正在查找 Kobra X…";
  $("#localApiError").textContent = "";
  try {
    const { devices } = await api("/api/anycubic/discover", { method: "POST" });
    if (!devices.length) results.textContent = "未收到设备广播，可直接填写 IP。";
    for (const device of devices) {
      const item = document.createElement("button");
      item.className = "button button-secondary";
      item.type = "button";
      item.textContent = device.name + " · " + device.host;
      item.onclick = () => { serviceForm.elements.base_url.value = device.host; };
      results.append(item);
    }
  } catch (error) {
    $("#localApiError").textContent = prettyError(error);
  } finally {
    button.disabled = false;
    button.textContent = "查找局域网内的 Kobra X";
  }
};
$("#addLocalApiButton").addEventListener("click", () => openModal("local-api"));
updateServiceType();
serviceForm.addEventListener("submit", async event => {
  event.preventDefault(); const button = $("#localApiForm button[type=submit]"); button.disabled = true; $("#localApiError").textContent = "";
  try {
    const values = Object.fromEntries(new FormData(event.currentTarget).entries());
    if (values.adapter === "u1") {
      values.adapter = "moonraker";
      values.model = "Snapmaker U1";
      if (!values.name.trim()) values.name = "快造 U1";
    }
    const result = values.adapter === "anycubic"
      ? await api("/api/printers/anycubic", { method: "POST", body: JSON.stringify({ host: values.base_url.trim() }) })
      : await api("/api/printers/http-adapter", { method: "POST", body: JSON.stringify(values) });
    closeModal(); toast(result.message, "success"); await loadDashboard();
  } catch (error) { $("#localApiError").textContent = prettyError(error); }
  finally { button.disabled = false; }
});
$("#linkBambuForm").addEventListener("submit", async event => {
  event.preventDefault(); const button = $("#linkBambuForm button[type=submit]"); button.disabled = true; $("#linkBambuError").textContent = "";
  try {
    const values = Object.fromEntries(new FormData(event.currentTarget).entries());
    await api("/api/bambu/link-printer", { method: "POST", body: JSON.stringify(values) });
    closeModal(); toast("已绑定本地 LAN，正在连接打印机。", "success"); await loadDashboard();
  } catch (error) { $("#linkBambuError").textContent = prettyError(error); }
  finally { button.disabled = false; }
});

$("#cloudForm").addEventListener("submit", async event => {
  event.preventDefault();
  if (cloudBusy || state.activeTab !== "account" || state.dashboard.remote !== false) return;
  const verify = !!state.challenge;
  const panel = verify ? $("#cloudChallenge") : $("#cloudCredentials");
  const error = verify ? $("#verifyError") : $("#cloudError");
  const button = verify ? $("#verifySubmit") : $("#cloudSubmit");
  const label = button.textContent;
  const body = verify ? { code: $("#verificationCode").value.trim() } : Object.fromEntries(new FormData(event.currentTarget));
  if (!verify && body.login_method === "code") delete body.password;
  cloudBusy = true;
  panel.disabled = true;
  button.textContent = verify ? "正在验证…" : body.login_method === "code" ? "正在发送…" : "正在登录…";
  error.textContent = "";
  try {
    const result = await api(verify ? "/api/bambu/verify" : "/api/bambu/login", {
      method: "POST", body: JSON.stringify(body)
    });
    if (Object.hasOwn(challengeLabels, result.challenge)) {
      // Only the step and its timestamp survive a refresh. The Rust server
      // validates the HttpOnly session and retains the actual challenge.
      loginStep(result.challenge, result.message);
      sessionStorage.setItem(challengeKey, result.challenge + ":" + Date.now());
    } else if (result.ok === true) {
      loginStep("");
      cloudBusy = false;
      closeModal();
      toast(result.message, "success");
      await loadDashboard();
    } else throw new Error("未收到有效登录结果，请重试。");
  } catch (failure) {
    error.textContent = prettyError(failure);
  } finally {
    cloudBusy = false;
    panel.disabled = panel.hidden;
    button.textContent = label;
    if (state.challenge) $("#verificationCode").focus();
  }
});
$("#cloudForm").addEventListener("keydown", event => {
  if (event.key !== "Enter" || event.isComposing || event.target.tagName !== "INPUT") return;
  event.preventDefault();
  if (!cloudBusy && !event.repeat) event.currentTarget.requestSubmit(state.challenge ? $("#verifySubmit") : $("#cloudSubmit"));
});
$("#scanButton").addEventListener("click", async () => {
  try {
    await scanLocalNetwork($("#scanButton"));
    $(".live-discovery-panel").scrollIntoView({ block: "nearest" });
  } catch (_) { /* scanLocalNetwork already displayed an error */ }
});
$("#closeScan").addEventListener("click", () => { $("#scanPanel").classList.add("hidden"); $("#lanForm").classList.add("active"); $("#modalTabs").classList.remove("hidden"); closeModal(); });
$("#manualFromScan").addEventListener("click", () => { $("#scanPanel").classList.add("hidden"); $("#lanForm").classList.add("active"); $("#modalTabs").classList.remove("hidden"); $("#modalTitle").textContent = "添加局域网打印机"; });
$("#scanResults").addEventListener("click", event => { const button = event.target.closest("[data-bind-index]"); if (!button) return; const device = state.discovery?.devices?.[Number(button.dataset.bindIndex)]; if (!device) return; $("#scanPanel").classList.add("hidden"); bindDiscoveredDevice(device); });
$("#scanResults").addEventListener("click", async event => { if (event.target.id !== "subnetScanButton") return; event.target.disabled=true; try { const result=await api("/api/lan/subnet-scan",{method:"POST",body:JSON.stringify({cidr:$("#cidrInput").value})}); $("#subnetResults").innerHTML=result.devices.length?result.devices.map(d=>`<div class="scan-result"><div><strong>${esc(d.host)}</strong><small>${d.ports.map(x=>"TCP "+x).join(" · ")} · 可能的拓竹设备</small></div><button class="mini-button" data-prefill-host="${esc(d.host)}" data-prefill-serial="" data-prefill-name="${esc(d.name)}">登记</button></div>`).join(""):`<p class="scan-empty">已扫描 ${result.scanned} 个地址，没有发现开放 MQTT 8883 的候选设备。</p>`;} catch(error){$("#scanError").textContent=prettyError(error);} finally{event.target.disabled=false;} });

$("#syncAllButton").addEventListener("click", async () => { const accounts = state.dashboard.accounts; if (!accounts.length) return toast("先连接拓竹账号。"); let count=0; for(const account of accounts){try{await api(`/api/accounts/${encodeURIComponent(account.id)}/refresh`,{method:"POST"});count++;}catch(error){toast(`${account.email}：${prettyError(error)}`,"error");}} await loadDashboard(); if(count) toast(`已同步 ${count} 个账号。`,"success"); });
$("#accountList").addEventListener("click", async event => { const sync=event.target.closest("[data-sync-account]"); const remove=event.target.closest("[data-remove-account]"); try { if(sync){sync.disabled=true;await api(`/api/accounts/${encodeURIComponent(sync.dataset.syncAccount)}/refresh`,{method:"POST"});await loadDashboard();toast("账号设备已同步。","success");} if(remove){if(!confirm("移除该账号的本机加密令牌和账号绑定？本地 IP 手动配置仍可保留。"))return;await api(`/api/accounts/${encodeURIComponent(remove.dataset.removeAccount)}`,{method:"DELETE"});await loadDashboard();toast("账号已移除。","success");}}catch(error){toast(prettyError(error),"error");}finally{if(sync)sync.disabled=false;} });
function discoveryBusy(busy) {
  $("#scanButton").disabled = busy;
  $("#scanSidebarButton").disabled = busy;
  $("#connectMatched").disabled = busy;
  $("#liveDevices").inert = busy;
}

async function importMatched(devices) {
  if (state.dashboard.remote || !devices.length || $("#connectMatched").disabled) return;
  discoveryBusy(true);
  const summary = $("#connectionSummary");
  let added = 0;
  let failed = 0;
  try {
    for (const device of devices) {
      if (!canImport(device)) continue;
      summary.textContent = `正在接入 ${added + failed + 1} / ${devices.length}`;
      try {
        await api("/api/printers/import-bambu-studio-lan", { method: "POST", body: JSON.stringify({ candidate_id: device.candidate_id }) });
        device.printdock_registered = true;
        delete device.importError;
        added++;
      } catch (error) {
        device.importError = error.message;
        failed++;
      }
    }
    summary.textContent = `登记成功 ${added} 台，失败 ${failed} 台。设备连接成功后显示在线。`;
    renderDiscovery();
    await loadDashboard();
    if (added) setTimeout(loadDashboard, 1800);
  } finally {
    discoveryBusy(false);
  }
}
$("#connectMatched").addEventListener("click", () => importMatched(state.discovery.devices.filter(canImport)));
$("#liveDevices").addEventListener("click", event => {
  const button = event.target.closest("[data-bind-index]");
  if (!button) return;
  const device = state.discovery.devices[Number(button.dataset.bindIndex)];
  if (device.printdock_registered) return;
  if (button.classList.contains("import-studio-code")) importMatched([device]);
  else bindDiscoveredDevice(device);
});
function printerDetails(printer) {
  if (pending) return toast("请等待当前操作完成。");
  const accounts = state.dashboard.accounts.filter(a => printer.account_ids.includes(a.id));
  const local = !state.dashboard.remote;
  showDialog("设备详情", `
    <h3>${esc(printer.name)}</h3>
    <p>${esc(printer.model)} · ${esc(printer.serial_masked)}</p>
    <p>${printer.host ? esc(printer.host) : "未设置局域网连接"}</p>
    ${accounts.length ? `<p>关联账号　${accounts.map(a => esc(a.email)).join("、")}</p>` : ""}
    <div class="modal-actions">
      ${local ? '<button class="button button-secondary danger-mini" id="removeDevice">移除设备</button>' : ""}
      <button class="button button-secondary" data-close>关闭</button>
    </div>`);
  if (local) $("#removeDevice").onclick = async () => {
    if (!confirm(`从 PrintDock 移除「${printer.name}」和本机连接凭据？不会停止正在进行的打印。`)) return;
    await runTask("移除设备", async () => {
      await api("/api/printers/" + encodeURIComponent(printer.id), { method: "DELETE" });
      libraryDialog.close();
      await loadDashboard();
      toast("已从本机移除设备", "success");
    });
  };
}
$("#printerGrid").addEventListener("click", async event => {
  const command=event.target.closest("[data-command]"); const light=event.target.closest("[data-light]"); const detail=event.target.closest("[data-detail]");
  try {
    if(command){const name=command.dataset.command;if(name==="stop"&&!confirm("确认停止当前打印任务？"))return;command.disabled=true;const result=await api(`/api/printers/${encodeURIComponent(command.dataset.id)}/command`,{method:"POST",body:JSON.stringify({command:name})});toast(result.message,"success");setTimeout(loadDashboard,900);}
    if(light){light.disabled=true;await api(`/api/printers/${encodeURIComponent(light.dataset.light)}/light`,{method:"POST",body:JSON.stringify({on:true})});toast("已发送仓内灯开启命令。","success");setTimeout(loadDashboard,800);}
    const bind = event.target.closest("[data-link-printer]");
    if(bind){const printer=state.dashboard.printers.find(p=>p.id===bind.dataset.linkPrinter);openModal("link-bambu");$("#linkBambuForm [name=printer_id]").value=printer.id;$("#linkBambuForm [name=host]").value=printer?.host||"";$("#linkBambuForm [name=access_code]").value="";}
    if(detail){const printer=state.dashboard.printers.find(p=>p.id===detail.dataset.id);if(detail.dataset.detail==="blocked")toast(`固件/签名状态：${printer?.firmware || "未知"}。新固件需要设备客户端证书与签名；当前版本不会绕过授权。`,"error");else if(detail.dataset.detail==="link")openModal(printer?.adapter && printer.adapter !== "bambu" ? "local-api" : "lan");else printerDetails(printer);}
  } catch(error){toast(prettyError(error),"error");} finally{if(command)command.disabled=false;if(light)light.disabled=false;}
});
$("#accountList").addEventListener("click", event => {
  const button = event.target.closest("[data-account-devices]");
  if (!button) return;
  $("#filterSelect").value = "user:" + button.dataset.accountDevices;
  $("#searchInput").value = "";
  fleetFilter = "online";
  render();
  location.hash = "devices";
});
window.addEventListener("keydown", event => { if (event.key === "Escape" && !$("#modalBackdrop").classList.contains("hidden")) closeModal(); });

window.addEventListener("DOMContentLoaded", () => loadDashboard().then(() => {
  const scanButton = $("#scanSidebarButton");
  if (location.hash) navigate();
  if (state.dashboard.remote === false) restoreChallenge();
  if (state.dashboard.remote === false && scanButton && !document.hidden) {
    scanLocalNetwork(scanButton).catch(() => {});
  }
}));
document.addEventListener("visibilitychange", () => {
  if (document.hidden) clearTimeout(dashboardRefresh);
  else loadDashboard();
});
// Never send a saved access code as part of an automatic discovery round.
window.setInterval(() => {
  const { remote, bambu_studio } = state.dashboard;
  if (remote !== false || !bambu_studio?.saved_devices.some(device => !device.saved_lan_endpoint)) return;
  const button = $("#scanSidebarButton");
  if (button.disabled || !$("#modalBackdrop").classList.contains("hidden")) return;
  scanLocalNetwork(button).catch(() => { /* scanLocalNetwork reports the error */ });
}, 120000);

window.previewStorage = async (printer, ticket, plate) => {
  try {
    const { openPreview } = await import("/static/toolpath.js");
    openPreview(printer, null, { ticket, plate });
  } catch (error) {
    toast("机内切片加载失败，" + error.message, "error");
  }
};
$("#printerGrid").addEventListener("click", async event => {
  const fileButton = event.target.closest("[data-storage]");
  if (fileButton) {
    const printer = state.dashboard.printers.find(p => p.id === fileButton.dataset.storage);
    if (printer) window.openStorage(printer);
    return;
  }
  const button = event.target.closest("[data-preview]");
  if (!button) return;
  const printer = state.dashboard.printers.find(p => p.id === button.dataset.preview);
  if (!printer) return;
  button.disabled = true;
  try {
    const { openPreview } = await import("/static/toolpath.js");
    openPreview(printer);
  } catch (error) {
    toast("3D 预览加载失败，" + error.message, "error");
  } finally {
    button.disabled = false;
  }
});
