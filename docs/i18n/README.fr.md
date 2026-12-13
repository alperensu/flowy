# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · [Deutsch](README.de.md) · [Português (BR)](README.pt-BR.md) · **Français** · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy est un lecteur de musique de bureau pour Windows, sans publicité, léger et open source, écrit en Rust et Slint. Il utilise YouTube Music comme source de musique et ne demande aucun compte.

> Pour le moment, l'interface de l'application n'existe qu'en turc. Les traductions de l'interface sont les bienvenues, voir [Contribuer](#contribuer).

## Fonctionnalités

- **Recherche et navigation :** titres et vidéos de YouTube Music, ainsi que les pages d'artistes, d'albums et de playlists.
- **Accueil personnalisé :** la page d'accueil peut suivre votre historique d'écoute. Cet historique ne quitte jamais votre ordinateur. Si vous préférez, passez à des listes génériques ou masquez les artistes que vous ne voulez pas voir.
- **Lecture :** écran de lecture en cours, paroles via LRCLIB, file d'attente réorganisable, fondu enchaîné (crossfade), normalisation du volume, saut des silences et minuteur de mise en veille.
- **Égaliseur 10 bandes** avec préréglages et préampli.
- **Lecture aléatoire intelligente :** glisse des titres recommandés dans la file ; le mode aléatoire classique repousse aussi les titres joués récemment et évite de répéter le même artiste à la suite.
- **Téléchargements et écoute hors ligne :** téléchargez des titres à la demande, choisissez la qualité et écoutez sans connexion.
- **Panneau d'accords et d'instruments :** les accords et la tonalité sont reconnus en local à partir de l'audio (aucun accès réseau), avec des diagrammes de guitare, de ukulélé et de piano, la transposition et le capodastre.
- **Bibliothèque :** titres aimés, playlists locales, filtrage et tri, et une palette de recherche rapide (Ctrl+K).
- **Import :** importez des playlists Spotify et YouTube en collant un lien (Bibliothèque, puis Importer une liste). La voie Spotify sans compte ne lit que les 100 premiers titres d'une liste ; copier la liste entière depuis Spotify contourne cette limite. Vous pouvez aussi transférer votre profil YouTube Music (titres aimés et playlists) en vous connectant.
- **Connexions :** Discord Rich Presence, et scrobbling vers ListenBrainz et Last.fm (pour Last.fm, vous saisissez votre propre clé d'API).
- **Statistiques d'artistes :** données publiques sur les pages d'artistes (auditeurs mensuels Spotify via une correspondance MusicBrainz) et le nombre d'écoutes mensuelles Flowy, facultatif. Vos propres statistiques d'écoute sont calculées sur votre ordinateur.
- **Mode jeu :** pendant qu'un jeu tourne, Flowy consomme un minimum de ressources et la musique continue.
- **Profils de performance :** Économie de batterie, Équilibré et Fluide, plus un mode léger qui coupe les effets visuels.
- **Apparence :** barre de titre personnalisée, couleur d'accentuation tirée de la pochette, transparence Mica ou Acrylic, et rendu logiciel sur les ordinateurs où OpenGL ne démarre pas.
- **Raccourcis clavier :** dans l'application, F1 ou Ctrl+/ affiche la liste complète.
- **Session privée** et **mises à jour automatiques** avec vérification de la signature (uniquement pour la version installée avec le programme d'installation).

## Téléchargement

Récupérez la dernière version sur la [page des Releases GitHub](https://github.com/alperensu/flowy/releases/latest). Il y a deux fichiers :

- **`Flowy_<version>_x64-setup.exe` (recommandé) :** le programme d'installation. Il ne demande pas de droits d'administrateur et s'installe uniquement pour votre utilisateur, dans `%LOCALAPPDATA%\Flowy`. Il ajoute des raccourcis dans le menu Démarrer et sur le bureau, et se désinstalle depuis « Applications et fonctionnalités ».
- **`Flowy_<version>_x64-portable.zip` :** la version portable. Décompressez le zip dans un dossier et lancez `Flowy.exe`. Elle ne se met pas à jour toute seule ; à la sortie d'une nouvelle version, téléchargez le nouveau zip à la main.

Windows 10 ou 11 (64 bits) est requis.

### L'avertissement « Windows a protégé votre ordinateur »

Le programme d'installation de Flowy est signé avec la clé de mise à jour propre à Flowy (minisign / Ed25519), et non avec un certificat payant de signature de code Windows. L'application vérifie cette signature avant d'installer une mise à jour, mais Windows ne connaît pas cette clé : SmartScreen peut donc afficher un avertissement la première fois que vous ouvrez l'installateur. Pour continuer, cliquez sur **Informations complémentaires, puis Exécuter quand même**.

Pour vérifier que votre fichier est bien celui de la page de la version, comparez son empreinte SHA-256 avec celle des notes de version :

```powershell
Get-FileHash .\Flowy_<version>_x64-setup.exe -Algorithm SHA256
```

## Confidentialité

- Flowy n'a pas de serveur propre pour vos données : ni compte, ni analyse d'usage, ni télémétrie.
- L'historique d'écoute, la bibliothèque et les réglages restent uniquement sur votre ordinateur : la base de données dans `%APPDATA%\Flowy`, les caches dans `%LOCALAPPDATA%\Flowy`.
- Pour la recherche et la lecture, l'application se connecte à YouTube Music, et à LRCLIB pour les paroles. Ces services ont leurs propres conditions de confidentialité. Les pages d'artistes peuvent aussi interroger MusicBrainz et les pages publiques de Spotify pour afficher des statistiques.
- Flowy détermine le pays et la langue des requêtes vers YouTube Music d'après la région de Windows. Si la région est illisible, la Turquie est utilisée par défaut.
- Pour chercher les nouvelles versions, il se connecte à GitHub (api.github.com et les fichiers des versions). Les mises à jour automatiques se désactivent dans Réglages > Mises à jour. Le lien Spotify ou YouTube que vous donnez à l'import de playlists est envoyé à ce service.
- **Compteur d'écoutes facultatif :** Flowy peut compter les écoutes par artiste. Il est désactivé par défaut et la question n'est posée qu'une fois. Si vous acceptez, seuls l'identifiant de chaîne YouTube de l'artiste et, en option, l'identifiant de vidéo YouTube du titre sont envoyés à un petit Cloudflare Worker (code dans [`services/sayac`](../../services/sayac)). L'adresse IP, l'agent utilisateur et le compte ne sont pas enregistrés. En session privée, rien n'est envoyé. Vous pouvez le désactiver à tout moment dans les Réglages.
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
