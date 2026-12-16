// DZBridgeSystem dashboard: cluster globe (three.js, Natural Earth basemap) + administration.
import * as THREE from "/three.module.min.js";

// ── Language: English by default, French when the browser asks for it (or ?lang=fr) ──
const LANG = (new URLSearchParams(location.search).get("lang") || navigator.language || "en").toLowerCase().startsWith("fr") ? "fr" : "en";
document.documentElement.lang = LANG;
const FR = {
  "World of {0}": "Le monde de {0}",
  "autumn": "automne", "summer": "été", "winter": "hiver", "arid spring": "printemps aride",
  "Republic of Chernarus · Green Sea": "République de Chernarus · Mer Verte",
  "Livonia · Eastern Europe": "Livonia · Europe de l'Est",
  "Volcanic archipelago · off Kamchatka": "Archipel volcanique · large du Kamtchatka",
  "Nasdara Province · Takistan": "Province de Nasdara · Takistan",
  "failed: {0}": "échec : {0}",
  "Status": "État", "Start": "Démarrer", "Stop": "Arrêter",
  "Stop {0}? (refused while a trip is in progress)": "Arrêter {0} ? (refusé si un voyage est en cours)",
  "trips, server, mods, config": "voyages, serveur, mods, config",
  "mods, keys, config · no travel": "mods, clés, config · aucun voyage",
  "Link to this server's PC": "Liaison avec le PC de ce serveur",
  "Host {0}: apply this change?\nThe simulation is shown in the console; the config is saved before writing.": "Hôte {0} : appliquer ce changement ?\nLa simulation est affichée dans la console ; la config est sauvegardée avant l'écriture.",
  "Link": "Liaison",
  "Type": "Type",
  "Address": "Adresse",
  "Cancel": "Annuler",
  "Save": "Enregistrer",
  "No password here: FTP credentials stay in the netrc file on the Pi.": "Pas de mot de passe ici : les identifiants FTP restent dans le fichier netrc du Pi.",
  "ONLINE": "EN LIGNE", "OFFLINE": "HORS LIGNE", "STATUS UNKNOWN": "ÉTAT INCONNU", "NOT MANAGED": "NON PILOTÉ",
  "waiting…": "en attente…",
  "updated {0}": "mis à jour {0}",
  "Pi unreachable (SSH tunnel?)": "Pi injoignable (tunnel SSH ?)",
  "The world of DZBridgeSystem": "Le monde de DZBridgeSystem",
  "Bohemia Interactive's lands · one character · live cluster state": "Les terres de Bohemia Interactive · un seul personnage · état en direct du cluster",
  "World clock": "Horloge du monde", "one hour, several time zones": "une heure, plusieurs fuseaux",
  "Administration": "Administration",
  "Trips in progress": "Voyages en cours", "Show": "Afficher",
  "Trip history": "Historique des voyages", "Audit (players / maps)": "Audit (joueurs / maps)", "Check": "Vérifier",
  "A trip is refused this long after taking damage.": "Un voyage est refusé pendant ce délai après une blessure.",
  "Minimum delay between two travel requests of a player.": "Délai minimum entre deux demandes de voyage d'un joueur.",
  "Beyond this wait, the player is told the relay is slow.": "Au-delà de cette attente, le joueur est prévenu que le relay est lent.",
  "Distance to the bed at which \"Sleep\" is offered (0.5–10 m).": "Distance au lit à laquelle « Dormir » est proposé (0,5–10 m).",
  "Client: delay between two connection attempts to the arrival map.": "Client : délai entre deux tentatives de connexion à la carte d'arrivée.",
  "Client: maximum number of connection attempts.": "Client : nombre maximum de tentatives de connexion.",
  "A refused player is disconnected after this delay at the latest (2–60 s).": "Un joueur refusé est déconnecté au plus tard après ce délai (2–60 s).",
  "Max age of the relay heartbeat; beyond it, unknown players are sent to the hub (20–3600 s).": "Âge maximum du signal de vie du relay ; au-delà, un joueur inconnu est envoyé vers le hub (20–3600 s).",
  "Fixed part of every trip's duration.": "Part fixe de la durée de chaque voyage.",
  "Added duration per 1000 km between the two maps' geo positions.": "Durée ajoutée par tranche de 1000 km entre les positions geo des deux cartes.",
  "Upper bound of a trip's duration.": "Durée maximale d'un voyage.",
  "Minimum login timer (TimeLogin) of every map.": "Minuteur de connexion minimum (TimeLogin) de chaque carte.",
  "Inter-map missile: launch bases placed and \"Launch\" offered.": "Missile inter-cartes : bases de lancement placées et « Lancer » proposé.",
  "Growing smoke at the foot before lift-off (5–120 s).": "Fumée croissante au pied avant le décollage (5–120 s).",
  "A new missile stands on the base after this delay (30–86400 s).": "Un nouveau missile se dresse sur la base après ce délai (30–86400 s).",
  "Name shown to players (travel screen).": "Nom affiché aux joueurs (écran de voyage).",
  "Game port of this map's server.": "Port de jeu du serveur de cette carte.",
  "Position on the world map: latitude, longitude. Also sets travel times.": "Position sur la carte du monde : latitude, longitude. Fixe aussi les temps de voyage.",
  "Instance folder (read-only here; checked by the node).": "Dossier de l'instance (lecture seule ici ; vérifié par le node).",
  "DayZ server program: DayZServer or DayZServer_x64(.exe).": "Programme serveur DayZ : DayZServer ou DayZServer_x64(.exe).",
  "Launch bases: edited in config.toml only, at least 500 m from every gate (checked).": "Bases de lancement : modifiables seulement dans config.toml, à 500 m au moins de chaque porte (vérifié).",
  "Game settings (Pi → servers)": "Réglages de jeu (Pi → serveurs)", "Write server.json and TimeLogin on every server?": "Écrire server.json et TimeLogin sur chaque serveur ?",
  "All servers": "Tous les serveurs", "Restart": "Redémarrer", "Update": "Mettre à jour",
  "Restart every server? Each one saves, then starts again.": "Redémarrer tous les serveurs ? Chacun sauvegarde, puis redémarre.",
  "Update (mods, game settings) and restart every server?": "Mettre à jour (mods, réglages de jeu) et redémarrer tous les serveurs ?",
  "Settings (config.toml)": "Réglages (config.toml)", "Edit": "Modifier", "Undo last save": "Annuler le dernier enregistrement",
  "Checked before writing; the previous version is kept (config.prev.toml). Servers take the game settings at their next start.": "Vérifié avant écriture ; la version précédente est gardée (config.prev.toml). Les serveurs prennent les réglages de jeu à leur prochain démarrage.",
  "Apply these settings?\nThe changes are shown in the console; the previous version is kept.": "Appliquer ces réglages ?\nLes changements sont affichés dans la console ; la version précédente est gardée.",
  "Restore the previous config.toml?": "Restaurer le config.toml précédent ?",
  "Mods (Pi → PC)": "Mods (Pi → PC)", "Simulate": "Simuler", "Apply": "Appliquer",
  "Apply the mods on every PC?": "Appliquer les mods sur chaque PC ?",
  "Configuration (Pi → PC)": "Configuration (Pi → PC)",
  "Push the Pi's configuration to every PC?": "Pousser la configuration du Pi vers chaque PC ?",
  "Commands run on the Pi (dzbs). Syncs take effect at each server's next start.": "Les commandes s'exécutent sur le Pi (dzbs). Effet des synchronisations au prochain démarrage de chaque serveur.",
  "Basemap: Natural Earth · fonts Bebas Neue, Barlow Condensed (OFL) · three.js (MIT)": "Fond de carte : Natural Earth · polices Bebas Neue, Barlow Condensed (OFL) · three.js (MIT)",
};
// t("text {0}", arg): text in the current language, {n} replaced by the arguments.
const t = (s, ...a) => (LANG === "fr" ? FR[s] ?? s : s).replace(/\{(\d+)\}/g, (_, i) => a[i]);
document.querySelectorAll("[data-i18n]").forEach((el) => (el.textContent = t(el.dataset.i18n)));
document.querySelectorAll("[data-i18n-confirm]").forEach((el) => (el.dataset.confirm = t(el.dataset.i18nConfirm)));

const C = { sea: "#0f1517", land: "#1c211d", edge: "#2b332d", border: "#323b34", ink: "#e9e6dc", muted: "#8c948b" };

// Per DayZ land: season, colour, time zone, caption. The position on the globe is the map's
// `geo` from config.toml (the same one that sets travel times); lon/lat here only as a fallback.
const LORE = {
  chernarusplus: { lon: 46.6, lat: 46.2, season: "autumn", color: "#d9822b", utc: 3, sub: "Republic of Chernarus · Green Sea", place: "right" },
  enoch: { lon: 24.0, lat: 55.2, season: "summer", color: "#8fbf3f", utc: 2, sub: "Livonia · Eastern Europe" },
  sakhal: { lon: 160.6, lat: 52.4, season: "winter", color: "#8ec9e8", utc: 12, sub: "Volcanic archipelago · off Kamchatka" },
  nasdara: { lon: 43.4, lat: 43.9, season: "arid spring", color: "#e3c26a", utc: 3.5, sub: "Nasdara Province · Takistan", place: "left" },
};
const R = 1;
const $ = (id) => document.getElementById(id);
const reduced = matchMedia("(prefers-reduced-motion: reduce)").matches;

// ── Scène ──
const canvas = $("globe");
const renderer = new THREE.WebGLRenderer({ canvas, antialias: true });
renderer.setPixelRatio(Math.min(devicePixelRatio, 3));
renderer.setClearColor(0x0b0d0c);
const scene = new THREE.Scene();
const camera = new THREE.PerspectiveCamera(30, 1, 0.1, 100);
const world = new THREE.Group();
scene.add(world);

function vec(lon, lat, r = R) {
  const la = THREE.MathUtils.degToRad(lat), lo = THREE.MathUtils.degToRad(lon);
  return new THREE.Vector3(r * Math.cos(la) * Math.sin(lo), r * Math.sin(la), r * Math.cos(la) * Math.cos(lo));
}

// Planète sombre : texture équirectangulaire dessinée depuis world.json.
async function buildGlobe() {
  const w = await (await fetch("/world.json")).json();
  // Texture as large as the GPU allows (8192 × 4096 at most): sharp coasts when zoomed in.
  const W = Math.min(8192, renderer.capabilities.maxTextureSize), H = W / 2, k = W / 360 / w.s, px = W / 4096;
  const cv = document.createElement("canvas");
  cv.width = W; cv.height = H;
  const g = cv.getContext("2d");
  g.fillStyle = C.sea; g.fillRect(0, 0, W, H);
  const trace = (ring) => {
    g.moveTo((ring[0] + 180 * w.s) * k, (90 * w.s - ring[1]) * k);
    for (let i = 2; i < ring.length; i += 2) g.lineTo((ring[i] + 180 * w.s) * k, (90 * w.s - ring[i + 1]) * k);
    g.closePath();
  };
  g.beginPath(); w.land.forEach(trace); g.fillStyle = C.land; g.fill("evenodd");
  g.lineWidth = 1.6 * px; g.strokeStyle = C.edge; g.stroke();
  g.beginPath(); w.borders.forEach(trace); g.lineWidth = 1 * px; g.strokeStyle = C.border; g.stroke();
  const tex = new THREE.CanvasTexture(cv);
  tex.colorSpace = THREE.SRGBColorSpace;
  tex.anisotropy = renderer.capabilities.getMaxAnisotropy();
  const sphere = new THREE.Mesh(new THREE.SphereGeometry(R, 192, 128), new THREE.MeshBasicMaterial({ map: tex }));
  sphere.rotation.y = -Math.PI / 2; // u=0 ↔ lon −180, aligné sur vec()
  world.add(sphere);
  // Halo discret du limbe.
  const halo = new THREE.Mesh(new THREE.SphereGeometry(R * 1.015, 64, 48), new THREE.MeshBasicMaterial({ color: 0x2b332d, transparent: true, opacity: 0.18, side: THREE.BackSide }));
  world.add(halo);
}

// ── Maps, liens, étiquettes ──
const maps = new Map();   // id → { lore, pos, label, ring, dot }
const links = [];         // { a, b, line, mat, runners[] }

function lore(m) {
  const l = LORE[m.world] || { lon: 0, lat: 0, season: "", color: "#e9e6dc", utc: null, sub: m.world, place: "above" };
  if (!Array.isArray(m.geo) || m.geo.length !== 2) return l;
  const [lat, lon] = m.geo; // config.toml: [latitude, longitude]
  return { ...l, lat, lon };
}

function addMap(m) {
  const l = lore(m), pos = vec(l.lon, l.lat, R * 1.002), color = new THREE.Color(l.color);
  const dot = new THREE.Mesh(new THREE.CircleGeometry(0.009, 24), new THREE.MeshBasicMaterial({ color }));
  const ring = new THREE.Mesh(new THREE.RingGeometry(0.016, 0.019, 40), new THREE.MeshBasicMaterial({ color, transparent: true, opacity: 0.8 }));
  for (const o of [dot, ring]) { o.position.copy(pos); o.lookAt(pos.clone().multiplyScalar(2)); world.add(o); }
  const el = document.createElement("div");
  el.className = `lbl ${l.place || "above"}`;
  el.innerHTML = `<div class="n"></div><div class="s"></div><div class="d"></div><span class="st">…</span>`;
  el.querySelector(".n").textContent = m.name.toUpperCase() + (m.hub ? " · HUB" : "");
  const utc = l.utc == null ? "" : ` · UTC+${String(l.utc).replace(".", ",")}`;
  const s = el.querySelector(".s"); s.textContent = t(l.season || "").toUpperCase() + utc; s.style.color = l.color;
  el.querySelector(".d").textContent = t(l.sub);
  $("labels").append(el);
  maps.set(m.id, { m, l, pos, el, ring, dot });
}

function arcPoints(a, b, n = 96) {
  const pts = [], ang = a.angleTo(b);
  for (let i = 0; i <= n; i++) {
    const t = i / n;
    const p = new THREE.Vector3().copy(a).normalize().lerp(b.clone().normalize(), t).normalize();
    // Arc au-dessus de la surface, proportionnel à la distance.
    pts.push(p.multiplyScalar(R * (1.003 + Math.sin(Math.PI * t) * ang * 0.12)));
  }
  return pts;
}

function addLink(ia, ib) {
  const A = maps.get(ia), B = maps.get(ib);
  if (!A || !B) return;
  const [hub, other] = A.m.hub ? [A, B] : [B, A];
  const pts = arcPoints(hub.pos, other.pos);
  const geo = new THREE.BufferGeometry().setFromPoints(pts);
  const mat = new THREE.LineDashedMaterial({ color: other.l.color, dashSize: 0.012, gapSize: 0.008, transparent: true, opacity: 0.3 });
  const line = new THREE.Line(geo, mat);
  line.computeLineDistances();
  world.add(line);
  const runners = [0, 1, 2].map(() => {
    const r = new THREE.Mesh(new THREE.SphereGeometry(0.0055, 12, 8), new THREE.MeshBasicMaterial({ color: other.l.color }));
    r.visible = false; world.add(r); return r;
  });
  links.push({ ends: [hub, other], curve: new THREE.CatmullRomCurve3(pts), mat, runners });
}

// ── Caméra : vue centrée sur l'Eurasie, glisser pour tourner ──
let rotLon = -84, rotLat = 38, dist = 3.7, drag = null;
function placeCamera() {
  world.rotation.set(THREE.MathUtils.degToRad(rotLat), THREE.MathUtils.degToRad(rotLon), 0, "XYZ");
  camera.position.set(0, 0, dist);
  camera.lookAt(0, 0, 0);
}
canvas.addEventListener("pointerdown", (e) => { drag = { x: e.clientX, y: e.clientY, lon: rotLon, lat: rotLat }; canvas.setPointerCapture(e.pointerId); });
canvas.addEventListener("pointermove", (e) => {
  if (!drag) return;
  rotLon = drag.lon + (e.clientX - drag.x) * 0.2;
  rotLat = THREE.MathUtils.clamp(drag.lat + (e.clientY - drag.y) * 0.2, -10, 80);
});
canvas.addEventListener("pointerup", () => { drag = null; });
canvas.addEventListener("wheel", (e) => { dist = THREE.MathUtils.clamp(dist + e.deltaY * 0.002, 2.2, 7); }, { passive: true });

function resize() {
  const w = innerWidth, h = innerHeight;
  renderer.setSize(w, h, false);
  camera.aspect = w / h;
  // Globe décalé à gauche du panneau d'administration (écran large).
  if (w > 1200) camera.setViewOffset(w, h, 200, -120, w, h); else camera.clearViewOffset();
  camera.updateProjectionMatrix();
}
addEventListener("resize", resize);

const tmp = new THREE.Vector3(), camDir = new THREE.Vector3();
function frame(t) {
  placeCamera();
  world.updateMatrixWorld();
  // Liens : animés seulement si les deux serveurs sont en ligne.
  for (const L of links) {
    const live = L.ends.every((e) => e.m.online === true);
    L.mat.opacity = live ? 0.95 : L.ends.some((e) => e.m.online == null) ? 0.35 : 0.28;
    L.runners.forEach((r, i) => {
      r.visible = live && !reduced;
      if (r.visible) r.position.copy(L.curve.getPointAt(((t / 4200) + i / 3) % 1));
    });
  }
  // Étiquettes et anneaux : face visible seulement ; pulsation si en ligne.
  camDir.copy(camera.position).normalize();
  for (const M of maps.values()) {
    tmp.copy(M.pos).applyMatrix4(world.matrixWorld);
    const facing = tmp.clone().normalize().dot(camDir);
    tmp.project(camera);
    M.el.style.left = `${(tmp.x * 0.5 + 0.5) * innerWidth}px`;
    M.el.style.top = `${(-tmp.y * 0.5 + 0.5) * innerHeight}px`;
    M.el.style.opacity = facing > 0.15 ? 1 : 0;
    const k = M.m.online && !reduced ? 1 + 0.25 * Math.sin(t / 380) : 1;
    M.ring.scale.setScalar(k);
    M.ring.material.opacity = M.m.online === false ? 0.3 : 0.85;
  }
  renderer.render(scene, camera);
  requestAnimationFrame(frame);
}

// ── Horloge du monde ──
function clockRows() {
  const rows = $("clockRows");
  rows.textContent = "";
  for (const M of maps.values()) {
    const r = document.createElement("div");
    r.className = "row";
    const d = document.createElement("span"); d.className = "dot"; d.style.background = M.l.color;
    const n = document.createElement("b"); n.textContent = M.m.name;
    const s = document.createElement("span"); s.textContent = t(M.l.season); s.style.color = M.l.color;
    const h = document.createElement("span"); h.className = "r"; h.dataset.utc = M.l.utc ?? "";
    const u = document.createElement("span"); u.className = "r muted"; u.textContent = M.l.utc == null ? "" : `UTC+${String(M.l.utc).replace(".", ",")}`;
    r.append(d, n, s, h, u);
    rows.append(r);
  }
}
function tickClock() {
  const now = Date.now();
  for (const h of document.querySelectorAll("#clockRows [data-utc]")) {
    if (h.dataset.utc === "") continue;
    const t = new Date(now + Number(h.dataset.utc) * 3600e3);
    h.textContent = `${String(t.getUTCHours()).padStart(2, "0")}:${String(t.getUTCMinutes()).padStart(2, "0")}`;
  }
}

// ── Administration ──
async function run(action, btn) {
  const out = $("out");
  const buttons = document.querySelectorAll("button, select");
  buttons.forEach((b) => (b.disabled = true));
  let result = { ok: false };
  const line = document.createElement("div"); line.className = "cmd"; line.textContent = "…";
  out.prepend(line);
  try {
    const r = await fetch("/api/run", { method: "POST", headers: { "Content-Type": "application/json", "X-DZBS": "1" }, body: JSON.stringify(action) });
    const j = await r.json();
    line.textContent = `$ ${j.cmd || JSON.stringify(action)}`;
    const body = document.createElement("div");
    body.textContent = j.out ?? j.error ?? "";
    if (!r.ok || j.ok === false) body.className = "err";
    line.after(body);
    result = { ok: r.ok && j.ok !== false };
  } catch (e) {
    line.textContent = t("failed: {0}", e);
    line.className = "err";
  } finally {
    buttons.forEach((b) => (b.disabled = false));
    await refresh();
  }
  return result;
}
document.addEventListener("click", (e) => {
  const b = e.target.closest("button[data-run]");
  if (!b) return;
  if (b.dataset.confirm && !confirm(b.dataset.confirm)) return;
  run(JSON.parse(b.dataset.run), b);
});

function serverRows() {
  const box = $("servers");
  box.textContent = "";
  for (const M of maps.values()) {
    if (!M.m.managed) continue;
    const r = document.createElement("div"); r.className = "row";
    const d = document.createElement("span"); d.className = "dot"; d.dataset.state = M.m.id;
    const n = document.createElement("span"); n.innerHTML = "<b></b> <span class=muted></span>";
    n.querySelector("b").textContent = M.m.name;
    n.querySelector(".muted").dataset.detail = M.m.id;
    const btns = document.createElement("span"); btns.className = "btns";
    for (const [label, action, conf] of [[t("Status"), "status"], [t("Start"), "start"], [t("Stop"), "stop", t("Stop {0}? (refused while a trip is in progress)", M.m.name)]]) {
      const b = document.createElement("button");
      b.textContent = label;
      b.dataset.run = JSON.stringify({ cmd: "server", map: M.m.id, action });
      if (conf) { b.dataset.confirm = conf; b.className = "warn"; }
      btns.append(b);
    }
    const gear = document.createElement("button");
    gear.className = "gear"; gear.textContent = "⚙"; gear.title = t("Link to this server's PC");
    gear.addEventListener("click", () => openLink(M.m.host));
    btns.append(gear);
    r.append(d, n, btns);
    box.append(r);
  }
}

// ── Hôtes : liaison SSH (dzbs-node) ou FTP (hébergement loué : mods, clés, administration) ──
const HOST_NOTE = { ssh: t("trips, server, mods, config"), ftp: t("mods, keys, config · no travel") };
let hostSig = "";
let hostsById = {};
function openLink(id) {
  const h = hostsById[id];
  if (!h) return;
  const dlg = $("linkdlg");
  $("linkhost").textContent = id + (h.os ? ` (${h.os})` : "");
  $("linktype").value = h.transport;
  $("linkaddr").value = h.address || "";
  $("linknote").textContent = HOST_NOTE[h.transport] || "";
  dlg.dataset.host = id;
  dlg.showModal();
}
$("linktype").addEventListener("change", () => { $("linknote").textContent = HOST_NOTE[$("linktype").value] || ""; });
$("linkcancel").addEventListener("click", () => $("linkdlg").close());
$("linksave").addEventListener("click", async () => {
  const dlg = $("linkdlg"), host = dlg.dataset.host, h = hostsById[host];
  const type = $("linktype").value, addr = $("linkaddr").value.trim();
  dlg.close();
  const steps = [];
  if (type !== h.transport) steps.push({ cmd: "host", host, transport: type });
  // The address applies to the link type in force: after a type change, a second run (config reloaded in between).
  if (addr && addr !== h.address) steps.push({ cmd: "host", host, address: addr });
  if (!steps.length) return;
  for (const st of steps) {
    // 1. Simulation (console), 2. confirmation, 3. écriture.
    const sim = await run(st);
    if (!sim.ok || !confirm(t("Host {0}: apply this change?\nThe simulation is shown in the console; the config is saved before writing.", host))) return;
    const done = await run({ ...st, write: true });
    if (!done.ok) return;
  }
});

// ── Settings panel (config.toml): whitelisted keys only, checked by the relay before writing ──
let settings = null, hasPrev = false;
const CFG_FIELDS = {
  game: ["combat_window_secs", "cooldown_secs", "lock_notice_secs", "action_radius_m", "retry_secs", "retry_max", "refuse_timeout_secs", "relay_alive_secs"],
  travel: ["base_secs", "secs_per_1000km", "max_secs", "login_min_secs"],
  missile: ["enabled", "countdown_secs", "reload_secs"],
};
// What each setting does (English source; French in FR).
const CFG_DESC = {
  "game.combat_window_secs": "A trip is refused this long after taking damage.",
  "game.cooldown_secs": "Minimum delay between two travel requests of a player.",
  "game.lock_notice_secs": "Beyond this wait, the player is told the relay is slow.",
  "game.action_radius_m": "Distance to the bed at which \"Sleep\" is offered (0.5–10 m).",
  "game.retry_secs": "Client: delay between two connection attempts to the arrival map.",
  "game.retry_max": "Client: maximum number of connection attempts.",
  "game.refuse_timeout_secs": "A refused player is disconnected after this delay at the latest (2–60 s).",
  "game.relay_alive_secs": "Max age of the relay heartbeat; beyond it, unknown players are sent to the hub (20–3600 s).",
  "travel.base_secs": "Fixed part of every trip's duration.",
  "travel.secs_per_1000km": "Added duration per 1000 km between the two maps' geo positions.",
  "travel.max_secs": "Upper bound of a trip's duration.",
  "travel.login_min_secs": "Minimum login timer (TimeLogin) of every map.",
  "missile.enabled": "Inter-map missile: launch bases placed and \"Launch\" offered.",
  "missile.countdown_secs": "Growing smoke at the foot before lift-off (5–120 s).",
  "missile.reload_secs": "A new missile stands on the base after this delay (30–86400 s).",
  "name": "Name shown to players (travel screen).",
  "port": "Game port of this map's server.",
  "geo": "Position on the world map: latitude, longitude. Also sets travel times.",
  "server.dir": "Instance folder (read-only here; checked by the node).",
  "server.command[0]": "DayZ server program: DayZServer or DayZServer_x64(.exe).",
};
function cfgInput(key, value, ro = false) {
  const l = document.createElement("label");
  const name = document.createElement("span"); name.textContent = key.split(".").pop();
  const d = CFG_DESC[key] ?? CFG_DESC[key.split(".").pop()];
  if (d) { const sm = document.createElement("small"); sm.className = "muted"; sm.textContent = t(d); name.append(document.createElement("br"), sm); name.title = t(d); }
  const i = document.createElement("input");
  if (typeof value === "boolean") { i.type = "checkbox"; i.checked = value; } else { i.value = Array.isArray(value) ? value.join(", ") : (value ?? ""); }
  i.dataset.key = key; i.dataset.orig = i.type === "checkbox" ? String(value) : i.value; i.readOnly = ro; i.spellcheck = false;
  l.append(name, i);
  return l;
}
function openSettings() {
  if (!settings) return;
  const body = $("cfgbody"); body.replaceChildren();
  for (const [sec, keys] of Object.entries(CFG_FIELDS)) {
    const fs = document.createElement("fieldset");
    const lg = document.createElement("legend"); lg.textContent = `[${sec}]`; fs.append(lg);
    for (const k of keys) fs.append(cfgInput(`${sec}.${k}`, settings[sec]?.[k]));
    body.append(fs);
  }
  const sites = settings.missile?.sites || [];
  const fsS = document.createElement("fieldset");
  const lgS = document.createElement("legend"); lgS.textContent = "[[missile.sites]]"; fsS.append(lgS);
  const pS = document.createElement("p"); pS.className = "muted";
  pS.textContent = t("Launch bases: edited in config.toml only, at least 500 m from every gate (checked).");
  fsS.append(pS);
  for (const st of sites) fsS.append(cfgInput(`${st.map}`, `${st.name} · ${st.position.map((v) => v.toFixed(0)).join(", ")} · ${st.heading}°`, true));
  body.append(fsS);
  for (const [id, m] of Object.entries(settings.maps || {})) {
    const fs = document.createElement("fieldset");
    const lg = document.createElement("legend"); lg.textContent = `[maps.${id}]`; fs.append(lg);
    fs.append(cfgInput(`maps.${id}.name`, m.name), cfgInput(`maps.${id}.port`, m.port), cfgInput(`maps.${id}.geo`, m.geo));
    if (m.server_dir) fs.append(cfgInput("server.dir", m.server_dir, true), cfgInput("server.command[0]", m.server_exe, true));
    body.append(fs);
  }
  $("cfgdlg").showModal();
}
$("cfgopen").addEventListener("click", openSettings);
$("cfgcancel").addEventListener("click", () => $("cfgdlg").close());
$("cfgsave").addEventListener("click", async () => {
  const pairs = [];
  for (const i of $("cfgbody").querySelectorAll("input:not([readonly])")) {
    const v = i.type === "checkbox" ? String(i.checked) : i.value.trim();
    if (v !== i.dataset.orig && v !== "") pairs.push(`${i.dataset.key}=${v}`);
  }
  $("cfgdlg").close();
  if (!pairs.length) return;
  const sim = await run({ cmd: "set", pairs });
  if (!sim.ok || !confirm(t("Apply these settings?\nThe changes are shown in the console; the previous version is kept."))) return;
  if ((await run({ cmd: "set", pairs, write: true })).ok) refresh();
});
$("cfgundo").addEventListener("click", async () => {
  if (!hasPrev) return;
  const sim = await run({ cmd: "set", undo: true });
  if (!sim.ok || !confirm(t("Restore the previous config.toml?"))) return;
  if ((await run({ cmd: "set", undo: true, write: true })).ok) refresh();
});

async function refresh() {
  try {
    const s = await (await fetch("/api/state")).json();
    settings = s.settings || null; hasPrev = !!s.has_prev; $("cfgundo").disabled = !hasPrev;
    hostsById = Object.fromEntries((s.hosts || []).map((h) => [h.id, h]));
    const sig = JSON.stringify((s.hosts || []).map((h) => [h.id, h.transport]));
    if (sig !== hostSig) {
      hostSig = sig;
      for (const m of s.maps) { const M = maps.get(m.id); if (M) Object.assign(M.m, m); }
      serverRows();
    }
    for (const m of s.maps) {
      const M = maps.get(m.id);
      if (!M) continue;
      Object.assign(M.m, m);
      const st = M.el.querySelector(".st");
      st.textContent = m.online === true ? t("ONLINE") : m.online === false ? t("OFFLINE") : m.managed ? t("STATUS UNKNOWN") : t("NOT MANAGED");
      st.className = "st" + (m.online === true ? " on" : m.online === false ? " off" : "");
      const d = document.querySelector(`[data-state="${m.id}"]`);
      if (d) d.style.background = m.online === true ? "#8fbf3f" : m.online === false ? "#c8402f" : "#5b645c";
      const t = document.querySelector(`[data-detail="${m.id}"]`);
      if (t) t.textContent = m.detail || t("waiting…");
    }
    $("seen").textContent = t("updated {0}", new Date().toLocaleTimeString(LANG));
  } catch {
    $("seen").textContent = t("Pi unreachable (SSH tunnel?)");
  }
}

// ── Démarrage ──
const state = await (await fetch("/api/state")).json();
if (state.cluster) $("title").textContent = t("World of {0}", state.cluster);
await buildGlobe();
state.maps.forEach(addMap);
state.links.forEach(([a, b]) => addLink(a, b));
clockRows(); tickClock(); setInterval(tickClock, 15000);
serverRows(); refresh(); setInterval(refresh, 5000);
resize();
requestAnimationFrame(frame);
