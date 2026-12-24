<p align="center"><img src=".github/logo.png" width="160" alt="DZBridgeSystem logo"></p>

<h1 align="center">DZBridgeSystem</h1>
<p align="center"><b>One character, several maps.</b><br>
Travel between the servers of a DayZ cluster and keep your stats and gear.</p>

<p align="center">English · <a href="README.fr.md">Français</a> · <a href="https://elitescripts.github.io/DZBridgeSystem/">Guide for admins</a> · <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842">Steam Workshop</a></p>

---

## How it works

<p align="center"><img src=".github/travel.gif" width="768" alt="Animation: a player sleeps in a travel bed on Chernarus, the Raspberry Pi locks the character and keeps a single copy, the player wakes up on Livonia, then on Sakhal, with the same stats and gear"></p>

```mermaid
flowchart TB
    Pi["DZBridgeSystem (Raspberry Pi)<br/>a single copy of every character"]
    C(("Chernarus<br/>hub"))
    C <-->|gate| L((Livonia))
    C <-->|gate| S((Sakhal))
    C <-->|gate| B((Badlands))
    Pi -.- C & L & S & B
```

Player side:
1. In the server browser, open the **WORLDS** tab, pick a cluster, then **Join**.
2. The first time, pick your starting map. After that you land directly on your character's map.
3. In game, go to a **gate** (a bed): you leave for the neighbouring map with a single loading screen and all your gear.

The first spawn is the map's vanilla spawn. Only travel between maps puts you at a precise arrival point.

## Guarantees

DZBridgeSystem has one rule: **never lose or duplicate an inventory**.

- A character exists on one map at a time. The Pi keeps a journal of every trip and resumes it where it stopped after an interruption (network, crash, restart).
- A trip always happens in this order:
  1. the copy is placed on the destination map;
  2. the original is removed from the departure map;
  3. only then can the player enter.

  When in doubt, the trip is cancelled and the player stays where they were. If the data does not allow a safe automatic decision, nothing more is written: the trip is put in **conflict**, the locks stay in place and the admin settles it (see [Settling a conflict](#settling-a-conflict)).
- Other players' data is never touched: only the traveller's row is read and written, with a check before and after.

## Components

| Component | Role | Runs on |
|---|---|---|
| `dzbs-relay` | The coordinator: trip journal, locks, recovery, admin CLI | Raspberry Pi (Linux aarch64) |
| `dzbs-node` | The executor: reads and writes server data on the relay's orders, over SSH | The machine hosting the DayZ servers |
| `@DZBridgeSystem` | The mod (client and server): WORLDS tab, gates, travel screen | DayZ servers and players |

No port is opened for players: the relay talks to the node over a single SSH session. The web dashboard (`dzbs-relay web`) only listens on `127.0.0.1`.

## Where to run the relay

| Machine | Advice |
|---|---|
| Raspberry Pi 4 (2 GB) | Recommended: on 24/7, low power, a dedicated diskless system is easy to keep clean. |
| VPS | Fine for 24/7, **only** over a private network to the game machines (WireGuard or Tailscale, set up by you; not covered here). Never expose the node's SSH or the dashboard to the Internet. |
| The game PC itself | Not advised: the relay must outlive the game servers and the PC's reboots; a transfer caught by a shutdown waits until it is back. |

Each map's `[maps.<id>.server]` names the instance folder and the server program (`DayZServer`, `DayZServer_x64` or their `.exe`); the config is refused otherwise, and the node reports a wrong path clearly. One machine may run several instances: each needs its own folder and port, and every map keeps its own `geo` position on the world map.

## Installation

### Quick start: the ready-made Raspberry Pi image

Each [release](https://github.com/EliteScripts/DZBridgeSystem/releases) ships `dzbs-pi-aarch64.img.xz`: Alpine Linux (diskless, the system runs in RAM), with the relay, the dashboard and the `dzbs` command already installed. It contains **no password and no key**: everything is set on the first boot.

1. Write it to a USB key or SD card (≥ 4 GB): `xz -dc dzbs-pi-aarch64.img.xz | sudo dd of=/dev/sdX bs=4M conv=fsync status=progress`, or Raspberry Pi Imager / balenaEtcher. The data partition (`DZDATA`, journal and `Mods/`) is 3 GB; on a bigger key, grow it to the end with any partition tool (e.g. GParted) before the first boot.
2. On the `DZBOOT` partition (readable on any PC), before the first boot:
   - `authorized_keys`: paste your SSH public key. It is the only way in: root has no password.
   - `config.toml`: copy `config.toml.example` (already adapted to the Pi) and describe your cluster. It can also be added later.
   - `wifi.conf` (optional, Ethernet works without it): copy `wifi.conf.example`.
3. Boot the Pi. It generates its SSH host keys and the relay keys, and copies their public halves to `DZBOOT/keys/`: paste `node_key.pub` on each game machine (step 3 below).
4. `ssh root@<pi>` then `dzbs list`. Update the relay with `dzbs update` (signed release, refused while a trip is in progress, `dzbs update --rollback` to go back).

Verify a download: `sha256sum -c SHA256SUMS`; the signature of `SHA256SUMS` is checked by `dzbs update` itself. The image is tested in QEMU (Raspberry Pi 3 model); report any problem on real hardware in the issues.

The steps below are for a manual installation, using the binaries in `bin/`.

### Prerequisites

| Where | What |
|---|---|
| Raspberry Pi (relay) | 64-bit Linux (aarch64), `ssh` and `rsync` clients; `curl` only for rented FTP hosting. |
| Game machine(s) | x86_64 Linux, one standard DayZ server install per map, an SSH server, `rsync`. |
| Players | The `@DZBridgeSystem` client mod ([Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842) or your own distribution). |

### 1. Binaries

| File | Runs on | Role |
|---|---|---|
| `bin/dzbs-relay-aarch64` | Raspberry Pi (aarch64) | The coordinator |
| `bin/dzbs-node-x86_64` | Game machine (x86_64) | The executor |

Both are static: nothing else to install. Verify them with `sha256sum -c bin/SHA256SUMS`.

### 2. Write the configuration

Copy `config.example.toml` to `config.local.toml`, then describe your maps, gates and arrival points. Every option is documented in that file, which is the single source of truth.

With `[cluster] root = "/srv/dayz"`, each map is a standard DayZ install in `/srv/dayz/<id>/`; paths, address and command line are derived, so a map takes a few lines:

```toml
[maps.chernarus]
hub = true
mission = "dayzOffline.chernarusplus"
port = 2302
```

Only `profiles/` is added to the install (DayZ requires it). The **same file** is used by the relay and by every node: always deploy them together.

### 3. Game machine: the node

```sh
sudo useradd -m -s /bin/sh dzbs                          # owns the DayZ instances (or use their current owner)
sudo install -m 755 bin/dzbs-node-x86_64 /usr/local/bin/dzbs-node
sudo install -D -m 640 -g dzbs config.local.toml /etc/dzbs/config.toml
```

The relay reaches the node through SSH with a **dedicated key whose command is forced**. In `~dzbs/.ssh/authorized_keys`:

```
command="/usr/local/bin/dzbs-node serve --config /etc/dzbs/config.toml",restrict ssh-ed25519 AAAA… dzbs-node
```

On the Pi, point `node_command` at that key: `["ssh", "-T", "-i", "/etc/dzbs/node_key", "dzbs@GAME_HOST"]`. With several machines, add `--host <id>` (one `[hosts.<id>]` per machine in the config). Mods use a second dedicated key, restricted with `rrsync` (see `[mods]` in `config.example.toml`).

### 4. Raspberry Pi: the relay

```sh
sudo useradd -r -m -d /var/lib/dzbs dzbs
sudo install -m 755 bin/dzbs-relay-aarch64 /usr/local/bin/dzbs-relay
sudo install -D -m 640 -g dzbs config.local.toml /etc/dzbs/config.toml
sudo ssh-keygen -t ed25519 -N '' -C dzbs-node -f /etc/dzbs/node_key # public part → step 3
sudo chown dzbs:dzbs /etc/dzbs/node_key /etc/dzbs/node_key.pub
sudo -u dzbs ssh -i /etc/dzbs/node_key dzbs@GAME_HOST < /dev/null  # accept the host key once (the forced node exits on EOF)
```

Run `dzbs-relay --config /etc/dzbs/config.toml run` as a service. Example with systemd (`/etc/systemd/system/dzbs-relay.service`):

```ini
[Unit]
Description=DZBridgeSystem relay
After=network-online.target
Wants=network-online.target

[Service]
User=dzbs
ExecStart=/usr/local/bin/dzbs-relay --config /etc/dzbs/config.toml run
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```sh
sudo systemctl enable --now dzbs-relay
```

### 5. The mod

**Ready-made:** the signed mod is on the [Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842). Copy its PBO and `.bisign` to `Mods/@DZBridgeSystem/addons/` on the Pi, `Mr.Charles.bikey` to `Keys/`, and list `@DZBridgeSystem` in `Mods.list`. It carries no cluster address: players add yours once in the WORLDS tab.

**Your own build**, to ship your cluster's addresses with the mod:

1. Pack `mod/@DZBridgeSystem/DZBridgeSystem` into `DZBridgeSystem.pbo` with DayZ Tools (Addon Builder).
2. Sign it with your own key (DayZ Tools, *DS Utils*) if your servers check signatures (`verifySignatures = 2`).
3. On the Pi, put it in `Mods/@DZBridgeSystem/addons/`, its `.bikey` in `Keys/`, and list `@DZBridgeSystem` in `Mods.list` (folder `[mods] pi_dir`).
4. Publish the same signed mod for players (e.g. Steam Workshop): it carries your cluster's addresses for the WORLDS tab.

### 6. Deploy and start

All from the Pi; every command is a dry run until `--write` is added.

```sh
dzbs-relay --config /etc/dzbs/config.toml mods sync --write    # Mods/ and Keys/ → every machine, -mod= set
dzbs-relay --config /etc/dzbs/config.toml game sync --write    # server.json and TimeLogin of each map
dzbs-relay --config /etc/dzbs/config.toml cluster restart --write
dzbs-relay --config /etc/dzbs/config.toml list                 # trips, conflicts, age of the last backup
```

`dzbs-relay … server <map> status|start|stop` drives one map. `cfgplayerspawnpoints.xml` is left untouched: a new player gets the vanilla random spawn; only travel uses positioned arrivals.

### 7. Back up the journal

The journal is the only way to restore a character caught mid-transfer. Set `backup_dir` (and `backup_rsync_dest` for a copy off the Pi): `run` backs up by itself, `dzbs-relay … backup` on demand, `list` reports the age of the last copy.

### Settling a conflict

`dzbs-relay … list` shows the trips in conflict and their `tid`. Each option checks the real data first and refuses when it does not match:

| Situation | Command | Effect |
|---|---|---|
| The departure map still holds exactly the captured character | `resolve <tid> --keep-source` | Nothing written; locks released, the player stays on the departure map |
| The departure row was archived and removed, the destination holds the character | `resolve <tid> --keep-target` | Residence moved to the destination; locks released |
| The character is on **no** map | `resolve <tid> --restore-source` (dry run), then `--restore-source --write` | The journal snapshot (row and mod files) is written back to the departure map, the traveller's row only; locks released |

A rerun after an interruption is safe: each command recognises work already done.

### Updating

With the Pi image: `dzbs update` (relay and system scripts; packages and kernel by reflashing). Manual installation: download the new release (`bin/`), then replace the node binary, the relay binary and the configuration **together**: an old node rejects a newer configuration. After a mod change: pack, sign, copy to the Pi's `Mods/`, then `cluster update --write` (mods sync, game sync and restart; refused while a trip is in progress).

`dzbs update` does **not** update the node on the game machines: replace `dzbs-node` there too. Since 0.2.3 this matters: the node may add one dead, empty row named `DZBS_ID_KEEPER` to a map's `players.db`. Leave it in place: it prevents a late save of a departed player from overwriting another player.

### Administration dashboard (optional)

`dzbs-relay … web` listens on `127.0.0.1:8080` of the Pi only. Reach it through an SSH tunnel: `ssh -L 8080:127.0.0.1:8080 user@pi`, then open http://localhost:8080.

## Scope

DZBridgeSystem first makes maps **consistent with each other**. It also centralises the administration of the whole cluster on the Pi. The project is complete for this scope:

- [x] **Travel between maps**: character, stats and gear, with a positioned arrival.
- [x] **Player journey**: WORLDS tab, map choice, single travel screen.
- [x] **One character per player**: a residence map for the whole cluster; conflicts settled by the admin (`home`, `resolve`).
- [x] **Centralised mods**: one `Mods/` folder, one `Keys/` folder and a `Mods` list on the Pi, deployed to every server (`mods sync`).
- [x] **Centralised server configuration**: hostname, login time, `server.json` pushed from the Pi (`config sync`, `game sync`).
- [x] **Whole-cluster operations**: coordinated restart and update, refused while a trip is in progress (`cluster restart|update`).
- [x] **Rented FTP hosting**: mods, keys and configuration only, never travel.
- [x] **Journal backups**: consistent hot copy, optionally sent off the Pi (`backup`).
- [x] **Admin dashboard**: globe and whitelisted commands, on 127.0.0.1 behind an SSH tunnel (`web`).
- [x] **Inter-map missile** (optional, off by default).
- [x] **Read-only audit**: each known player's residence and open trip against every map's `players.db` (`audit`, exit code 1 on a discrepancy). Lock files not compared yet.
Out of scope (ideas, not planned): weather, resources (economy, loot), events and zombie hordes driven per map from the Pi; lock-file comparison in `audit`.

## Language

The player-facing texts (mod, dashboard) are available in English and French. Translations of the mod live in `mod/@DZBridgeSystem/DZBridgeSystem/stringtable.csv`.

## License

[MIT](LICENSE).
