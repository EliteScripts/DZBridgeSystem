#!/usr/bin/env python3
"""Génère index.html (anglais) et fr.html (français). Usage : python3 -I build.py"""
import math, pathlib, random, re

ICI = pathlib.Path(__file__).resolve().parent
REPO = "https://github.com/EliteScripts/DZBridgeSystem"
STEAM = "https://steamcommunity.com/sharedfiles/filedetails/?id=3861214842"
SITE = "https://elitescripts.github.io/DZBridgeSystem/"


def relief(cx, cy, r, graine, n=6):
    """Courbes de niveau fermées et irrégulières autour d'un point."""
    rnd = random.Random(graine)
    ondes = [(k, rnd.uniform(.03, .13) / math.sqrt(k), rnd.uniform(0, 6.28)) for k in range(2, 7)]
    out = []
    for i in range(n):
        ray = r * (1 - i / (n + .6))
        pts = []
        for d in range(0, 360, 8):
            a = math.radians(d)
            q = ray * (1 + sum(m * math.sin(k * a + p + i * .22) for k, m, p in ondes))
            pts.append(f"{cx + q * math.cos(a):.1f} {cy + q * .8 * math.sin(a):.1f}")
        out.append(f'<path class="n{min(i, 1)}" d="M{" L".join(pts)}Z"/>')
    return "".join(out)


def carte(t):
    terres = [("chernarus", 450, 330, 150, 11), ("livonia", 145, 330, 105, 23),
              ("sakhal", 760, 330, 105, 35), ("badlands", 450, 555, 88, 47)]
    s = "".join(f'<g class="terre">{relief(x, y, r, g)}</g>' for _, x, y, r, g in terres)
    return f'''<svg class="carte" viewBox="0 0 900 650" role="img" aria-label="{t("Map of the cluster: Chernarus in the middle, linked to Livonia, Sakhal and Badlands. The relay sits above and watches all four.", "Carte du cluster : Chernarus au centre, relié à Livonia, Sakhal et Badlands. Le relay est au-dessus et surveille les quatre.")}">
{s}
<path class="fil" d="M450 98V300M400 78H145V300M500 78H760V300M555 90H630V555H470"/>
<path class="route" d="M145 330H760M450 330V555"/>
<g class="relais"><rect x="345" y="38" width="210" height="62" rx="6"/><text x="450" y="78">{t("Relay", "Relay")}</text></g>
<g class="ville"><circle cx="450" cy="330" r="17" class="hub"/><circle cx="145" cy="330" r="13"/><circle cx="760" cy="330" r="13"/><circle cx="450" cy="555" r="13"/></g>
<g class="nom"><text x="450" y="398">Chernarus</text><text x="145" y="392">Livonia</text><text x="760" y="392">Sakhal</text><text x="450" y="614">Badlands</text></g>
<g class="pion depart"><circle cx="450" cy="330" r="27"/></g>
<g class="pion copie"><circle cx="555" cy="69" r="17"/></g>
<g class="pion arrivee"><circle cx="145" cy="330" r="27"/></g>
</svg>'''


def page(lang):
    fr = lang == "fr"
    t = lambda en, f: f if fr else en
    readme = REPO + ("/blob/main/README.fr.md" if fr else "/blob/main/README.md")
    etapes = [
        (t("The player lies down", "Le joueur s'allonge"),
         t("They look at a travel bed on Chernarus and choose Sleep. The relay checks that Livonia is up and runs the same mods, then locks the character.",
           "Il regarde un lit de voyage sur Chernarus et choisit Dormir. Le relay vérifie que Livonia répond et a les mêmes mods, puis verrouille le personnage."),
         t("Nothing has moved. The character is still on Chernarus. Getting up before the black screen also cancels the trip.",
           "Rien n'a bougé. Le personnage est toujours sur Chernarus. Se lever avant l'écran noir annule aussi le voyage.")),
        (t("The relay takes a snapshot", "Le relay prend une copie de secours"),
         t("Once Chernarus has saved the character, the relay records its stats and gear in its journal.",
           "Une fois le personnage sauvegardé par Chernarus, le relay enregistre ses stats et son équipement dans son journal."),
         t("The relay picks up from its journal. The original is untouched on Chernarus.",
           "Le relay reprend grâce à son journal. L'original est intact sur Chernarus.")),
        (t("A closed copy is placed", "Une copie fermée est posée"),
         t("The character is written on Livonia, but nobody can enter with it yet.",
           "Le personnage est écrit sur Livonia, mais personne ne peut encore y entrer avec."),
         t("The relay checks both maps and carries on. If the original has changed in the meantime, it removes the copy and the player stays on Chernarus.",
           "Le relay vérifie les deux maps et continue. Si l'original a changé entre-temps, il retire la copie et le joueur reste sur Chernarus.")),
        (t("The original is removed", "L'original est retiré"),
         t("Only then does Livonia open to the player. There is never a moment with two playable characters.",
           "C'est seulement ensuite que Livonia s'ouvre au joueur. Il n'y a jamais deux personnages jouables en même temps."),
         t("The character is on Livonia and in the journal. The relay finishes opening the map when it comes back.",
           "Le personnage est sur Livonia et dans le journal. Le relay finit d'ouvrir la map à son retour.")),
        (t("The player wakes up", "Le joueur se réveille"),
         t("They are in a bed on Livonia with the same stats and the same gear. The locks are lifted.",
           "Il est dans un lit sur Livonia, avec les mêmes stats et le même équipement. Les verrous sont levés."),
         t("The player already lives on Livonia. If they join another map, they are sent back there.",
           "Le joueur réside déjà sur Livonia. S'il rejoint une autre map, il y est renvoyé.")),
    ]
    li = "".join(f'''<li><button type="button" data-etape="{i}">{a}</button><div class="detail"><p>{b}</p><p class="coupure"><strong>{t("If the network drops here:", "Si le réseau coupe ici :")}</strong> {c}</p></div></li>''' for i, (a, b, c) in enumerate(etapes, 1))
    oui, part, non = t("Yes", "Oui"), t("Partly", "En partie"), t("No", "Non")
    cas = [
        ("oui", oui, t("Your own Linux machine or dedicated server", "Votre machine Linux ou un serveur dédié"),
         t("Travel works. You need SSH access and x86_64. All maps can share one machine or be spread over several.",
           "Le voyage fonctionne. Il faut un accès SSH et du x86_64. Les maps peuvent partager une machine ou être réparties sur plusieurs.")),
        ("part", part, t("Rented game server with FTP only (Nitrado and similar)", "Serveur de jeu loué avec accès FTP seul (Nitrado et similaires)"),
         t("Mods, keys and configuration are synced. Players cannot travel to or from it: the relay cannot safely edit a character over FTP.",
           "Les mods, clés et configurations sont synchronisés. Les joueurs ne peuvent pas y voyager : le relay ne peut pas modifier un personnage par FTP sans risque.")),
        ("non", non, t("Windows game machine", "Machine de jeu sous Windows"),
         t("Travel needs a program next to the DayZ server, and it is only published for Linux.",
           "Le voyage demande un programme à côté du serveur DayZ, et il n'est publié que pour Linux.")),
        ("non", non, t("Xbox and PlayStation", "Xbox et PlayStation"),
         t("Console servers cannot load this mod.", "Les serveurs console ne peuvent pas charger ce mod.")),
    ]
    lignes = "".join(f'<tr><th scope="row">{q}</th><td><span class="avis {c}">{v}</span></td><td>{d}</td></tr>' for c, v, q, d in cas)
    faq = [
        (t("Do my players have to install something?", "Mes joueurs doivent-ils installer quelque chose ?"),
         t(f'Yes, the <a href="{STEAM}">Workshop mod</a>. They then open the WORLDS tab in the server browser, add your cluster address once, and join.',
           f'Oui, le <a href="{STEAM}">mod du Workshop</a>. Ils ouvrent ensuite l\'onglet MONDES du navigateur de serveurs, ajoutent une fois l\'adresse de votre cluster, puis rejoignent.')),
        (t("Can a player keep a character on each map?", "Un joueur peut-il garder un personnage par map ?"),
         t("No. Each player has one character for the whole cluster, and it lives on one map at a time.",
           "Non. Chaque joueur a un seul personnage pour tout le cluster, et il réside sur une seule map à la fois.")),
        (t("Can I use my own mods?", "Puis-je utiliser mes propres mods ?"),
         t("Yes, if the destination has every mod of the departure map, with identical files. Otherwise the trip is refused, because unknown items would disappear on arrival.",
           "Oui, si la destination a tous les mods de la map de départ, avec des fichiers identiques. Sinon le voyage est refusé, car les objets inconnus disparaîtraient à l'arrivée.")),
        (t("Does it change where new players spawn?", "Est-ce que cela change l'apparition des nouveaux joueurs ?"),
         t("No. A first spawn stays the map's normal random spawn. Only a trip wakes the player in a chosen place.",
           "Non. La première apparition reste celle de la map, au hasard. Seul un voyage réveille le joueur à un endroit choisi.")),
        (t("Do I need a Raspberry Pi?", "Faut-il un Raspberry Pi ?"),
         t("It is the recommended choice, and a ready-made image exists for it. The relay must run day and night, apart from the game servers. A VPS is possible over a private network such as WireGuard, which you set up yourself.",
           "C'est le choix recommandé, et une image prête à l'emploi existe. Le relay doit tourner jour et nuit, à part des serveurs de jeu. Un VPS est possible par un réseau privé comme WireGuard, à installer par vos soins.")),
        (t("Is there a dashboard?", "Y a-t-il un tableau de bord ?"),
         t("Yes, optional. It shows your maps on a globe and runs a fixed list of commands. It is never exposed to the Internet: you reach it through an SSH tunnel.",
           "Oui, facultatif. Il montre vos maps sur un globe et lance une liste fixe de commandes. Il n'est jamais exposé sur Internet : on y accède par un tunnel SSH.")),
    ]
    q = "".join(f"<details><summary>{a}</summary><p>{b}</p></details>" for a, b in faq)
    titre = t("DZBridgeSystem: one character, several DayZ maps", "DZBridgeSystem : un personnage, plusieurs maps DayZ")
    desc = t("Let your players travel between your DayZ servers and keep their stats and gear. Guide for server admins.",
             "Vos joueurs voyagent entre vos serveurs DayZ en gardant leurs stats et leur équipement. Guide pour les admins.")
    return f'''<!DOCTYPE html>
<html lang="{lang}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{titre}</title>
<meta name="description" content="{desc}">
<meta property="og:title" content="{titre}">
<meta property="og:description" content="{desc}">
<meta property="og:image" content="{SITE}assets/logo.png">
<meta property="og:type" content="website">
<link rel="canonical" href="{SITE}{"fr.html" if fr else ""}">
<link rel="alternate" hreflang="en" href="{SITE}">
<link rel="alternate" hreflang="fr" href="{SITE}fr.html">
<link rel="icon" href="assets/logo.svg" type="image/svg+xml">
<link rel="stylesheet" href="assets/style.css">
<script src="assets/trip.js" defer></script>
</head>
<body>
<a class="saut" href="#contenu">{t("Skip to content", "Aller au contenu")}</a>
<header class="barre">
<a class="marque" href="{"fr.html" if fr else "./"}"><img src="assets/logo.svg" width="40" height="40" alt="">DZBridgeSystem</a>
<nav aria-label="{t("Main", "Principale")}"><a href="#hosting">{t("Compatibility", "Compatibilité")}</a><a href="#setup">Installation</a><a href="#beds">{t("Beds", "Lits")}</a><a href="{REPO}">GitHub</a>{'<a href="./" lang="en" hreflang="en">English</a>' if fr else '<a href="fr.html" lang="fr" hreflang="fr">Français</a>'}</nav>
</header>
<main id="contenu">
<section class="intro">
<h1>{t("Your players fall asleep on one map and wake up on another", "Vos joueurs s'endorment sur une map et se réveillent sur une autre")}</h1>
<div class="chapeau"><p>{t("DZBridgeSystem links your DayZ servers. Each player keeps one character, with its stats and gear, wherever they travel. It is free and open source.", "DZBridgeSystem relie vos serveurs DayZ. Chaque joueur garde un seul personnage, avec ses stats et son équipement, où qu'il voyage. C'est gratuit et open source.")}</p>
<p class="actions"><a class="bouton" href="#hosting">{t("Check your server", "Vérifier votre serveur")}</a><a href="{STEAM}">{t("Get the mod on Steam", "Obtenir le mod sur Steam")}</a></p></div>
</section>
<section class="voyage" id="trip" aria-labelledby="t-voyage">
<div class="plan">{carte(t)}
<p class="legende"><span class="k jouable">{t("The character", "Le personnage")}</span><span class="k fermee">{t("Closed or backup copy", "Copie fermée ou de secours")}</span></p></div>
<div class="recit"><h2 id="t-voyage">{t("A trip, step by step", "Un voyage, étape par étape")}</h2>
<ol class="etapes">{li}</ol></div>
</section>
<section id="hosting" class="bloc"><h2>{t("Will it work with your server?", "Est-ce que ça marche avec votre serveur ?")}</h2>
<table><thead><tr><th scope="col">{t("Your hosting", "Votre hébergement")}</th><th scope="col">{t("Travel", "Voyage")}</th><th scope="col">{t("Details", "Détails")}</th></tr></thead><tbody>{lignes}</tbody></table>
</section>
<section class="bloc" id="parts"><h2>{t("Three parts to install", "Trois éléments à installer")}</h2>
<dl class="pieces">
<div><dt>{t("The relay", "Le relay")}</dt><dd>{t("Decides and keeps the journal of every trip. It runs on a Raspberry Pi.", "Décide et tient le journal de chaque voyage. Il tourne sur un Raspberry Pi.")}</dd></div>
<div><dt>{t("The node", "Le node")}</dt><dd>{t("Reads and writes characters when the relay asks. It runs on the game machine and talks to the relay over SSH only.", "Lit et écrit les personnages à la demande du relay. Il tourne sur la machine de jeu et ne parle au relay que par SSH.")}</dd></div>
<div><dt>{t("The mod", "Le mod")}</dt><dd>{t("Adds the travel beds and the WORLDS tab. It goes on every server and on every player's PC, in the same version.", "Ajoute les lits de voyage et l'onglet MONDES. Il va sur chaque serveur et sur le PC de chaque joueur, dans la même version.")}</dd></div>
</dl></section>
<section class="bloc" id="setup"><h2>{t("Set up your cluster", "Installer votre cluster")}</h2>
<ol class="pose">
<li><h3>{t("Back up your servers", "Sauvegardez vos serveurs")}</h3><p>{t("Stop them and copy each map's storage folder. Start with two maps and a test character.", "Arrêtez-les et copiez le dossier de stockage de chaque map. Commencez avec deux maps et un personnage de test.")}</p></li>
<li><h3>{t("Prepare the Raspberry Pi", "Préparez le Raspberry Pi")}</h3><p>{t(f'Write the image from the <a href="{REPO}/releases/latest">latest release</a> to a USB stick or SD card of at least 4 GB. Add your public SSH key to it. The image has no default password.', f'Écrivez l&#39;image de la <a href="{REPO}/releases/latest">dernière version</a> sur une clé USB ou une carte SD d&#39;au moins 4 Go. Ajoutez-y votre clé SSH publique. L&#39;image n&#39;a aucun mot de passe par défaut.')}</p></li>
<li><h3>{t("Describe your maps", "Décrivez vos maps")}</h3><p>{t(f'A map takes a few lines, then you add one travel bed per direction. Every option is explained in <a href="{REPO}/blob/main/config.example.toml">config.example.toml</a>.', f'Une map tient en quelques lignes, puis vous ajoutez un lit de voyage par sens. Chaque option est expliquée (en anglais) dans <a href="{REPO}/blob/main/config.example.toml">config.example.toml</a>.')}</p>
<pre tabindex="0"><code>[maps.chernarus]
hub = true
mission = "dayzOffline.chernarusplus"
port = 2302

[maps.livonia]
mission = "dayzOffline.enoch"
port = 2402</code></pre></li>
<li><h3>{t("Install the node on the game machine", "Installez le node sur la machine de jeu")}</h3><p>{t("Copy the program and the same configuration file, then allow the relay's SSH key. That key can only run the node.", "Copiez le programme et le même fichier de configuration, puis autorisez la clé SSH du relay. Cette clé ne peut lancer que le node.")}</p></li>
<li><h3>{t("Add the mod and start", "Ajoutez le mod et démarrez")}</h3><p>{t("Put the mod and its key on the Pi. The relay copies them to every server. Each command is a dry run until you add <code>--write</code>.", "Mettez le mod et sa clé sur le Pi. Le relay les copie sur chaque serveur. Chaque commande est un essai à blanc tant que vous n'ajoutez pas <code>--write</code>.")}</p>
<pre tabindex="0"><code>dzbs mods sync --write
dzbs game sync --write
dzbs cluster restart --write
dzbs list</code></pre></li>
</ol>
<p class="suite"><a class="bouton" href="{readme}#installation">{t("Open the full installation guide", "Ouvrir le guide d'installation complet")}</a></p>
</section>
<section class="bloc" id="beds"><h2>{t("Place your travel beds", "Placer vos lits de voyage")}</h2>
<div class="texte"><p>{t("Without any extra file, the mod places a camp bed at the position written in your configuration. That is enough to start.", "Sans fichier supplémentaire, le mod place un lit de camp à la position écrite dans votre configuration. C'est suffisant pour commencer.")}</p>
<p>{t("To build your own place, export your objects from the DayZ editor to this file on the map's server:", "Pour construire votre propre lieu, exportez vos objets de l'éditeur DayZ dans ce fichier, sur le serveur de la map :")}</p>
<pre tabindex="0"><code>profiles/dzbs/dzbs_chernarus.json</code></pre>
<p>{t("The mod reads the position of each bed in it. Any bed becomes a travel bed, both for leaving and for waking up.", "Le mod y lit la position de chaque lit. Chaque lit devient un lit de voyage, pour partir comme pour se réveiller.")}</p>
<p>{t("Objects must stay within 40 m of the <code>bed</code> position of that destination in your configuration. If you move the place further away, change that position too, then restart the server.", "Les objets doivent rester à moins de 40 m de la position <code>bed</code> de cette destination dans votre configuration. Si vous déplacez le lieu plus loin, changez aussi cette position, lancez <code>dzbs game sync --write</code>, puis redémarrez le serveur.") if fr else "Objects must stay within 40 m of the <code>bed</code> position of that destination in your configuration. If you move the place further away, change that position too, run <code>dzbs game sync --write</code>, then restart the server."}</p></div>
</section>
<section class="bloc" id="conflict"><h2>{t("When the relay is not sure, it stops", "Quand le relay a un doute, il s'arrête")}</h2>
<div class="texte"><p>{t("If the data on the two maps does not match what the relay expects, it writes nothing more. The player stays locked and the trip is marked as a conflict.", "Si les données des deux maps ne correspondent pas à ce que le relay attend, il n'écrit plus rien. Le joueur reste verrouillé et le voyage est marqué en conflit.")}</p>
<p>{t(f'Run <code>dzbs list</code> to see it, then choose which character to keep. The relay checks your choice against the real data first. <a href="{readme}#settling-a-conflict">See the commands for each case</a>.', f'Lancez <code>dzbs list</code> pour le voir, puis choisissez le personnage à garder. Le relay compare d&#39;abord votre choix aux données réelles. <a href="{readme}#régler-un-conflit">Voir les commandes pour chaque cas</a>.')}</p></div>
</section>
<section class="bloc" id="faq"><h2>{t("Questions from admins", "Questions d'admins")}</h2><div class="faq">{q}</div></section>
</main>
<footer><p>{t(f'Something unclear or broken? <a href="{REPO}/issues">Open an issue on GitHub</a>.', f'Un point obscur ou un problème ? <a href="{REPO}/issues">Ouvrez une issue sur GitHub</a>.')}</p>
<p>{t("MIT licence. Independent project, not affiliated with Bohemia Interactive.", "Licence MIT. Projet indépendant, non affilié à Bohemia Interactive.")}</p></footer>
</body>
</html>
'''


def apostrophes(html):
    """Apostrophes typographiques dans le texte, jamais dans les balises ni le code."""
    html = html.replace("&#39;", "'")
    morceaux = re.split(r"(<code>.*?</code>|<[^>]*>)", html, flags=re.S)
    return "".join(m if m.startswith("<") else m.replace("'", "\u2019") for m in morceaux)


for lang, nom in (("en", "index.html"), ("fr", "fr.html")):
    (ICI / nom).write_text(apostrophes(page(lang)), encoding="utf-8")
