// M0 shell frontend: polls `daemon_status` (backend performs real JSON-RPC) every 2 s.
const invoke = window.__TAURI__?.core?.invoke;

const $ = (id) => document.getElementById(id);
let timer = null;
let inFlight = false;

function setDot(cls) {
  $("dot").className = "dot " + cls;
}

function render(s) {
  $("raw-json").textContent = JSON.stringify(s, null, 2);
  if (s.connected) {
    setDot("ok");
    $("phase").textContent = "已连接";
    const ver = s.daemon_version || "?";
    const proto = s.protocol_version != null ? ` (协议 v${s.protocol_version})` : "";
    $("daemon-version").textContent = `daemon ${ver}${proto} · pid ${s.pid ?? "?"}`;
    const r = s.resource || {};
    const ocr = r.ocr || {};
    const ocrText = ocr.rec_version ? ` · OCR ${ocr.rec_version}` : "";
    $("resource-info").textContent =
      `resource ${r.client_variant ?? "?"} · ${r.node_count ?? "?"} 节点 / ${r.template_count ?? "?"} 模板` +
      (r.warnings != null ? ` · ${r.warnings} 警告` : "") +
      ocrText;
    $("error-box").hidden = true;
  } else if (s.phase === "no_discovery") {
    setDot("warn");
    $("phase").textContent = "daemon 未运行";
    $("daemon-version").textContent = "等待启动 maad…";
    $("resource-info").textContent = "每 2 秒自动探测发现文件";
    showError(s.last_error);
  } else {
    setDot("err");
    $("phase").textContent = "daemon 不可达";
    $("daemon-version").textContent = `pid ${s.pid ?? "?"} · ${s.ws_url ?? ""}`;
    $("resource-info").textContent = "等待 daemon 重启并自动重连…";
    showError(s.last_error);
  }
}

function showError(msg) {
  if (!msg) {
    $("error-box").hidden = true;
    return;
  }
  $("error-box").hidden = false;
  $("error-text").textContent = msg;
}

async function poll() {
  if (inFlight) return;
  if (!invoke) {
    setDot("err");
    $("phase").textContent = "不在 Tauri 运行时中";
    return;
  }
  inFlight = true;
  try {
    const s = await invoke("daemon_status");
    render(s);
  } catch (e) {
    setDot("err");
    $("phase").textContent = "调用后端失败";
    showError(String(e));
  } finally {
    inFlight = false;
  }
}

window.addEventListener("DOMContentLoaded", () => {
  $("refresh").addEventListener("click", () => poll());
  poll();
  timer = setInterval(poll, 2000);
});

window.addEventListener("beforeunload", () => {
  if (timer) clearInterval(timer);
});