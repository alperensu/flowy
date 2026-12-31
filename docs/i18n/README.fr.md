# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · [Deutsch](README.de.md) · [Português (BR)](README.pt-BR.md) · **Français** · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy est un lecteur de musique sans publicité, léger et open source pour Windows et Android, écrit en Rust et Slint. Il utilise YouTube Music comme source de musique et ne demande aucun compte. Si vous associez votre téléphone à votre ordinateur, ils partagent une seule bibliothèque sur votre réseau domestique, sans serveur dans le cloud.

> L'interface existe en turc, anglais, espagnol, allemand, portugais (Brésil), français, russe et japonais ; elle suit la langue du système et revient à l'anglais sinon. Les traductions sont les bienvenues, voir [Contribuer](#contribuer).

## Fonctionnalités

- **Recherche et navigation :** titres et vidéos de YouTube Music, ainsi que les pages d'artistes, d'albums et de playlists. La page d'artiste affiche la dernière sortie et la discographie complète, avec recherche, filtres et tri. Les résultats sont classés selon ce que vous écoutez, et les titres de votre bibliothèque apparaissent aussitôt, même hors ligne. Tout se passe sur votre appareil et se désactive dans les paramètres.
- **Accueil personnalisé :** la page d'accueil peut suivre votre historique d'écoute. Cet historique ne quitte jamais votre ordinateur. Si vous préférez, passez à des listes génériques ou masquez les artistes que vous ne voulez pas voir.
- **Lecture :** écran de lecture en cours, paroles via LRCLIB avec lecture en lettres latines pour le japonais, le coréen et le chinois, file d'attente réorganisable, fondu enchaîné (crossfade), normalisation du volume, saut des silences, effets sonores (lo-fi, écho, réverbération…), vitesse et hauteur enregistrées par titre et minuteur de mise en veille.
- **Égaliseur 10 bandes** avec préréglages et préampli.
- **Lecture aléatoire intelligente :** glisse des titres recommandés dans la file ; le mode aléatoire classique repousse aussi les titres joués récemment et évite de répéter le même artiste à la suite.
- **Téléchargements et écoute hors ligne :** téléchargez des titres à la demande, choisissez la qualité et écoutez sans connexion.
- **Panneau d'accords et d'instruments :** les accords et la tonalité sont reconnus en local à partir de l'audio (aucun accès réseau), avec des diagrammes de guitare, de ukulélé et de piano, la transposition et le capodastre.
- **Bibliothèque :** titres aimés, playlists locales, filtrage et tri, et une palette de recherche rapide (Ctrl+K).
- **Votre propre musique :** ajoutez des dossiers dans les réglages (Bibliothèque, Fichiers locaux) ; Flowy lit les MP3, FLAC, M4A, OGG Vorbis, Opus et WAV avec leurs étiquettes et pochettes, mélangés aux titres de YouTube Music. Les fichiers sont seulement lus, jamais copiés ni envoyés.
- **Langues de l'interface :** turc, anglais, espagnol, allemand, portugais (Brésil), français, russe et japonais, choisies selon le système ou dans les réglages.
- **Bilan de l'année et fichiers :** la page des statistiques lit un bilan de l'année (« Yılın özeti ») sur l'ordinateur et sur le téléphone ; l'année, le mois, la semaine, vos titres préférés ou un seul titre peuvent être enregistrés en carte, copiés sur l'ordinateur ou partagés depuis le téléphone. Les réglages s'exportent et s'importent en fichier JSON, et les playlists s'exportent en M3U8 ou JSON.
- **Téléphone et ordinateur :** association par code QR, une bibliothèque partagée, télécommande, transfert de la lecture et téléchargements automatiques sur votre réseau domestique (voir plus bas).
- **Import :** importez des playlists Spotify et YouTube en collant un lien (Bibliothèque, puis Importer une liste). La voie Spotify sans compte ne lit que les 100 premiers titres d'une liste ; copier la liste entière depuis Spotify contourne cette limite. Vous pouvez aussi transférer votre profil YouTube Music (titres aimés et playlists) en vous connectant.
- **Connexions :** Discord Rich Presence, et scrobbling vers ListenBrainz et Last.fm (pour Last.fm, vous saisissez votre propre clé d'API).
- **Statistiques d'artistes :** données publiques sur les pages d'artistes (auditeurs mensuels Spotify via une correspondance MusicBrainz) et le nombre d'écoutes mensuelles Flowy, facultatif. Vos propres statistiques d'écoute sont calculées sur votre ordinateur.
- **Mode jeu :** pendant qu'un jeu tourne, Flowy consomme un minimum de ressources et la musique continue.
- **Profils de performance :** Économie de batterie, Équilibré et Fluide, plus un mode léger qui coupe les effets visuels.
- **Thèmes :** Klasik, Plakçı (un disquaire avec sa platine) et Sinema (la pochette remplit la fenêtre, les paroles défilent dessus), sur l'ordinateur et le téléphone.
- **Apparence :** barre de titre personnalisée, couleur d'accentuation tirée de la pochette, transparence Mica ou Acrylic, et rendu logiciel sur les ordinateurs où OpenGL ne démarre pas.
- **Mini-lecteur (Windows) :** une petite fenêtre toujours au premier plan, en trois tailles, aux couleurs de la pochette, avec la ligne de paroles en cours et les commandes J'aime, volume et position. Il fonctionne aussi en mode jeu.
- **Cartes de paroles :** choisissez jusqu'à cinq lignes et faites-en une image avec la pochette, ses couleurs et la forme d'onde du titre. Choisissez l'apparence et le format (publication ou story), puis enregistrez-la ou copiez-la sur l'ordinateur, enregistrez-la ou partagez-la sur le téléphone.
- **Raccourcis clavier :** dans l'application, F1 ou Ctrl+/ affiche la liste complète.
- **Session privée** et **mises à jour automatiques** avec vérification de la signature (uniquement pour la version installée avec le programme d'installation).

## Téléphone et ordinateur

Flowy pour Android est le même lecteur sur le téléphone. L'ordinateur est le foyer de votre bibliothèque ; un téléphone associé en garde une copie complète et la modifie directement. Rien ne passe par un serveur Flowy.

- **Association par code QR :** sur l'ordinateur, ouvrez Réglages > Appareils, activez le partage et choisissez « Ajouter un appareil ». Le code QR et le texte d'association expirent au bout de 2 minutes. Scannez le code avec le téléphone (l'autorisation de la caméra n'est demandée qu'à l'ouverture du scanner) et approuvez la demande sur l'ordinateur. Rien n'est partagé sans votre approbation.
- **Une bibliothèque partagée :** les changements faits sur l'ordinateur (titres aimés, playlists, dossiers partagés) arrivent sur le téléphone en quelques secondes. Sur le téléphone, vous pouvez créer, renommer, supprimer et trier des playlists, et ajouter ou retirer des titres ; les modifications faites quand l'ordinateur est hors de portée attendent dans une file et sont envoyées dans l'ordre. Chaque appareil peut ou non être autorisé à modifier et à piloter la lecture.
- **Télécommande et transfert :** le téléphone peut lancer, mettre en pause, passer au titre suivant et régler le volume sur l'ordinateur. « Continuer sur cet appareil » transfère la file et la position vers un appareil associé, dans les deux sens.
- **Pensé pour le téléphone :** menus en feuilles du bas, balayage pour changer de titre, commandes sur l'écran de verrouillage et dans les notifications, widget d'accueil, minuteur de sommeil, cartes de paroles et Android Auto (ouvrez d'abord Flowy une fois sur le téléphone).

**Limites connues :** le partage ne fonctionne que sur le même réseau local. Les titres aimés sur le téléphone avant l'association ou avant la version 0.5.6 doivent être transférés une fois. L'application Android s'installe depuis GitHub, pas depuis Google Play. Les fonctions ont été testées avec des tests automatiques et sur l'émulateur Android, pas encore sur beaucoup de vrais téléphones, et Android Auto n'a pas été essayé dans une vraie voiture.

## Téléchargement

Récupérez la dernière version sur la [page des Releases GitHub](https://github.com/alperensu/flowy/releases/latest). Les fichiers pour Windows et Android sont sur la même page de version. Pour Windows, choisissez l'un de ces deux fichiers :

- **`Flowy_<version>_x64-setup.exe` (recommandé) :** le programme d'installation. Il ne demande pas de droits d'administrateur et s'installe uniquement pour votre utilisateur, dans `%LOCALAPPDATA%\Flowy`. Il ajoute des raccourcis dans le menu Démarrer et sur le bureau, et se désinstalle depuis « Applications et fonctionnalités ».
- **`Flowy_<version>_x64-portable.zip` :** la version portable. Décompressez le zip dans un dossier et lancez `Flowy.exe`. Elle ne se met pas à jour toute seule ; à la sortie d'une nouvelle version, téléchargez le nouveau zip à la main.

Windows 10 ou 11 (64 bits) est requis.

### L'avertissement « Windows a protégé votre ordinateur »

Le programme d'installation de Flowy est signé avec la clé de mise à jour propre à Flowy (minisign / Ed25519), et non avec un certificat payant de signature de code Windows. L'application vérifie cette signature avant d'installer une mise à jour, mais Windows ne connaît pas cette clé : SmartScreen peut donc afficher un avertissement la première fois que vous ouvrez l'installateur. Pour continuer, cliquez sur **Informations complémentaires, puis Exécuter quand même**.

Pour vérifier que votre fichier est bien celui de la page de la version, comparez son empreinte SHA-256 avec celle des notes de version :

```powershell
Get-FileHash .\Flowy_<version>_x64-setup.exe -Algorithm SHA256
```

### Android

L'application Android n'est pas sur Google Play. Téléchargez l'APK signé sur la même page GitHub que les fichiers pour Windows. `arm64-v8a` convient à presque tous les téléphones ; `x86_64` sert aux émulateurs et aux appareils x86. Android 8.0 ou plus récent est requis, et Android vous demandera d'autoriser l'installation depuis le navigateur ou le gestionnaire de fichiers utilisé. Les empreintes SHA-256 figurent dans le fichier `SHA256SUMS.txt` sur cette même page.

## Confidentialité

- Flowy n'a pas de serveur propre pour vos données : ni compte, ni analyse d'usage, ni télémétrie.
- L'historique d'écoute, la bibliothèque et les réglages restent uniquement sur votre ordinateur : la base de données dans `%APPDATA%\Flowy`, les caches dans `%LOCALAPPDATA%\Flowy`.
- Le partage avec le téléphone est désactivé tant que vous ne l'activez pas et n'approuvez pas un appareil. Il ne fonctionne que sur le réseau local ; aucune donnée de bibliothèque n'est envoyée à un serveur Flowy. Les connexions sont chiffrées avec un certificat épinglé et n'acceptent que des adresses de réseau privé.
- Facultatif : si vous activez SponsorBlock, une courte empreinte de l'identifiant du titre en cours est envoyée à SponsorBlock. Si vous connectez Discord et autorisez l'écoute à plusieurs, le titre et la position transitent par le même Worker que le compteur d'écoutes.
- Pour la recherche et la lecture, l'application se connecte à YouTube Music, et à LRCLIB pour les paroles. Ces services ont leurs propres conditions de confidentialité. Les pages d'artistes peuvent aussi interroger MusicBrainz et les pages publiques de Spotify pour afficher des statistiques.
- **La connexion à YouTube est facultative.** « Se connecter avec YouTube Music » ouvre la page de Google dans une fenêtre séparée (Microsoft Edge WebView2) qui n'ouvre, en https, que les pages de connexion de Google et de YouTube. Flowy ne voit pas votre mot de passe et ne lit pas la page. Il conserve seulement vos cookies de session YouTube, dans le magasin d'identifiants de Windows, et les supprime à la déconnexion ; le profil temporaire du navigateur est supprimé à la fermeture de la fenêtre. Les sessions liées à l'appareil de Chromium y sont désactivées, car leur clé serait perdue avec le profil temporaire. La connexion par code reste possible.
- Flowy détermine le pays et la langue des requêtes vers YouTube Music d'après la région de Windows. Si la région est illisible, la Turquie est utilisée par défaut.
- Pour chercher les nouvelles versions, il se connecte à GitHub (api.github.com et les fichiers des versions). Les mises à jour automatiques se désactivent dans Réglages > Mises à jour. Le lien Spotify ou YouTube que vous donnez à l'import de playlists est envoyé à ce service.
- **Compteur d'écoutes facultatif :** Flowy peut compter les écoutes par artiste. Il est désactivé par défaut et la question n'est posée qu'une fois. Si vous acceptez, seuls l'identifiant de chaîne YouTube de l'artiste et, en option, l'identifiant de vidéo YouTube du titre sont envoyés à un petit Cloudflare Worker (code dans [`services/sayac`](../../services/sayac)). L'agent utilisateur et le compte ne sont pas enregistrés. Votre adresse IP sert à limiter la fréquence des requêtes et n'est pas écrite dans la base de données du compteur. En session privée, rien n'est envoyé. Vous pouvez le désactiver à tout moment dans les Réglages.
- Discord, ListenBrainz et Last.fm ne reçoivent des données que si vous les connectez. Les secrets, comme les jetons, sont conservés dans le gestionnaire d'identifiants de Windows, pas dans des fichiers en clair. Une session privée ne leur envoie rien.
- Si vous envoyez un avis depuis les Réglages, la note, votre texte et la version de l'application partent vers le même Worker.
- Vous pouvez supprimer votre historique d'écoute dans Réglages > Confidentialité.
- Désinstaller l'application ne supprime pas les dossiers de données. Pour tout effacer, supprimez les deux dossiers à la main.

## Compiler depuis les sources

Il vous faut Rust (version stable, chaîne d'outils MSVC) et Visual Studio Build Tools (charge de travail C++).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Pour les fichiers de version (installateur, zip portable, signature), voir [docs/release.md](../release.md) (en turc).

### Développement

- `FLOWY_DATA_DIR=<dossier>` : la base de données (`flowy.db`) et les caches (`images/`, `ytmusic/`) sont stockés dans ce dossier. Sans cette variable, la base se trouve dans `%APPDATA%\Flowy` et les caches dans `%LOCALAPPDATA%\Flowy`. Utilisez un dossier temporaire pour les essais manuels et les démos afin de ne pas toucher aux vraies données.
- `--demo-play "requête"` : lance une recherche et joue les premiers résultats à faible volume (15 % au plus), pour les mesures et les captures d'écran. Uniquement dans les builds de débogage.
- `--demo-route <page>` : ouvre une page au démarrage (`home`, `search:<requête>`, `library`, `artist:<id>`, `album:<id>`, `playlist:<id|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<requête>]`), pour les captures de `docs/design/shots/`. Uniquement dans les builds de débogage.
- `--software-fallback` : l'option avec laquelle l'application se relance quand OpenGL ne démarre pas. Elle s'ouvre en rendu logiciel et affiche l'avis de repli. Le drapeau persistant `ui.gl_failed` n'est écrit que par un véritable échec de démarrage d'OpenGL, pas par cette option ; l'option « Réessayer OpenGL » dans Réglages > Apparence l'efface.

## Contribuer

Les rapports de bugs, les idées et les pull requests sont les bienvenus. **Les traductions aussi**, tant pour ces README que pour l'interface de l'application. [CONTRIBUTING.md](../../CONTRIBUTING.md) (en anglais) explique comment compiler, tester et proposer une modification. La CI exécute `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` et `cargo test --workspace`.

## Licence

GPL-3.0-or-later. Voir le fichier [LICENSE](../../LICENSE) pour les détails.
