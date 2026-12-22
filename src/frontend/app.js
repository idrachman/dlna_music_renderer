const form = document.querySelector("#settings-form");
const nameInput = document.querySelector("#renderer-name");
const portInput = document.querySelector("#renderer-port");
const backendSelect = document.querySelector("#audio-backend");
const deviceSelect = document.querySelector("#output-device");
const deviceCount = document.querySelector("#device-count");
const statusMessage = document.querySelector("#status");
const saveButton = document.querySelector("#save-button");
const restartButton = document.querySelector("#restart-button");
const shutdownButton = document.querySelector("#shutdown-button");
const shutdownWrapper = document.querySelector("#shutdown-wrapper");
const settingsLocation = document.querySelector("#settings-location");
const versionLabel = document.querySelector("#app-version");
const supportedFormats = document.querySelector("#supported-formats");
const nowPlayingState = document.querySelector("#now-playing-state");
const nowPlayingArtist = document.querySelector("#now-playing-artist");
const nowPlayingTitle = document.querySelector("#now-playing-title");
const nowPlayingDuration = document.querySelector("#now-playing-duration");
const nowPlayingProgress = document.querySelector("#now-playing-progress");
const nowPlayingProgressFill = document.querySelector("#now-playing-progress-fill");
const nowPlayingElapsed = document.querySelector("#now-playing-elapsed");
const nowPlayingRemaining = document.querySelector("#now-playing-remaining");
const nowPlayingFormat = document.querySelector("#now-playing-format");
const nowPlayingError = document.querySelector("#now-playing-error");
const nowPlayingProtocol = document.querySelector("#now-playing-protocol");
const queueScroll = document.querySelector("#queue-scroll");
const queueRows = document.querySelector("#queue-rows");
const exclusiveWarning = document.querySelector("#exclusive-warning");
let currentConfig;
// The user's own choices, kept while a backend or Exclusive mode overrides
// the switch, and restored when it no longer does.
let wasapiExclusive = true;
let dopChoice = false;

const NOW_PLAYING_INTERVAL_MS = 2000;
const STATE_LABELS = {
  playing: "Playing",
  paused: "Paused",
  stopped: "Stopped",
  idle: "Nothing playing",
};

const PROTOCOL_BADGES = {
  openhome: { src: "/assets/openhome.png", label: "Controlled via OpenHome" },
  upnp: { src: "/assets/upnp.png", label: "Controlled via DLNA / UPnP AV" },
};

const PROTOCOL_NAMES = { openhome: "OpenHome", upnp: "DLNA" };

// One indicator in the header panel: a dot that is lit when `active`.
function setIndicator(id, text, active) {
  const item = document.querySelector(`#${id}`);
  item.classList.toggle("active", active);
  item.querySelector(".status-value").textContent = text;
}

// Whether DSD is accepted, and whether the saved device is held exclusively.
function showSettingsStatus() {
  const { dop, dop_enabled: dopEnabled } = currentConfig;
  const dopText = dopEnabled ? "On" : dop ? "Off (needs Exclusive)" : "Off";
  setIndicator("status-dop", dopText, dopEnabled);
  const { exclusive, may_convert: mayConvert } = currentConfig;
  const exclusiveText = mayConvert ? "On, may convert" : "On";
  setIndicator("status-exclusive", exclusive ? exclusiveText : "Off (not bit-perfect)", exclusive);
}

function setSwitch(name, on, disabled) {
  form.elements[name].value = on ? "on" : "off";
  for (const radio of form.elements[name]) radio.disabled = disabled;
}

// Only WASAPI can share the device. ASIO and CoreAudio are always exclusive,
// and ALSA goes by the device chosen. DoP cannot pass the Windows mixer, so
// it is turned off while WASAPI is shared.
function updateAudioSwitches() {
  const backend = backendSelect.value;
  if (backend === "wasapi") {
    setSwitch("exclusive", wasapiExclusive, false);
  } else if (backend === "alsa") {
    const access = deviceSelect.selectedOptions[0]?.dataset.access;
    setSwitch("exclusive", Boolean(access) && access !== "Shared", true);
  } else {
    setSwitch("exclusive", true, true);
  }
  const shared = backend === "wasapi" && !wasapiExclusive;
  exclusiveWarning.hidden = !shared;
  setSwitch("dop", !shared && dopChoice, shared);
}

function showProtocol(protocol) {
  const name = PROTOCOL_NAMES[protocol];
  setIndicator("status-protocol", name || "None yet", Boolean(name));
  const badge = PROTOCOL_BADGES[protocol];
  nowPlayingProtocol.hidden = !badge;
  if (!badge) return;
  if (nowPlayingProtocol.getAttribute("src") !== badge.src) {
    nowPlayingProtocol.src = badge.src;
  }
  nowPlayingProtocol.alt = badge.label;
  nowPlayingProtocol.title = badge.label;
}

const sleep = (milliseconds) => new Promise((resolve) => setTimeout(resolve, milliseconds));

function showStatus(message, isError = false) {
  statusMessage.textContent = message;
  statusMessage.classList.toggle("error", isError);
}

async function requestJson(url, options) {
  const response = await fetch(url, options);
  const body = await response.json();
  if (!response.ok) {
    throw new Error(body.error || `Request failed (${response.status})`);
  }
  return body;
}

// Bumped on every device request, so a slow reply for a backend the user has
// since switched away from is dropped instead of overwriting the newer list.
let deviceRequestId = 0;

async function loadDevices(selectedDevice) {
  const requestId = ++deviceRequestId;
  const backend = backendSelect.value;
  // ALSA's default device goes through the system mixer.
  const systemDefault = backend === "alsa" ? "System default (Shared)" : "System default";
  const defaultOption = new Option(systemDefault, "");
  if (backend === "alsa") defaultOption.dataset.access = "Shared";
  deviceSelect.replaceChildren(defaultOption);
  deviceSelect.disabled = true;
  deviceCount.textContent = "Searching for output devices...";

  try {
    const devices = await requestJson(
      `/api/devices?backend=${encodeURIComponent(backend)}`,
      { cache: "no-store" },
    );
    if (requestId !== deviceRequestId) return;
    for (const device of devices) {
      const suffix = device.is_default ? " (system default)" : "";
      const access = device.access ? ` (${device.access})` : "";
      const option = new Option(`${device.name}${suffix}${access}`, device.name);
      if (device.access) option.dataset.access = device.access;
      deviceSelect.add(option);
    }
    if (selectedDevice && !devices.some((device) => device.name === selectedDevice)) {
      deviceSelect.add(new Option(`${selectedDevice} (not currently available)`, selectedDevice));
    }
    deviceSelect.value = selectedDevice || "";
    deviceSelect.disabled = false;
    updateAudioSwitches();
    deviceCount.textContent = devices.length === 1
      ? "1 output device found on this computer."
      : `${devices.length} output devices found on this computer.`;
  } catch (error) {
    if (requestId !== deviceRequestId) return;
    deviceCount.textContent = error.message;
    showStatus("Could not load output devices.", true);
  }
}

async function initialize() {
  try {
    currentConfig = await requestJson("/api/config");
    versionLabel.textContent = currentConfig.version;
    supportedFormats.replaceChildren(
      ...currentConfig.supported_formats.map((format) => {
        const item = document.createElement("li");
        item.textContent = format;
        return item;
      }),
    );
    nameInput.value = currentConfig.renderer_name;
    portInput.value = currentConfig.renderer_port;
    dopChoice = currentConfig.dop;
    wasapiExclusive = currentConfig.exclusive_setting;
    showSettingsStatus();
    showServiceShutdown(currentConfig.service_stop_command);
    showSettingsLocation(currentConfig.config_path);
    document.querySelector("#default-port").textContent = currentConfig.default_port;

    backendSelect.replaceChildren(
      ...currentConfig.available_backends.map((backend) => new Option(backend.toUpperCase(), backend)),
    );
    if (currentConfig.available_backends.length === 0) {
      backendSelect.add(new Option("No audio backend available", ""));
      backendSelect.disabled = true;
      deviceSelect.disabled = true;
      deviceCount.textContent = "No audio backend is available in this build.";
    } else {
      backendSelect.value = currentConfig.backend;
      updateAudioSwitches();
      await loadDevices(currentConfig.output_device);
    }
  } catch (error) {
    showStatus(`Could not load settings: ${error.message}`, true);
    saveButton.disabled = true;
  }
}

function formatDuration(totalSeconds) {
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = String(totalSeconds % 60).padStart(2, "0");
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}`
    : `${minutes}:${seconds}`;
}

function showProgress(position, duration) {
  const percent = duration > 0 ? Math.min(100, (position / duration) * 100) : 0;
  nowPlayingProgressFill.style.width = `${percent}%`;
  // Without a track, both times read 0:00.
  const known = duration > 0;
  nowPlayingElapsed.textContent = formatDuration(known ? Math.min(position, duration) : 0);
  nowPlayingRemaining.textContent = `-${formatDuration(known ? Math.max(0, duration - position) : 0)}`;
  nowPlayingProgress.setAttribute("aria-valuenow", String(Math.round(percent)));
  nowPlayingProgress.setAttribute(
    "aria-valuetext",
    duration > 0 ? `${formatDuration(position)} of ${formatDuration(duration)}` : "Unknown length",
  );
}

async function refreshNowPlaying() {
  if (document.hidden) return;
  try {
    const track = await requestJson("/api/now-playing", { cache: "no-store" });
    const idle = track.state === "idle";
    nowPlayingState.textContent = STATE_LABELS[track.state] || track.state;
    nowPlayingState.classList.toggle("idle", idle);
    nowPlayingArtist.textContent = idle ? "—" : track.artist || "Unknown artist";
    nowPlayingTitle.textContent = idle ? "—" : track.title || "Unknown title";
    nowPlayingDuration.textContent = track.duration_seconds == null
      ? "—"
      : formatDuration(track.duration_seconds);
    showProgress(idle ? 0 : track.position_seconds, track.duration_seconds);
    nowPlayingFormat.textContent = idle || !track.format ? "—" : track.format;
    nowPlayingError.textContent = track.error || "";
    nowPlayingError.hidden = !track.error;
    showProtocol(track.protocol);
  } catch {
    // The renderer may be restarting; the next poll will catch up.
  }
}

// A request that never settles would leave `queueBusy` set for good.
const QUEUE_TIMEOUT_MS = 10000;
let queueVersion = "";
let queueCurrentId;
let queueBusy = false;

function queueRow(track) {
  const row = document.createElement("tr");
  row.classList.toggle("current", track.current);
  if (track.current) row.setAttribute("aria-current", "true");
  const cells = [
    ["queue-marker", track.current ? "\u25B6" : ""],
    ["", track.artist || "Unknown artist"],
    ["", track.title || "Unknown title"],
    ["queue-duration", track.duration_seconds == null ? "—" : formatDuration(track.duration_seconds)],
  ];
  for (const [className, text] of cells) {
    const cell = row.insertCell();
    cell.className = className;
    cell.textContent = text;
  }
  return row;
}

// The page asks every time, but the tracks only come when they have changed,
// so the table (and where it is scrolled to) is otherwise left alone.
async function refreshQueue() {
  if (document.hidden || queueBusy) return;
  queueBusy = true;
  try {
    const queue = await requestJson(
      `/api/queue?version=${encodeURIComponent(queueVersion)}`,
      { cache: "no-store", signal: AbortSignal.timeout(QUEUE_TIMEOUT_MS) },
    );
    if (!queue.tracks) return;
    queueVersion = queue.version;
    queueRows.replaceChildren(...queue.tracks.map(queueRow));

    const current = queue.tracks.find((track) => track.current);
    if (current && current.id !== queueCurrentId) {
      const row = queueRows.querySelector("tr.current");
      const header = queueScroll.querySelector("thead").offsetHeight;
      queueScroll.scrollTop += row.getBoundingClientRect().top
        - queueScroll.getBoundingClientRect().top - header;
    }
    queueCurrentId = current?.id;
  } catch {
    // The renderer may be restarting; the next poll will catch up.
  } finally {
    queueBusy = false;
  }
}

// Every backend change re-lists the devices. Switching back to the saved
// backend preselects the saved device again.
backendSelect.addEventListener("change", () => {
  const saved = backendSelect.value === currentConfig.backend
    ? currentConfig.output_device
    : undefined;
  updateAudioSwitches();
  loadDevices(saved);
});

deviceSelect.addEventListener("change", updateAudioSwitches);

for (const radio of form.elements.exclusive) {
  radio.addEventListener("change", () => {
    wasapiExclusive = form.elements.exclusive.value === "on";
    updateAudioSwitches();
  });
}

for (const radio of form.elements.dop) {
  radio.addEventListener("change", () => {
    dopChoice = form.elements.dop.value === "on";
  });
}

async function saveConfig() {
  if (!form.reportValidity()) return;

  saveButton.disabled = true;
  try {
    currentConfig = await requestJson("/api/config", {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({
        renderer_name: nameInput.value,
        renderer_port: Number(portInput.value),
        backend: backendSelect.value,
        output_device: deviceSelect.value || null,
        dop: form.elements.dop.value === "on",
        exclusive: form.elements.exclusive.value === "on",
      }),
    });
    nameInput.value = currentConfig.renderer_name;
    showSettingsStatus();
    return true;
  } catch (error) {
    showStatus(error.message, true);
    return false;
  }
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  showStatus("Saving...");
  if (await saveConfig()) {
    showStatus("Configuration saved. Restart to apply port or audio changes.");
  }
  saveButton.disabled = false;
});

restartButton.addEventListener("click", async () => {
  saveButton.disabled = true;
  restartButton.disabled = true;
  showStatus("Saving configuration before restart...");
  if (!(await saveConfig())) {
    saveButton.disabled = false;
    restartButton.disabled = false;
    return;
  }

  showStatus("Restarting renderer...");
  try {
    await requestJson("/api/restart", { method: "POST" });
  } catch (error) {
    showStatus(`Waiting for renderer to restart... (${error.message})`);
  }

  const targetUrl = new URL(window.location.href);
  targetUrl.port = String(currentConfig.renderer_port);
  targetUrl.pathname = "/";
  targetUrl.search = "";
  targetUrl.hash = "";
  const targetOrigin = targetUrl.origin;
  const deadline = Date.now() + 45000;

  while (Date.now() < deadline) {
    await sleep(500);
    try {
      const response = await fetch(new URL("/api/config", targetUrl), {
        cache: "no-store",
        mode: targetOrigin === window.location.origin ? "same-origin" : "no-cors",
      });
      if (response.ok || response.type === "opaque") {
        window.location.assign(targetUrl.href);
        return;
      }
    } catch {
      // The server is expected to be unreachable while its process restarts.
    }
  }

  showStatus("The renderer has not returned yet. Refresh the page once it is running.", true);
  saveButton.disabled = false;
  restartButton.disabled = false;
});

// The settings file this renderer really uses: it differs between Windows,
// macOS, a Linux package install and a renderer run by hand.
function showSettingsLocation(path) {
  if (!path) return;
  const file = document.createElement("code");
  file.textContent = path;
  settingsLocation.replaceChildren("Settings are stored in ", file, ".");
}

// Running as a systemd service (Linux), Shutdown would only have the
// service start the renderer again, so the button is off and its hover text
// says how to stop the service.
function showServiceShutdown(stopCommand) {
  const locked = Boolean(stopCommand);
  shutdownButton.disabled = locked;
  shutdownButton.classList.toggle("service-locked", locked);
  shutdownWrapper.title = locked
    ? `Running as a service. To stop it, run: ${stopCommand}`
    : "";
}

shutdownButton.addEventListener("click", async () => {
  if (!window.confirm("Shut down the renderer? It will need to be started again manually.")) {
    return;
  }
  saveButton.disabled = true;
  restartButton.disabled = true;
  shutdownButton.disabled = true;
  showStatus("Shutting down renderer...");
  try {
    await requestJson("/api/shutdown", { method: "POST" });
    showStatus("Renderer has been shut down. You can close this page.");
  } catch (error) {
    showStatus(`Could not shut down the renderer: ${error.message}`, true);
    saveButton.disabled = false;
    restartButton.disabled = false;
    shutdownButton.disabled = shutdownButton.classList.contains("service-locked");
  }
});

initialize();
refreshNowPlaying();
refreshQueue();
setInterval(refreshNowPlaying, NOW_PLAYING_INTERVAL_MS);
setInterval(refreshQueue, NOW_PLAYING_INTERVAL_MS);
document.addEventListener("visibilitychange", refreshNowPlaying);
document.addEventListener("visibilitychange", refreshQueue);

function setPanel(toggle, open) {
  const panel = document.getElementById(toggle.getAttribute("aria-controls"));
  const label = toggle.getAttribute("aria-label").replace(/^(Expand|Collapse) /, "");
  toggle.setAttribute("aria-expanded", String(open));
  toggle.setAttribute("aria-label", `${open ? "Collapse" : "Expand"} ${label}`);
  panel.hidden = !open;
}

document.querySelectorAll(".panel-toggle").forEach((toggle) => {
  toggle.addEventListener("click", () => {
    setPanel(toggle, toggle.getAttribute("aria-expanded") !== "true");
  });
});

// A collapsed panel must not block form validation: reveal it when a field inside is invalid.
form.addEventListener("invalid", (event) => {
  const panel = event.target.closest(".panel-body");
  if (panel && panel.hidden) {
    setPanel(document.querySelector(`[aria-controls="${panel.id}"]`), true);
  }
}, true);
