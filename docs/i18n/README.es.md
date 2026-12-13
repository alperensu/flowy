# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · **Español** · [Deutsch](README.de.md) · [Português (BR)](README.pt-BR.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy es un reproductor de música de escritorio para Windows, sin anuncios, ligero y de código abierto, escrito en Rust y Slint. Usa YouTube Music como fuente de música y no necesitas crear una cuenta.

> Por ahora la interfaz de la aplicación solo está en turco. Las traducciones de la interfaz son bienvenidas; consulta [Contribuir](#contribuir).

## Características

- **Búsqueda y exploración:** canciones y vídeos de YouTube Music, además de páginas de artistas, álbumes y listas de reproducción.
- **Inicio personalizado:** la página de inicio puede seguir tu historial de escucha. El historial nunca sale de tu ordenador. Si prefieres, puedes pasar a listas genéricas u ocultar a los artistas que no quieras ver.
- **Reproducción:** pantalla de reproducción actual, letras de LRCLIB, una cola que puedes reordenar, fundido entre canciones (crossfade), normalización del volumen, salto de silencios y temporizador de apagado.
- **Ecualizador de 10 bandas** con ajustes predefinidos y preamplificador.
- **Reproducción aleatoria inteligente:** añade canciones recomendadas a la cola; el modo aleatorio normal también evita lo que sonó hace poco y los artistas repetidos seguidos.
- **Descargas y modo sin conexión:** descarga canciones a propósito, elige la calidad y escúchalas sin conexión.
- **Panel de acordes e instrumentos:** los acordes y la tonalidad se reconocen en local a partir del audio (sin red), con diagramas de guitarra, ukelele y piano, transposición y cejilla.
- **Biblioteca:** canciones favoritas, listas locales, filtros y orden, y una paleta de búsqueda rápida (Ctrl+K).
- **Importación:** trae listas de Spotify y de YouTube pegando un enlace (Biblioteca, luego Importar lista). La vía de Spotify sin cuenta solo lee las primeras 100 canciones de una lista; copiar la lista completa desde Spotify lo soluciona. También puedes transferir tu perfil de YouTube Music (favoritas y listas) iniciando sesión.
- **Conexiones:** Discord Rich Presence y scrobbling a ListenBrainz y Last.fm (para Last.fm usas tu propia clave de API).
- **Estadísticas de artistas:** datos públicos en las páginas de artista (oyentes mensuales de Spotify mediante una coincidencia con MusicBrainz) y el recuento mensual de reproducciones de Flowy, que es opcional. Tus propias estadísticas de escucha se calculan en tu ordenador.
- **Modo juego:** mientras hay un juego en marcha, Flowy consume los mínimos recursos y la música sigue sonando.
- **Perfiles de rendimiento:** Ahorro de batería, Equilibrado y Fluido, y un modo ligero que desactiva los efectos visuales.
- **Aspecto:** barra de título propia, color de acento a partir de la carátula, transparencia Mica o Acrylic y renderizado por software en equipos donde OpenGL no arranca.
- **Atajos de teclado:** pulsa F1 o Ctrl+/ en la aplicación para ver la lista completa.
- **Sesión privada** y **actualizaciones automáticas** con comprobación de firma (solo en la versión instalada con el instalador).

## Descarga

Consigue la última versión en la [página de Releases de GitHub](https://github.com/alperensu/flowy/releases/latest). Hay dos archivos:

- **`Flowy_<versión>_x64-setup.exe` (recomendado):** el instalador. No pide permisos de administrador y se instala solo para tu usuario, en `%LOCALAPPDATA%\Flowy`. Añade accesos directos en el menú Inicio y en el escritorio, y se puede desinstalar desde «Aplicaciones y características».
- **`Flowy_<versión>_x64-portable.zip`:** la versión portátil. Descomprime el zip en una carpeta y ejecuta `Flowy.exe`. No se actualiza sola; cuando salga una versión nueva tendrás que descargar el zip a mano.

Se necesita Windows 10 u 11 (64 bits).

### El aviso «Windows protegió su PC»

El instalador de Flowy está firmado con la clave de actualización propia de Flowy (minisign / Ed25519), no con un certificado de firma de código de pago de Windows. La aplicación comprueba esa firma antes de instalar una actualización, pero Windows no conoce esa clave, así que SmartScreen puede mostrar un aviso la primera vez que abras el instalador. Para continuar, pulsa **Más información y luego Ejecutar de todas formas**.

Para comprobar que tu archivo es el de la página de la versión, compara su hash SHA-256 con el de las notas de la versión:

```powershell
Get-FileHash .\Flowy_<versión>_x64-setup.exe -Algorithm SHA256
```

## Privacidad

- Flowy no tiene un servidor propio para tus datos: sin cuenta, sin analítica y sin telemetría.
- Tu historial de escucha, la biblioteca y los ajustes se quedan en tu ordenador: la base de datos en `%APPDATA%\Flowy` y las cachés en `%LOCALAPPDATA%\Flowy`.
- Para buscar y reproducir, la aplicación se conecta a YouTube Music, y a LRCLIB para las letras. Esos servicios tienen sus propias condiciones de privacidad. Las páginas de artista también pueden contactar con MusicBrainz y con las páginas públicas de Spotify para mostrar estadísticas.
- Flowy fija el país y el idioma de las peticiones a YouTube Music según la región de Windows. Si no se puede leer la región, usa Turquía por defecto.
- Se conecta a GitHub (api.github.com y los archivos de las versiones) para buscar versiones nuevas. Las actualizaciones automáticas se pueden desactivar en Ajustes > Actualizaciones. El enlace de Spotify o YouTube que das a la importación de listas se envía a ese servicio.
- **Contador de reproducciones opcional:** Flowy puede contar las escuchas por artista. Está desactivado por defecto y se te pregunta una sola vez. Si aceptas, a un pequeño Cloudflare Worker (código en [`services/sayac`](../../services/sayac)) solo se envía el identificador de canal de YouTube del artista y, de forma opcional, el identificador de vídeo de YouTube de la canción. No se guarda la dirección IP, el agente de usuario ni ninguna cuenta. En una sesión privada no se envía nada. Puedes desactivarlo cuando quieras en Ajustes.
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
