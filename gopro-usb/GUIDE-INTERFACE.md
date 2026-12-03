# GoPro USB — Guide de passation pour une IA

## Contexte

GoPro USB est une application de bureau Windows en Rust, avec eframe/egui. Elle affiche le flux d’une GoPro compatible via USB et permet de transformer l’image sur le PC.

## Interface et comportement

La disposition s’inspire de Streamlabs. Un bandeau sombre contient le nom de l’application, la charge CPU/GPU et le menu de langue. L’aperçu 16:9 est centré dans la zone principale. Les réglages sont en dessous, en deux colonnes avec défilement vertical. Le panneau Caméra se trouve à gauche et les filtres repliables à droite. Les libellés des filtres sont au-dessus des curseurs pour éviter les débordements horizontaux. Vérifier la largeur minimale de la fenêtre et les libellés longs avant toute modification.

- **Caméras** — la recherche USB démarre à l’ouverture et reprend environ toutes les 15 secondes lorsqu’aucune caméra n’est détectée. Le bouton de recherche permet de relancer le scan et affiche un indicateur à sa droite. Plusieurs GoPro peuvent être listées, avec un seul flux actif. L’adresse manuelle et la lecture des capacités se trouvent sous **Connexion USB**.
- **Résolution** — 360p, 480p, 720p, 1080p HD, 1440p 2K et 2160p 4K restent visibles. Une résolution confirmée est affichée sans suffixe. Une sortie supérieure à la meilleure source confirmée est indiquée comme générée. Une taille inférieure obtenue par conversion est indiquée comme redimensionnée. L’aperçu intégré utilise un tampon de 800 × 450, même avec un traitement 4K en amont.
- **Cadence** — 15, 24, 30, 50, 60, 75 et 120 FPS. La sélection par défaut est 30 FPS. La HERO13 testée produit environ 29,97 FPS. Au-dessus de la cadence native arrondie, FFmpeg génère des images intermédiaires par fusion. En dessous, FFmpeg prélève moins d’images. La cadence mesurée dans l’aperçu peut différer de la cible.
- **Champ de vision** — Large, Linéaire, Étroit et SuperView peuvent être proposés selon la caméra et la résolution source. Un mode est confirmé après décodage d’une image. Les dimensions et la cadence source proviennent du flux reçu. En cas d’échec, laisser le contrôle visible et indiquer l’état de la recherche.
- **GPU** — Auto par défaut, CPU explicite ou adaptateur D3D11 nommé. L’accélération concerne le décodage. FFmpeg applique les filtres et l’interpolation côté CPU. Les pourcentages consultent les compteurs système Windows et représentent la charge des machines et adaptateurs, pas la charge exclusive de l’application.
- **Image** — luminosité, contraste, saturation, gamma, netteté, zoom numérique et miroirs X/Y. Réinitialiser rétablit les valeurs d’origine. Les filtres sont appliqués dans FFmpeg, sur le PC. Les curseurs appliquent les filtres pendant le glissement, sans redémarrer la caméra ni le décodeur.
- **Langues** — français, anglais, espagnol, japonais, russe et allemand. Les libellés principaux sont traduits. Les détails techniques renvoyés par FFmpeg ou la caméra peuvent rester dans leur langue d’origine.
- **Préférences** — langue, adresse, résolution, champ de vision, FPS, GPU et filtres sont sauvegardés dans `%LOCALAPPDATA%\GoPro USB\settings.json` et relus au lancement.

## Style et intégration Windows

La référence Streamlabs concerne la disposition et les surfaces sombres. GlassDock a servi de référence pour les contours doux et les reflets de la maquette. La palette souhaitée est bleu `#0D66FE` pour les interactions, bleu clair `#B7E7FC` pour les informations, vert `#1CEE1F` pour le direct, jaune `#F5C700` pour la recherche, rouge `#EF3E2E` pour les erreurs, avec texte blanc ou noir selon le fond. Les fichiers `assets/camera.svg`, `assets/camera.png` et `assets/camera.ico` déclinent le logo avec objectif bleu. `build.rs` intègre l’ICO au binaire. La fenêtre et la zone de notification utilisent le PNG.

Un raccourci dans le dossier **Démarrage** de la session ouvre l’exécutable avec `--background`. La fenêtre démarre masquée. La croix masque aussi la fenêtre et laisse la capture active. Tant qu’elle est masquée, la fenêtre disparaît de la barre des tâches et d’Alt+Tab. L’icône peut être rangée dans les icônes masquées près de l’horloge. Le double-clic ou **Ouvrir GoPro USB** restaure la fenêtre. **Quitter** arrête la capture et ferme l’application. Une deuxième ouverture restaure l’instance existante.

## Repères dans le code

| Partie | Emplacement |
|---|---|
| Découverte USB et validation des modes | `src/main.rs`, `discover`, `confirmed_modes`, `preferred_mode` |
| Démarrage et arrêt de la caméra | `webcam_get`, `camera`, `Session::receive` |
| Traitement et aperçu | `filters`, `Session`, `Studio::update` |
| Traductions et libellés | `translate`, `tr`, `resolution_label`, `fps_label` |
| Préférences | `config_path`, `Studio::load`, `Studio::save` |
| Zone de notification et instance unique | `create_tray`, `open_window`, `main` |

La caméra expose une liaison réseau par le câble USB. L’application commande la GoPro avec l’API webcam HTTP et reçoit le flux MPEG-TS sur UDP 8554. Elle utilise `curl.exe`, `ffmpeg.exe` et PowerShell pour la découverte et les compteurs. FFmpeg fournit des images RGBA à l’interface. La recherche et la lecture tournent sur des threads de fond. Le pilote USB réseau de Windows suffit à cette chaîne.

## Points ouverts et vérification

- **OBS** — les composants DirectShow x64 et x86 sont embarqués dans l’exécutable et extrait au premier lancement dans AppData/Local/GoPro USB/Camera. Chaque GoPro est identifiée par son numéro de série, ou par son adresse USB si celui-ci est indisponible. Les associations entre identités et numéros sont stockées dans cameras.json. Une image décodée déclenche l’enregistrement par utilisateur d’un périphérique nommé « GoPro USB 1 · HERO13 Black », par exemple. Le périphérique disparaît de l’énumération au débranchement ou à l’arrêt de l’application. Après une fermeture forcée, le processus de surveillance arrête la capture et retire les entrées. Le lancement suivant récupère aussi un état webcam resté actif si le surveillant a lui-même été terminé.
- **Plusieurs flux** — la caméra sélectionnée utilise les réglages de l’interface. Les autres GoPro connectées sont publiées en arrière-plan avec leur flux 1080p30 standard sur des ports UDP distincts. Les destinations DirectShow sont indépendantes. Le test scripts/verify-multiple-cameras.py vérifie deux sources simultanées et leur retrait avec FFmpeg comme client DirectShow. Le branchement simultané de plusieurs GoPro physiques reste à tester.
- **Composant natif** — native/GoProCapture.cpp et native/shared.inl adaptent UnityCapture (MIT). GUIDs et mémoire partagée sont spécifiques à GoPro USB. Les classes DirectShow du projet amont servent à la sortie. build.rs compile la DLL avec MSVC avant de l’embarquer dans Rust. src/vcam.rs gère installation, mémoire partagée, noms, identités et enregistrement. La DLL est versionnée dans AppData pour permettre une mise à jour pendant qu’un client utilise une version précédente.
- **Résolution de sortie** — la caméra virtuelle reçoit les images traitées à la résolution choisie, jusqu’à 3840 × 2160. Le canvas de l’interface reçoit une version réduite à 800 × 450. Le filtre DirectShow adapte ces images au format demandé par le client. Une résolution 4K produite à partir d’une GoPro USB HD reste générée.

- **Modes matériels** — le 720p et le 1080p autour de 30 FPS ont été mesurés sur la HERO13. Tester les autres modèles et le changement de caméra avant d’annoncer leur compatibilité. Le 4K et les cadences générées sont des traitements logiciels.
- **Tests** — exécuter `cargo +stable-x86_64-pc-windows-msvc test --release` et `cargo +stable-x86_64-pc-windows-msvc build --release`. Les tests existants couvrent la sélection d’un champ de vision par résolution et le décodage avec arrêt propre d’un signal interne. Il reste à tester avec matériel la reconnexion, la tenue des cadences élevées et le flux pendant la réduction de la fenêtre. Vérifier également les réglages après fermeture et réouverture.

## Interface WebView2

Depuis la migration de l’interface, Windows affiche les fichiers embarqués du dossier `ui` dans une WebView2 via Wry. `index.html` définit les sections, `style.css` leur apparence et leur adaptation à la largeur, et `interface.js` les interactions. Modifier ces fichiers puis recompiler l’exécutable.

`src/web.rs` expose un protocole local embarqué pour les ressources, l’état JSON et la dernière image RGBA. Le JavaScript récupère ces images et les dessine dans un canvas de 800 × 450. Les commandes passent par `window.ipc.postMessage` et sont validées dans Rust. La page ne charge pas de contenu distant et aucune écoute réseau HTTP n’est nécessaire pour cette interface. La capture de la GoPro continue d’utiliser le réseau USB et UDP décrits plus haut.

La création de fenêtre et le cycle de vie restent gérés par eframe. La capture, les filtres, les préférences, la découverte USB et la zone de notification restent en Rust. WebView2 Runtime est nécessaire sur Windows. Le composant DirectShow est maintenant fourni par le module vcam décrit plus haut.


## Traitement en direct et récupération après arrêt forcé

Une seule chaîne FFmpeg reçoit, décode et traite le flux. Les filtres eq, crop, cas, hflip et vflip reçoivent leurs commandes pendant la lecture via une liaison ZeroMQ limitée à l’adresse de boucle locale. Les curseurs envoient leurs valeurs pendant le glissement avec un regroupement de 30 ms. La chaîne utilise framerate pour la fusion d’images et quatre threads de filtre. Les réglages d’image gardent le même processus FFmpeg et le même flux USB. Un changement de résolution ou de cadence reconstruit la chaîne de traitement. La caméra conserve son flux pendant cette opération.

Le test Rust filter_changes_keep_the_decoder_running vérifie sur les pixels qu’un changement de luminosité est effectivement appliqué sans changer de processus FFmpeg. Le test de mesure ignoré measure_camera_modes nécessite une HERO13 branchée et la fermeture préalable de l’application. Les mesures locales sont stockées dans AppData/Local/GoPro USB/performance-last.json. Elles décrivent le débit de traitement et ne mesurent pas le délai optique entre la scène filmée et l’écran.

L’application embarque maintenant les composants DirectShow 64 bits et 32 bits. L’enregistrement par utilisateur ajoute un DevicePath propre à chaque caméra et prend en charge la négociation RGB24, RGB32 et ARGB32. Tester chaque application cliente ciblée. La seule présence dans OBS ne prouve pas la compatibilité TikTok LIVE Studio.

Le module watch lance un petit processus de surveillance indépendant de l’interface, avec le même exécutable et l’argument --watch-parent. Il attend la fin du processus principal, arrête ses enfants FFmpeg puis demande webcam/stop pour les caméras encore associées à ce processus. Les propriétaires sont enregistrés dans le sous-dossier Capture. Un mutex Windows synchronise le nettoyage et les nouvelles captures. Si une nouvelle instance a repris la caméra, le surveillant précédent laisse sa capture active. Au prochain lancement, la détection peut aussi arrêter un état webcam resté actif avant de relancer le scan. La croix masque la fenêtre et laisse l’application tourner. La commande Quitter arrête l’application et ses captures.

## Validation sur la HERO13 — 17 novembre 2026

La matrice matérielle couvre six résolutions et sept cadences. En 1080p, les débits mesurés atteignent 50,0 FPS pour 50 demandées et 59,9 FPS pour 60 demandées. La sortie 4K reste autour de 28 à 30 FPS sur cette machine, même avec une cible supérieure ; l’interface signale un débit inférieur à la cible. Ces mesures concernent les images traitées, dont les images générées au-dessus du débit source.

Le test d’arrêt forcé du processus principal a ramené la caméra à l’état 1 et supprimé ses processus enfants. La relance de l’exécutable a repris le mode webcam (état 2) sans débranchement. Si toute l’arborescence de processus, surveillant compris, est terminée, le nettoyage immédiat ne peut pas être garanti ; la récupération au démarrage reste disponible. Les tests natifs valident six conversions de taille et deux caméras virtuelles simultanées. TikTok LIVE Studio reste à vérifier avec son interface réelle.

## Publication Media Foundation (ajout du 17 novembre 2026)

La caméra DirectShow seule n’est pas énumérée par tous les clients Windows. Le composant supplémentaire native/modern/GoProMF.cpp implémente IMFActivate, IMFMediaSourceEx, IMFMediaStream2, IKsControl et IMFSampleAllocatorControl. Il publie une caméra PnP via MFCreateVirtualCamera, pour la session de l’utilisateur. Le nom Windows reçoit le suffixe « Windows Virtual Camera » ajouté par le système. Chaque slot a un CLSID distinct. Les formats proposés sont NV12, YUY2 et RGB32, avec six résolutions et les cadences de l’interface. Un client peut toujours imposer ses propres restrictions ou refuser les caméras virtuelles.

src/modern.rs embarque la DLL dans l’exécutable et gère l’installation et la publication. La DLL du service doit être installée dans Program Files/GoPro USB et enregistrée dans HKLM : le service Camera Frame Server tourne comme LocalService, indépendamment du compte interactif. L’argument --install-modern-camera effectue cette installation avec les droits administrateur. Le premier lancement propose la demande UAC une seule fois ; en cas de refus, le bouton « Installer la caméra Windows » permet de réessayer. La caméra DirectShow continue de fonctionner. Aucun accès caméra global ni réglage de confidentialité Windows n’est désactivé.

Le processus de capture détient un Publisher par GoPro. Les images RGBA traitées sont aussi copiées dans un tampon partagé avec le service lorsqu’un client ouvre la caméra Windows. Le service détient ce tampon et son mutex global ; les droits sont limités à LocalService, System et au compte de l’utilisateur. Chaque lecteur a sa propre file de demandes bornée et son horloge. Le composant fait la conversion NV12/YUY2/RGB et adapte les dimensions demandées. La durée de vie Session retire le périphérique à la destruction du Publisher ou à la fin du processus. L’application ne détient pas de lecteur exclusif de sa propre caméra virtuelle.

Validation : python scripts/verify-modern-camera.py --local vérifie la source réelle avec un SourceReader Media Foundation, sans installation. Les trois formats transmettent des pixels et réussissent. Sans argument, le script vérifie en plus l’énumération PnP et l’activation à travers Camera Frame Server, après installation administrateur. À ce stade, l’UAC a été annulée et cette seconde validation reste à faire ; ne pas annoncer une compatibilité universelle ni un test TikTok réussi. Les tests DirectShow et Rust existants restent verts.

## Découplage de la sortie et orientation

La lecture FFmpeg ne transmet plus directement aux composants caméra. Deux workers séparés (DirectShow et Media Foundation) consomment chacun une file limitée à la dernière image. Un client lent ne bloque donc ni le décodeur ni l’autre composant. Les buffers en attente sont réutilisés et remplacés ; aucune file de plusieurs secondes n’est conservée. Les attentes du mutex côté émetteur DirectShow sont bornées à 2 ms.

La copie vers la sortie renverse les lignes, pour compenser l’ordre de lignes des composants de capture actuels. Le tampon d’aperçu reste inchangé et les contrôles Miroir X/Y gardent leur signification. Le test exported_rows_match_the_preview vérifie les pixels rouges en haut et bleus en bas via un véritable client DirectShow.

La génération d’images pour les petites sorties est faite après réduction de la taille ; les sorties supérieures au HD gardent la génération avant agrandissement. Le graphe évite une deuxième conversion de taille lorsque la sortie correspond déjà. Le sélecteur GPU concerne le décodage, tandis que les filtres et les images générées restent sur CPU. La cadence de 100 FPS est disponible en plus des valeurs précédentes.

Le composant Media Foundation installé peut continuer à être utilisé quand le code source contient une nouvelle version non encore installée. L’installation n’est pas une preuve de fonctionnement : la lecture native via SourceReader a renvoyé MF_E_HW_MFT_FAILED_START_STREAMING lors des essais. La correction du composant service reste à valider ; ne pas annoncer ce problème résolu. Les derniers essais de pixels DirectShow et de filtres en direct passent.

## Cache des capacités caméra

src/modes.rs sauvegarde uniquement les modes confirmés (résolution, cadence native et champ de vision) dans AppData/Local/GoPro USB/confirmed-modes.json. Aucune image vidéo n’est enregistrée. Le cache est indexé par numéro de série et vérifié avec le modèle et la version du firmware. Au redémarrage, seule l’identité est relue sur la GoPro ; les modes sauvegardés sont réutilisés sans balayer les combinaisons. Un cache absent, illisible, d’une autre version, une caméra différente ou un nouveau firmware déclenche une détection complète. Un résultat vide ou annulé n’est pas sauvegardé. Le bouton Rechercher conserve le cache ; le bouton Revérifier les modes caméra dans USB force sa mise à jour. Un échec de capture avant la première image déclenche une nouvelle détection au maximum une fois par adresse et lancement, pour éviter les boucles. Le premier lancement après ce correctif effectue encore la détection si aucun cache n’existe.
