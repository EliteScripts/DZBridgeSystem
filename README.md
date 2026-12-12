<p align="center"><img src=".github/logo.png" width="160" alt="DZBridgeSystem logo"></p>

<h1 align="center">DZBridgeSystem</h1>
<p align="center"><b>One character, several maps.</b><br>
Travel between the servers of a DayZ cluster and keep your stats and gear.</p>

<p align="center">English · <a href="README.fr.md">Français</a></p>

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

  When in doubt, the trip is cancelled and the player stays where they were.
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

## Installation (summary)

1. Copy `config.example.toml` to `config.local.toml`, then describe your maps, gates and arrival points. Every option is documented there.

   With `[cluster] root = "/srv/dayz"`, each map is a standard DayZ install in `/srv/dayz/<id>/`; paths, address and command line are derived, so a map takes a few lines:

   ```toml
   [maps.chernarus]
   hub = true
   mission = "dayzOffline.chernarusplus"
   port = 2302
   ```

   Only `profiles/` is added to the install (DayZ requires it). Mods are copied once per machine (`dzbs-relay mods sync`, local rsync or SSH/WireGuard) and shared by the servers.
2. Generate the server configuration: `dzbs-node generate --config config.local.toml`. This is a dry run; add `--write` to apply.
3. Pack the mod with your clusters' addresses: `python3 -I mod/pack_mod.py config.local.toml mod/@DZBridgeSystem/DZBridgeSystem DZBridgeSystem.pbo`.
4. On the Pi, start `dzbs-relay --config config.local.toml run`.
5. Journal backup (the only way to restore characters caught mid-transfer): set `backup_dir` (and `backup_rsync_dest` for an off-Pi copy); `run` backs up by itself, `dzbs-relay backup` on demand, `list` reports its age.

## Roadmap

DZBridgeSystem first makes maps **consistent with each other**. In time it will centralise the administration of the whole cluster on the Pi:

- [x] **Travel between maps**: character, stats and gear, with a positioned arrival.
- [x] **Player journey**: WORLDS tab, map choice, single travel screen.
- [ ] **Centralised mods**: one `Mods/` folder, one `Keys/` folder and a `Mods` list on the Pi, deployed to every server.
- [ ] **Weather** per map, driven from the Pi.
- [ ] **Resources** (economy, loot) per map.
- [ ] **Events** per map.
- [ ] **Zombie hordes** per map.
- [ ] **Admin dashboard**, after the command line.

## Language

The player-facing texts (mod, dashboard) are available in English and French. Translations of the mod live in `mod/@DZBridgeSystem/DZBridgeSystem/stringtable.csv`.

## License

[MIT](LICENSE).
