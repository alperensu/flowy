# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · **Español** · [Deutsch](README.de.md) · [Português (BR)](README.pt-BR.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy es un reproductor de música sin anuncios, ligero y de código abierto para Windows y Android, escrito en Rust y Slint. Usa YouTube Music como fuente de música y no necesitas crear una cuenta. Si emparejas el teléfono con el ordenador, comparten una única biblioteca por tu red doméstica, sin servidor en la nube.

> La interfaz está disponible en turco, inglés, español, alemán, portugués (Brasil), francés, ruso y japonés; se elige según el idioma del sistema y, si no hay coincidencia, se usa inglés. Las traducciones son bienvenidas; consulta [Contribuir](#contribuir).

## Características

- **Búsqueda y exploración:** canciones y vídeos de YouTube Music, además de páginas de artistas, álbumes y listas de reproducción. La página de artista muestra el último lanzamiento y la discografía completa, que se puede buscar, filtrar y ordenar. Los resultados se ordenan según lo que escuchas, y las canciones de tu biblioteca aparecen enseguida, también sin conexión. Todo ocurre en tu dispositivo y se puede desactivar en los ajustes.
- **Inicio personalizado:** la página de inicio puede seguir tu historial de escucha. El historial nunca sale de tu ordenador. Si prefieres, puedes pasar a listas genéricas u ocultar a los artistas que no quieras ver.
- **Reproducción:** pantalla de reproducción actual, letras de LRCLIB con lectura en letras latinas para japonés, coreano y chino, una cola que puedes reordenar, fundido entre canciones (crossfade), normalización del volumen, salto de silencios, efectos de sonido (como lo-fi, eco y reverberación), velocidad y tono guardados por canción y temporizador de apagado.
- **Ecualizador de 10 bandas** con ajustes predefinidos y preamplificador.
- **Reproducción aleatoria inteligente:** añade canciones recomendadas a la cola; el modo aleatorio normal también evita lo que sonó hace poco y los artistas repetidos seguidos.
- **Descargas y modo sin conexión:** descarga canciones a propósito, elige la calidad y escúchalas sin conexión.
- **Panel de acordes e instrumentos:** los acordes y la tonalidad se reconocen en local a partir del audio (sin red), con diagramas de guitarra, ukelele y piano, transposición y cejilla.
- **Biblioteca:** canciones favoritas, listas locales, filtros y orden, y una paleta de búsqueda rápida (Ctrl+K).
- **Tu propia música:** añade carpetas en los ajustes (Biblioteca, Archivos locales) y Flowy reproduce MP3, FLAC, M4A, OGG Vorbis, Opus y WAV con sus etiquetas y carátulas, mezclados con canciones de YouTube Music. Los archivos solo se leen, nunca se copian ni se suben.
- **Idiomas de la interfaz:** turco, inglés, español, alemán, portugués (Brasil), francés, ruso y japonés, elegidos según el sistema o en los ajustes.
- **Resumen del año y archivos:** la página de estadísticas reproduce un resumen del año («Yılın özeti») en el ordenador y en el teléfono; el año, el mes, la semana, tus canciones más escuchadas o una sola canción se pueden guardar como tarjeta, copiar en el ordenador o compartir desde el teléfono. Los ajustes se exportan e importan como archivo JSON, y las listas se exportan como M3U8 o JSON.
- **Teléfono y ordenador:** emparejamiento por código QR, una biblioteca compartida, control remoto, traspaso de la reproducción y descargas automáticas por tu red doméstica (ver más abajo).
- **Importación:** trae listas de Spotify y de YouTube pegando un enlace (Biblioteca, luego Importar lista). La vía de Spotify sin cuenta solo lee las primeras 100 canciones de una lista; copiar la lista completa desde Spotify lo soluciona. También puedes transferir tu perfil de YouTube Music (favoritas y listas) iniciando sesión.
- **Conexiones:** Discord Rich Presence y scrobbling a ListenBrainz y Last.fm (para Last.fm usas tu propia clave de API).
- **Estadísticas de artistas:** datos públicos en las páginas de artista (oyentes mensuales de Spotify mediante una coincidencia con MusicBrainz) y el recuento mensual de reproducciones de Flowy, que es opcional. Tus propias estadísticas de escucha se calculan en tu ordenador.
- **Modo juego:** mientras hay un juego en marcha, Flowy consume los mínimos recursos y la música sigue sonando.
- **Perfiles de rendimiento:** Ahorro de batería, Equilibrado y Fluido, y un modo ligero que desactiva los efectos visuales.
- **Temas:** Klasik, Plakçı (una tienda de discos con tocadiscos) y Sinema (la carátula ocupa toda la ventana con la letra encima), en el ordenador y en el teléfono.
- **Aspecto:** barra de título propia, color de acento a partir de la carátula, transparencia Mica o Acrylic y renderizado por software en equipos donde OpenGL no arranca.
- **Minirreproductor (Windows):** una ventana pequeña que queda siempre encima, en tres tamaños, con los colores de la carátula, la línea actual de la letra y controles de me gusta, volumen y posición. También funciona en el modo juego.
- **Tarjetas de letras:** elige hasta cinco líneas y conviértelas en una imagen con la carátula, sus colores y la forma de onda de la canción. Escoge el aspecto y el formato (publicación o historia) y guárdala o cópiala en el ordenador, o guárdala o compártela en el teléfono.
- **Atajos de teclado:** pulsa F1 o Ctrl+/ en la aplicación para ver la lista completa.
- **Sesión privada** y **actualizaciones automáticas** con comprobación de firma (solo en la versión instalada con el instalador).

## Teléfono y ordenador

Flowy para Android es el mismo reproductor en el teléfono. El ordenador es el hogar de tu biblioteca; un teléfono emparejado guarda una copia completa y la edita directamente. Nada pasa por un servidor de Flowy.

- **Emparejamiento con código QR:** en el ordenador abre Ajustes > Dispositivos, activa el uso compartido y elige «Añadir dispositivo». El código QR y el texto de emparejamiento caducan a los 2 minutos. Escanea el código con el teléfono (el permiso de la cámara solo se pide al abrir el escáner) y aprueba la solicitud en el ordenador. Sin tu aprobación no se comparte nada.
- **Una biblioteca compartida:** los cambios en el ordenador (favoritos, listas, carpetas compartidas) llegan al teléfono en pocos segundos. En el teléfono puedes crear, renombrar, borrar y ordenar listas, y añadir o quitar canciones; los cambios hechos cuando el ordenador no está al alcance esperan en una cola y se envían en orden. Cada dispositivo puede o no tener permiso para editar y para controlar la reproducción.
- **Control remoto y traspaso:** el teléfono puede reproducir, pausar, saltar y cambiar el volumen en el ordenador. «Continuar en este dispositivo» pasa la cola y la posición a un dispositivo emparejado en ambos sentidos.
- **Hecho para el teléfono:** menús en hojas inferiores, deslizar para cambiar de canción, controles en la pantalla de bloqueo y en las notificaciones, widget de inicio, temporizador de sueño, tarjetas de letras y Android Auto (abre antes Flowy una vez en el teléfono).

**Límites conocidos:** compartir solo funciona en la misma red local. Los favoritos hechos en el teléfono antes de vincularlo o antes de la versión 0.5.6 hay que transferirlos una vez. La app de Android se instala desde GitHub, no desde Google Play. Las funciones se han probado con pruebas automáticas y en el emulador de Android, aún no en muchos teléfonos reales, y Android Auto no se ha probado en un coche real.

## Descarga

Consigue la última versión en la [página de Releases de GitHub](https://github.com/alperensu/flowy/releases/latest). Los archivos para Windows y Android están en la misma página de la versión. Para Windows, elige uno de estos dos archivos:

- **`Flowy_<versión>_x64-setup.exe` (recomendado):** el instalador. No pide permisos de administrador y se instala solo para tu usuario, en `%LOCALAPPDATA%\Flowy`. Añade accesos directos en el menú Inicio y en el escritorio, y se puede desinstalar desde «Aplicaciones y características».
- **`Flowy_<versión>_x64-portable.zip`:** la versión portátil. Descomprime el zip en una carpeta y ejecuta `Flowy.exe`. No se actualiza sola; cuando salga una versión nueva tendrás que descargar el zip a mano.

Se necesita Windows 10 u 11 (64 bits).

### El aviso «Windows protegió su PC»

El instalador de Flowy está firmado con la clave de actualización propia de Flowy (minisign / Ed25519), no con un certificado de firma de código de pago de Windows. La aplicación comprueba esa firma antes de instalar una actualización, pero Windows no conoce esa clave, así que SmartScreen puede mostrar un aviso la primera vez que abras el instalador. Para continuar, pulsa **Más información y luego Ejecutar de todas formas**.

Para comprobar que tu archivo es el de la página de la versión, compara su hash SHA-256 con el de las notas de la versión:

```powershell
Get-FileHash .\Flowy_<versión>_x64-setup.exe -Algorithm SHA256
```

### Android

La app de Android no está en Google Play. Descarga el APK firmado desde la misma página de GitHub que los archivos de Windows. Para casi todos los teléfonos sirve `arm64-v8a`; `x86_64` es para emuladores y dispositivos x86. Hace falta Android 8.0 o superior, y Android te pedirá permitir instalar apps desde el navegador o el gestor de archivos que uses. En esa misma página encontrarás los hashes SHA-256 en `SHA256SUMS.txt`.

## Privacidad

- Flowy no tiene un servidor propio para tus datos: sin cuenta, sin analítica y sin telemetría.
- Tu historial de escucha, la biblioteca y los ajustes se quedan en tu ordenador: la base de datos en `%APPDATA%\Flowy` y las cachés en `%LOCALAPPDATA%\Flowy`.
- Compartir con el teléfono está desactivado hasta que lo actives y apruebes un dispositivo. Funciona solo en la red local; ningún dato de la biblioteca va a un servidor de Flowy. Las conexiones se cifran con un certificado fijado y solo aceptan direcciones de red privada.
- Opcional: si activas SponsorBlock, se envía a SponsorBlock un resumen corto del identificador de la canción en curso. Si conectas Discord y permites escuchar juntos, la canción y la posición se transmiten por el mismo Worker que el contador de reproducciones.
- Para buscar y reproducir, la aplicación se conecta a YouTube Music, y a LRCLIB para las letras. Esos servicios tienen sus propias condiciones de privacidad. Las páginas de artista también pueden contactar con MusicBrainz y con las páginas públicas de Spotify para mostrar estadísticas.
- **Iniciar sesión en YouTube es opcional.** «Iniciar sesión con YouTube Music» abre la página de Google en una ventana aparte (Microsoft Edge WebView2) que solo abre por https páginas de inicio de sesión de Google y YouTube. Flowy no ve tu contraseña ni lee la página. Solo guarda tus cookies de sesión de YouTube, en el almacén de credenciales de Windows, y las borra al cerrar sesión; el perfil temporal del navegador se borra al cerrar la ventana. En esa ventana se desactivan las sesiones vinculadas al dispositivo de Chromium, porque su clave se perdería con el perfil temporal. También puedes iniciar sesión con un código.
- Flowy fija el país y el idioma de las peticiones a YouTube Music según la región de Windows. Si no se puede leer la región, usa Turquía por defecto.
- Se conecta a GitHub (api.github.com y los archivos de las versiones) para buscar versiones nuevas. Las actualizaciones automáticas se pueden desactivar en Ajustes > Actualizaciones. El enlace de Spotify o YouTube que das a la importación de listas se envía a ese servicio.
- **Contador de reproducciones opcional:** Flowy puede contar las escuchas por artista. Está desactivado por defecto y se te pregunta una sola vez. Si aceptas, a un pequeño Cloudflare Worker (código en [`services/sayac`](../../services/sayac)) solo se envía el identificador de canal de YouTube del artista y, de forma opcional, el identificador de vídeo de YouTube de la canción. No se guarda el agente de usuario ni ninguna cuenta. Tu dirección IP se usa para limitar la frecuencia de peticiones y no se escribe en la base de datos del contador. En una sesión privada no se envía nada. Puedes desactivarlo cuando quieras en Ajustes.
- Discord, ListenBrainz y Last.fm solo reciben datos si los conectas. Los secretos, como los tokens, se guardan en el almacén de credenciales de Windows y no en archivos de texto plano. Una sesión privada no les envía nada.
- Si envías comentarios desde Ajustes, la valoración, el texto que escribas y la versión de la aplicación van al mismo Worker.
- Puedes borrar tu historial de escucha en Ajustes > Privacidad.
- Desinstalar la aplicación no borra las carpetas de datos. Para eliminarlo todo, borra las dos carpetas a mano.

## Compilar desde el código fuente

Necesitas Rust (versión estable, cadena de herramientas MSVC) y Visual Studio Build Tools (carga de trabajo de C++).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Para los archivos de la versión (instalador, zip portátil, firma) consulta [docs/release.md](../release.md) (en turco).

### Desarrollo

- `FLOWY_DATA_DIR=<carpeta>`: guarda la base de datos (`flowy.db`) y las cachés (`images/`, `ytmusic/`) en esta carpeta. Si no se indica, la base de datos está en `%APPDATA%\Flowy` y las cachés en `%LOCALAPPDATA%\Flowy`. Usa una carpeta temporal en las pruebas manuales y de demostración para no tocar datos reales.
- `--demo-play "consulta"`: busca y reproduce los primeros resultados con volumen bajo (como máximo 15 %), para mediciones y capturas. Solo en compilaciones de depuración.
- `--demo-route <página>`: abre una página al iniciar (`home`, `search:<consulta>`, `library`, `artist:<id>`, `album:<id>`, `playlist:<id|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<consulta>]`), para las capturas de `docs/design/shots/`. Solo en compilaciones de depuración.
- `--software-fallback`: la opción con la que la aplicación se reinicia sola cuando OpenGL no arranca. Se abre con renderizado por software y muestra el aviso de respaldo. La marca persistente `ui.gl_failed` solo la escribe un fallo real de arranque de OpenGL, no esta opción; la opción «Reintentar OpenGL» de Ajustes > Apariencia la borra.

## Contribuir

Los informes de errores, las ideas y los pull requests son bienvenidos. **Las traducciones también**, tanto de estos README como de la interfaz de la aplicación. En [CONTRIBUTING.md](../../CONTRIBUTING.md) (en inglés) tienes cómo compilar, probar y enviar un cambio. La CI ejecuta `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` y `cargo test --workspace`.

## Licencia

GPL-3.0-or-later. Consulta el archivo [LICENSE](../../LICENSE) para más detalles.
