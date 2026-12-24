<p align="center"><a href="README.md">English</a> · Français · <a href="https://elitescripts.github.io/DZBridgeSystem/fr.html">Guide pour les admins</a> · <a href="https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842">Steam Workshop</a></p>

<p align="center"><img src=".github/logo.png" width="160" alt="Logo DZBridgeSystem"></p>

<h1 align="center">DZBridgeSystem</h1>
<p align="center"><b>Un personnage, plusieurs maps.</b><br>
Voyagez entre les serveurs d'un cluster DayZ en gardant vos stats et votre équipement.</p>

---

## Le principe

<p align="center"><img src=".github/travel.gif" width="768" alt="Animation : un joueur dort dans un lit de voyage sur Chernarus, le Raspberry Pi verrouille le personnage et en garde une seule copie, le joueur se réveille sur Livonia puis sur Sakhal avec les mêmes stats et le même équipement"></p>

```mermaid
flowchart TB
    Pi["DZBridgeSystem (Raspberry Pi)<br/>un seul exemplaire de chaque personnage"]
    C(("Chernarus<br/>hub"))
    C <-->|porte| L((Livonia))
    C <-->|porte| S((Sakhal))
    C <-->|porte| B((Badlands))
    Pi -.- C & L & S & B
```

Côté joueur :
1. Dans le navigateur de serveurs, ouvrez l'onglet **MONDES**, choisissez un cluster, puis **Rejoindre**.
2. La première fois, choisissez votre map de départ. Ensuite, vous retrouvez directement la map de votre personnage.
3. En jeu, rejoignez une **porte** (un panneau) : vous partez pour la map voisine, sur un seul écran de chargement, avec tout votre équipement.

Le premier spawn reste le spawn d'origine de la map. Seul le voyage entre maps vous place à un point d'arrivée précis.

## Les garanties

DZBridgeSystem a une seule règle : **jamais de perte ni de duplication d'inventaire**.

- Chaque personnage n'existe que sur une seule map à la fois. Le Pi tient un journal de chaque voyage et le reprend là où il s'était arrêté après une coupure (réseau, crash, redémarrage).
- Le voyage se fait dans cet ordre :
  1. la copie est posée sur la map d'arrivée ;
  2. l'original est retiré de la map de départ ;
  3. le joueur peut alors entrer.

  En cas de doute, le voyage est annulé et le joueur reste où il était. Si les données ne permettent pas de trancher sans risque, plus rien n'est écrit : le voyage passe en **conflit**, les verrous restent posés et l'admin tranche (voir [Régler un conflit](#régler-un-conflit)).
- Les données des autres joueurs ne sont jamais touchées : seule la ligne du voyageur est lue et écrite, avec une vérification avant et après.

## Composants

| Composant | Rôle | Où |
|---|---|---|
| `dzbs-relay` | Le coordinateur : journal des voyages, verrous, reprise, CLI d'administration | Raspberry Pi (Linux aarch64) |
| `dzbs-node` | L'exécutant : lit et écrit les données des serveurs, sur ordre du relay, via SSH | Machine des serveurs DayZ |
| `@DZBridgeSystem` | Le mod (client et serveur) : onglet MONDES, portes, écran de voyage | Serveurs DayZ et joueurs |

Aucun port n'est ouvert pour les joueurs : le relay parle au node par une seule session SSH. Le tableau de bord web (`dzbs-relay web`) n'écoute que sur `127.0.0.1`.

## Où faire tourner le relay

| Machine | Conseil |
|---|---|
| Raspberry Pi 4 (2 Go) | Recommandé : allumé 24 h/24, faible consommation, un système dédié sans disque reste propre. |
| VPS | Possible 24 h/24, **uniquement** par un réseau privé vers les machines de jeu (WireGuard ou Tailscale, à installer par vos soins ; non traité ici). Ne jamais exposer le SSH du node ni le dashboard sur Internet. |
| Le PC de jeu lui-même | Déconseillé : le relay doit survivre aux serveurs et aux redémarrages du PC ; un transfert surpris par un arrêt attend son retour. |

Le `[maps.<id>.server]` de chaque map indique le dossier de l'instance et le programme serveur (`DayZServer`, `DayZServer_x64` ou leur `.exe`) ; sinon la config est refusée, et le node signale clairement un mauvais chemin. Une machine peut faire tourner plusieurs instances : chacune a son dossier et son port, et chaque map garde sa position `geo` sur la carte du monde.

## Installation

### Démarrage rapide : l'image Raspberry Pi prête à l'emploi

Chaque [release](https://github.com/EliteScripts/DZBridgeSystem/releases) contient `dzbs-pi-aarch64.img.xz` : Alpine Linux (sans disque, le système tourne en RAM), avec le relay, le dashboard et la commande `dzbs` déjà installés. Elle ne contient **aucun mot de passe ni aucune clé** : tout se règle au premier démarrage.

1. Écrivez-la sur une clé USB ou une carte SD (≥ 4 Go) : `xz -dc dzbs-pi-aarch64.img.xz | sudo dd of=/dev/sdX bs=4M conv=fsync status=progress`, ou Raspberry Pi Imager / balenaEtcher. La partition de données (`DZDATA`, journal et `Mods/`) fait 3 Go ; sur une clé plus grande, agrandissez-la jusqu'au bout avec un outil de partitionnement (par exemple GParted) avant le premier démarrage.
2. Sur la partition `DZBOOT` (lisible sur n'importe quel PC), avant le premier démarrage :
   - `authorized_keys` : collez votre clé SSH publique. C'est le seul accès : root n'a pas de mot de passe.
   - `config.toml` : copiez `config.toml.example` (déjà adapté au Pi) et décrivez votre cluster. Vous pouvez aussi l'ajouter plus tard.
   - `wifi.conf` (facultatif, l'Ethernet suffit) : copiez `wifi.conf.example`.
3. Démarrez le Pi. Il génère ses clés d'hôte SSH et les clés du relay, et copie leurs parties publiques dans `DZBOOT/keys/` : collez `node_key.pub` sur chaque machine de jeu (étape 3 ci-dessous).
4. `ssh root@<pi>` puis `dzbs list`. Mettez le relay à jour avec `dzbs update` (release signée, refusée pendant un voyage, `dzbs update --rollback` pour revenir en arrière).

Vérifier un téléchargement : `sha256sum -c SHA256SUMS` ; la signature de `SHA256SUMS` est vérifiée par `dzbs update` lui-même. L'image est testée dans QEMU (modèle Raspberry Pi 3) ; signalez tout problème sur du vrai matériel dans les issues.

Les étapes ci-dessous décrivent une installation manuelle, avec les binaires du dossier `bin/`.

### Prérequis

| Où | Quoi |
|---|---|
| Raspberry Pi (relay) | Linux 64 bits (aarch64), clients `ssh` et `rsync` ; `curl` seulement pour un hébergement FTP loué. |
| Machine(s) de jeu | Linux x86_64, une installation standard de serveur DayZ par map, un serveur SSH, `rsync`. |
| Joueurs | Le mod client `@DZBridgeSystem` ([Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842) ou votre propre diffusion). |

### 1. Binaires

| Fichier | Tourne sur | Rôle |
|---|---|---|
| `bin/dzbs-relay-aarch64` | Raspberry Pi (aarch64) | Le coordinateur |
| `bin/dzbs-node-x86_64` | Machine de jeu (x86_64) | L'exécutant |

Les deux sont statiques : rien d'autre à installer. Vérifiez-les avec `sha256sum -c bin/SHA256SUMS`.

### 2. Écrire la configuration

Copiez `config.example.toml` en `config.local.toml`, puis décrivez vos maps, vos portes et leurs points d'arrivée. Toutes les options sont documentées dans ce fichier, qui fait foi.

Avec `[cluster] root = "/srv/dayz"`, chaque map est une installation DayZ standard dans `/srv/dayz/<id>/` ; chemins, adresse et ligne de commande en sont déduits, une map tient donc en quelques lignes :

```toml
[maps.chernarus]
hub = true
mission = "dayzOffline.chernarusplus"
port = 2302
```

Seul `profiles/` est ajouté à l'installation (DayZ l'exige). Le **même fichier** sert au relay et à chaque node : déployez-les toujours ensemble.

### 3. Machine de jeu : le node

```sh
sudo useradd -m -s /bin/sh dzbs                          # propriétaire des instances DayZ (ou leur propriétaire actuel)
sudo install -m 755 bin/dzbs-node-x86_64 /usr/local/bin/dzbs-node
sudo install -D -m 640 -g dzbs config.local.toml /etc/dzbs/config.toml
```

Le relay joint le node par SSH avec une **clé dédiée dont la commande est forcée**. Dans `~dzbs/.ssh/authorized_keys` :

```
command="/usr/local/bin/dzbs-node serve --config /etc/dzbs/config.toml",restrict ssh-ed25519 AAAA… dzbs-node
```

Sur le Pi, `node_command` pointe vers cette clé : `["ssh", "-T", "-i", "/etc/dzbs/node_key", "dzbs@HOTE_DE_JEU"]`. Avec plusieurs machines, ajoutez `--host <id>` (un `[hosts.<id>]` par machine dans la config). Les mods passent par une seconde clé dédiée, restreinte par `rrsync` (voir `[mods]` dans `config.example.toml`).

### 4. Raspberry Pi : le relay

```sh
sudo useradd -r -m -d /var/lib/dzbs dzbs
sudo install -m 755 bin/dzbs-relay-aarch64 /usr/local/bin/dzbs-relay
sudo install -D -m 640 -g dzbs config.local.toml /etc/dzbs/config.toml
sudo ssh-keygen -t ed25519 -N '' -C dzbs-node -f /etc/dzbs/node_key # partie publique → étape 3
sudo chown dzbs:dzbs /etc/dzbs/node_key /etc/dzbs/node_key.pub
sudo -u dzbs ssh -i /etc/dzbs/node_key dzbs@HOTE_DE_JEU < /dev/null  # accepter la clé d'hôte une fois (le node forcé s'arrête sur EOF)
```

Lancez `dzbs-relay --config /etc/dzbs/config.toml run` en service. Exemple avec systemd (`/etc/systemd/system/dzbs-relay.service`) :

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

### 5. Le mod

**Prêt à l'emploi :** le mod signé est sur le [Steam Workshop](https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842). Copiez son PBO et sa `.bisign` dans `Mods/@DZBridgeSystem/addons/` sur le Pi, `Mr.Charles.bikey` dans `Keys/`, et ajoutez `@DZBridgeSystem` à `Mods.list`. Il ne contient aucune adresse de cluster : les joueurs ajoutent la vôtre une fois dans l'onglet MONDES.

**Votre propre version**, pour livrer les adresses de votre cluster avec le mod :

1. Empaquetez `mod/@DZBridgeSystem/DZBridgeSystem` en `DZBridgeSystem.pbo` avec DayZ Tools (Addon Builder).
2. Signez-le avec votre propre clé (DayZ Tools, *DS Utils*) si vos serveurs vérifient les signatures (`verifySignatures = 2`).
3. Sur le Pi, placez-le dans `Mods/@DZBridgeSystem/addons/`, sa `.bikey` dans `Keys/`, et ajoutez `@DZBridgeSystem` à `Mods.list` (dossier `[mods] pi_dir`).
4. Publiez le même mod signé pour les joueurs (par exemple sur le Steam Workshop) : il contient les adresses de votre cluster pour l'onglet MONDES.

### 6. Déployer et démarrer

Tout se fait depuis le Pi ; chaque commande est un essai à blanc tant que `--write` n'est pas ajouté.

```sh
dzbs-relay --config /etc/dzbs/config.toml mods sync --write    # Mods/ et Keys/ → chaque machine, -mod= réglé
dzbs-relay --config /etc/dzbs/config.toml game sync --write    # server.json et TimeLogin de chaque map
dzbs-relay --config /etc/dzbs/config.toml cluster restart --write
dzbs-relay --config /etc/dzbs/config.toml list                 # voyages, conflits, âge de la dernière sauvegarde
```

`dzbs-relay … server <map> status|start|stop` pilote une map. `cfgplayerspawnpoints.xml` n'est pas touché : un nouveau joueur apparaît au hasard comme en vanilla ; seuls les voyages utilisent des arrivées positionnées.

### 7. Sauvegarder le journal

Le journal est le seul moyen de restaurer un personnage pris en plein transfert. Réglez `backup_dir` (et `backup_rsync_dest` pour une copie hors du Pi) : `run` sauvegarde tout seul, `dzbs-relay … backup` à la demande, `list` indique l'âge de la dernière copie.

### Régler un conflit

`dzbs-relay … list` affiche les voyages en conflit et leur `tid`. Chaque option vérifie d'abord les données réelles et refuse si elles ne correspondent pas :

| Situation | Commande | Effet |
|---|---|---|
| La map de départ contient encore exactement le personnage capturé | `resolve <tid> --keep-source` | Rien n'est écrit ; verrous levés, le joueur reste sur la map de départ |
| La ligne de départ a été archivée puis supprimée, l'arrivée contient le personnage | `resolve <tid> --keep-target` | Résidence passée à l'arrivée ; verrous levés |
| Le personnage n'est sur **aucune** map | `resolve <tid> --restore-source` (simulation), puis `--restore-source --write` | La sauvegarde du journal (ligne et fichiers de mods) est réécrite sur la map de départ, seulement la ligne du voyageur ; verrous levés |

Relancer après une coupure est sans danger : chaque commande reconnaît le travail déjà fait.

### Mettre à jour

Avec l'image du Pi : `dzbs update` (relay et scripts système ; paquets et noyau en reflashant). Installation manuelle : récupérez la nouvelle version (`bin/`), puis remplacez **ensemble** le binaire du node, celui du relay et la configuration : un node ancien refuse une configuration plus récente. Après une modification du mod : empaqueter, signer, copier dans `Mods/` du Pi, puis `cluster update --write` (sync des mods, sync du jeu et redémarrage ; refusé pendant un voyage).

`dzbs update` ne met **pas** à jour le node des machines de jeu : remplacez-y aussi `dzbs-node`. C'est important depuis la 0.2.3 : le node peut ajouter au `players.db` d'une map une ligne morte et vide nommée `DZBS_ID_KEEPER`. Laissez-la : elle empêche la sauvegarde tardive d'un joueur parti d'écraser un autre joueur.

### Dashboard d'administration (facultatif)

`dzbs-relay … web` n'écoute que sur `127.0.0.1:8080` du Pi. Accès par tunnel SSH : `ssh -L 8080:127.0.0.1:8080 utilisateur@pi`, puis http://localhost:8080.

## Périmètre

DZBridgeSystem sert d'abord à rendre les maps **cohérentes entre elles**. Il centralise aussi sur le Pi l'administration de tout le cluster. Le projet est complet pour ce périmètre :

- [x] **Voyage entre maps** : personnage, stats et équipement, avec arrivée positionnée.
- [x] **Parcours joueur** : onglet MONDES, choix de la map, écran de voyage unique.
- [x] **Un seul personnage par joueur** : une map de résidence pour tout le cluster ; conflits tranchés par l'admin (`home`, `resolve`).
- [x] **Mods centralisés** : un dossier `Mods/`, un dossier `Keys/` et une liste `Mods` sur le Pi, déployés sur chaque serveur (`mods sync`).
- [x] **Configuration serveur centralisée** : nom du serveur, temps de connexion, `server.json` poussés depuis le Pi (`config sync`, `game sync`).
- [x] **Opérations sur tout le cluster** : redémarrage et mise à jour coordonnés, refusés pendant un voyage (`cluster restart|update`).
- [x] **Hébergement FTP loué** : mods, clés et configuration seulement, jamais de voyage.
- [x] **Sauvegardes du journal** : copie cohérente à chaud, envoyée hors du Pi si voulu (`backup`).
- [x] **Dashboard d'administration** : globe et commandes autorisées, sur 127.0.0.1 derrière un tunnel SSH (`web`).
- [x] **Missile inter-maps** (facultatif, désactivé par défaut).
- [x] **Audit en lecture seule** : résidence et voyage en cours de chaque joueur connu comparés au `players.db` de chaque map (`audit`, code retour 1 en cas d'écart). Fichiers de verrous pas encore comparés.
Hors périmètre (idées, non prévues) : météo, ressources (économie, butin), événements et hordes de zombies pilotés par map depuis le Pi ; comparaison des fichiers de verrous dans `audit`.

## Licence

[MIT](LICENSE).
