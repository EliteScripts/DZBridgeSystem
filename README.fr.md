<p align="center"><a href="README.md">English</a> · Français</p>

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

  En cas de doute, le voyage est annulé et le joueur reste où il était.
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

## Installation (résumé)

1. Copiez `config.example.toml` en `config.local.toml`, puis décrivez vos maps, vos portes et leurs points d'arrivée. Toutes les options y sont documentées.
   Avec `[cluster] root = "/srv/dayz"`, chaque map est une installation DayZ standard dans `/srv/dayz/<id>/` ; chemins, adresse et ligne de commande en sont déduits, une map se décrit en quelques lignes :

   ```toml
   [maps.chernarus]
   hub = true
   mission = "dayzOffline.chernarusplus"
   port = 2302
   ```

   Seul `profiles/` est ajouté à l'installation (exigé par DayZ). Les mods sont copiés une fois par machine (`dzbs-relay mods sync`, rsync local ou SSH/WireGuard) et partagés entre les serveurs.
2. Générez la configuration des serveurs : `dzbs-node generate --config config.local.toml`. Cette commande simule ; ajoutez `--write` pour écrire.
3. Empaquetez le mod avec les adresses de vos clusters : `python3 -I mod/pack_mod.py config.local.toml mod/@DZBridgeSystem/DZBridgeSystem DZBridgeSystem.pbo`.
4. Sur le Pi, lancez `dzbs-relay --config config.local.toml run`.
5. Sauvegarde du journal (seule voie de restauration des persos en transfert) : renseignez `backup_dir` (et `backup_rsync_dest` pour une copie hors du Pi) ; `run` sauvegarde seul, `dzbs-relay backup` à la demande, `list` en signale l'âge.

## Feuille de route

DZBridgeSystem sert d'abord à rendre les maps **cohérentes entre elles**. À terme, il centralisera sur le Pi l'administration de tout le cluster :

- [x] **Voyage entre maps** : personnage, stats et équipement, avec arrivée positionnée.
- [x] **Parcours joueur** : onglet MONDES, choix de la map, écran de voyage unique.
- [ ] **Mods centralisés** : un dossier `Mods/`, un dossier `Keys/` et une liste `Mods` sur le Pi, déployés sur chaque serveur.
- [ ] **Météo** par map, pilotée depuis le Pi.
- [ ] **Ressources** (économie, butin) par map.
- [ ] **Événements** par map.
- [ ] **Hordes de zombies** par map.
- [ ] **Dashboard d'administration**, après la ligne de commande.

## Licence

[MIT](LICENSE).
