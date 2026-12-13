// AndroScreen window. Talks to the Rust side through Tauri commands; the
// "changed" event says when to fetch the state again.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let state = null;
let pairingTimer = null;

function text(el, s) { el.textContent = s; }

function describeStatus(s, snap) {
  const st = s.status;
  if (!st.sharing) return ["", "Sharing is off", "Turn sharing on to let phones connect."];
  if (st.device) {
    const what = st.extend ? "as a second screen" : "mirroring your screen";
    const rate = st.fps > 0 ? ` · ${st.fps.toFixed(0)} fps · ${(st.kbps / 1000).toFixed(1)} Mbit/s` : "";
    return ["ok", `Connected to ${st.device}`, `${st.width}×${st.height} ${what}${rate}`];
  }
  if (!st.listening) return ["bad", "Not sharing", "AndroScreen could not start. See the message below."];
  const ways = [];
  if (s.settings.wifi) ways.push("on Wi-Fi");
  if (s.settings.usb) ways.push(st.usb && st.usb.Ok === null ? "on USB (phone found)" : "on USB");
  return ["wait", "Waiting for a phone",
    `Open AndroScreen on your phone and pick “${snap.pc_name}”. Phones can connect ${ways.join(" or ") || "nowhere: turn on Wi-Fi or USB"}.`];
}

function formatDate(secs) {
  if (!secs) return "";
  return "paired " + new Date(secs * 1000).toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

function render() {
  const s = state;
  text($("pc-name"), s.pc_name);
  text($("version"), `AndroScreen ${s.version}`);
  text($("fingerprint"), s.fingerprint);

  const [dot, title, detail] = describeStatus(s, s);
  $("status-dot").className = "dot " + dot;
  text($("status-title"), title);
  text($("status-detail"), detail);
  text($("share-toggle"), s.status.sharing ? "Stop sharing" : "Start sharing");
  $("share-toggle").className = s.status.sharing ? "" : "primary";

  const usbErr = s.status.sharing && s.status.listening && !s.status.device && s.settings.usb
    && s.status.usb && s.status.usb.Err;
  $("usb-note").classList.toggle("hidden", !usbErr);
  text($("usb-note"), usbErr ? "USB: " + usbErr : "");

  const errors = [];
  if (s.status.error) errors.push(s.status.error);
  if (s.status.notice && s.status.device) errors.push(s.status.notice);
  $("error-banner").classList.toggle("hidden", errors.length === 0);
  text($("error-banner"), errors.join("\n"));

  // Don't overwrite a field the person is editing.
  const active = document.activeElement;
  const set = (el, fn) => { if (el !== active) fn(el); };
  for (const r of document.querySelectorAll("input[name=mode]")) r.checked = r.value === s.settings.mode;
  const extendRadio = document.querySelector("input[name=mode][value=extend]");
  extendRadio.disabled = !s.windows;
  $("extend-note").classList.toggle("hidden", s.windows);
  $("display-field").classList.toggle("hidden", s.settings.mode === "extend");

  const sel = $("display");
  if (sel !== active) {
    sel.replaceChildren(...(s.displays.length ? s.displays : ["Main monitor"]).map((d, i) => {
      const o = document.createElement("option");
      o.value = i; o.textContent = d; return o;
    }));
    sel.value = s.settings.display;
  }
  set($("fps"), (el) => el.value = String(s.settings.fps));
  set($("bitrate"), (el) => {
    el.value = String(s.settings.bitrate_kbps);
    if (el.value !== String(s.settings.bitrate_kbps)) {
      const o = document.createElement("option");
      o.value = s.settings.bitrate_kbps; o.textContent = `${s.settings.bitrate_kbps / 1000} Mbit/s`;
      el.append(o); el.value = o.value;
    }
  });
  $("allow-input").checked = s.settings.allow_input;
  $("share-clipboard").checked = s.settings.share_clipboard;
  $("wifi").checked = s.settings.wifi;
  $("discovery").checked = s.settings.discovery;
  $("discovery").disabled = !s.settings.wifi;
  $("usb").checked = s.settings.usb;
  set($("adb-path"), (el) => el.value = s.settings.adb_path);
  set($("port"), (el) => el.value = s.settings.port);
  $("autostart").checked = s.autostart;
  $("share-on-launch").checked = s.settings.start_sharing_on_launch;

  const list = $("paired-list");
  if (s.paired.length === 0) {
    const li = document.createElement("li");
    li.className = "empty"; li.textContent = "No phones paired yet.";
    list.replaceChildren(li);
  } else {
    list.replaceChildren(...s.paired.map((p, i) => {
      const li = document.createElement("li");
      const name = document.createElement("span"); name.className = "name"; name.textContent = p.name;
      const when = document.createElement("span"); when.className = "when"; when.textContent = formatDate(p.paired_at);
      const rm = document.createElement("button"); rm.className = "danger"; rm.textContent = "Remove";
      rm.onclick = async () => {
        if (confirm(`Remove ${p.name}? It will have to pair again.`)) {
          await invoke("remove_paired", { index: i });
        }
      };
      li.append(name, when, rm); return li;
    }));
  }

  const log = $("log");
  const atBottom = log.scrollTop + log.clientHeight >= log.scrollHeight - 8;
  text(log, s.log.join("\n"));
  if (atBottom) log.scrollTop = log.scrollHeight;

  renderPairing(s.pairing);
}

function renderPairing(req) {
  const modal = $("pairing");
  if (!req) {
    modal.classList.add("hidden");
    clearInterval(pairingTimer); pairingTimer = null;
    modal.dataset.id = "";
    return;
  }
  if (modal.dataset.id === String(req.id)) return;
  modal.dataset.id = String(req.id);
  text($("pair-device"), req.device);
  text($("pair-code"), req.code);
  modal.classList.remove("hidden");
  const end = Date.now() + req.timeout_secs * 1000;
  clearInterval(pairingTimer);
  const tick = () => {
    const left = Math.max(0, Math.round((end - Date.now()) / 1000));
    text($("pair-timer"), `This request expires in ${left} s.`);
  };
  tick(); pairingTimer = setInterval(tick, 1000);
  $("pair-decline").focus();
}

async function refresh() {
  state = await invoke("get_state");
  render();
}

async function save(patch) {
  const settings = { ...state.settings, ...patch };
  try {
    await invoke("save_settings", { settings });
  } catch (e) {
    alert("Could not save settings: " + e);
  }
  await refresh();
}

function wire() {
  for (const b of document.querySelectorAll(".tabs button")) {
    b.onclick = () => {
      for (const x of document.querySelectorAll(".tabs button")) x.classList.toggle("active", x === b);
      for (const t of document.querySelectorAll(".tab")) t.classList.toggle("hidden", t.id !== "tab-" + b.dataset.tab);
    };
  }
  $("share-toggle").onclick = async () => {
    $("share-toggle").disabled = true;
    try { await invoke("set_sharing", { on: !state.status.sharing }); }
    finally { $("share-toggle").disabled = false; await refresh(); }
  };
  for (const r of document.querySelectorAll("input[name=mode]")) r.onchange = () => save({ mode: r.value });
  $("display").onchange = (e) => save({ display: Number(e.target.value) });
  $("fps").onchange = (e) => save({ fps: Number(e.target.value) });
  $("bitrate").onchange = (e) => save({ bitrate_kbps: Number(e.target.value) });
  $("allow-input").onchange = (e) => save({ allow_input: e.target.checked });
  $("share-clipboard").onchange = (e) => save({ share_clipboard: e.target.checked });
  window.__TAURI__.event.listen("send-result", (e) => text($("send-result"), e.payload));
  $("send-files").onclick = async () => {
    const out = $("send-result");
    try { text(out, await invoke("pick_and_send_files")); }
    catch (e) { text(out, String(e)); }
  };
  $("wifi").onchange = (e) => save({ wifi: e.target.checked });
  $("discovery").onchange = (e) => save({ discovery: e.target.checked });
  $("usb").onchange = (e) => save({ usb: e.target.checked });
  $("allow-networks").onclick = async () => {
    const out = $("allow-result");
    text(out, "Confirm the Windows prompt…");
    try { text(out, await invoke("allow_all_networks")); }
    catch (e) { text(out, String(e)); }
  };
  $("adb-path").onchange = (e) => save({ adb_path: e.target.value.trim() || "adb" });
  $("port").onchange = (e) => {
    const p = Number(e.target.value);
    if (p >= 1024 && p <= 65535) save({ port: p }); else render();
  };
  $("share-on-launch").onchange = (e) => save({ start_sharing_on_launch: e.target.checked });
  $("autostart").onchange = async (e) => {
    try { await invoke("set_autostart", { on: e.target.checked }); }
    catch (err) { alert("Could not change this: " + err); }
    await refresh();
  };
  const answer = async (accept) => {
    const id = Number($("pairing").dataset.id);
    if (id) await invoke("answer_pairing", { id, accept });
  };
  $("pair-accept").onclick = () => answer(true);
  $("pair-decline").onclick = () => answer(false);
}

wire();
listen("changed", () => refresh());
refresh();
// Keep the activity log and stats fresh.
setInterval(refresh, 2000);
