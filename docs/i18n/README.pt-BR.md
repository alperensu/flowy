# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · [Deutsch](README.de.md) · **Português (BR)** · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

O Flowy é um player de música para desktop Windows, sem anúncios, leve e de código aberto, escrito em Rust e Slint. Ele usa o YouTube Music como fonte de músicas e você não precisa criar conta.

> Por enquanto, a interface do aplicativo está apenas em turco. Traduções da interface são bem-vindas; veja [Como contribuir](#como-contribuir).

## Recursos

- **Busca e navegação:** músicas e vídeos do YouTube Music, além de páginas de artistas, álbuns e playlists.
- **Início personalizado:** a página inicial pode acompanhar o seu histórico de reprodução. O histórico nunca sai do seu computador. Se preferir, você pode trocar por listas genéricas ou ocultar os artistas que não quer ver.
- **Reprodução:** tela de reprodução atual, letras do LRCLIB, fila que você pode reordenar, transição entre músicas (crossfade), normalização de volume, pular silêncio e timer para dormir.
- **Equalizador de 10 bandas** com predefinições e pré-amplificador.
- **Aleatório inteligente:** mistura músicas recomendadas na fila; o aleatório comum também empurra para o fim o que tocou há pouco e artistas repetidos em sequência.
- **Downloads e modo offline:** baixe músicas de propósito, escolha a qualidade e ouça sem conexão.
- **Painel de acordes e instrumentos:** os acordes e o tom são reconhecidos localmente a partir do áudio (sem rede), com diagramas de violão, ukulele e piano, transposição e capotraste.
- **Biblioteca:** músicas curtidas, playlists locais, filtro e ordenação, e uma paleta de busca rápida (Ctrl+K).
- **Importação:** traga playlists do Spotify e do YouTube colando um link (Biblioteca, depois Importar lista). O caminho do Spotify sem conta lê no máximo as 100 primeiras músicas de uma lista; copiar a lista inteira pelo Spotify resolve isso. Você também pode transferir seu perfil do YouTube Music (curtidas e playlists) fazendo login.
- **Conexões:** Discord Rich Presence e scrobble para ListenBrainz e Last.fm (no Last.fm você usa a sua própria chave de API).
- **Estatísticas de artistas:** dados públicos nas páginas de artista (ouvintes mensais do Spotify por meio de uma correspondência com o MusicBrainz) e a contagem mensal de reproduções do Flowy, que é opcional. Suas próprias estatísticas de audição são calculadas no seu computador.
- **Modo jogo:** enquanto um jogo está aberto, o Flowy usa o mínimo de recursos e a música continua tocando.
- **Perfis de desempenho:** Economia de bateria, Equilibrado e Fluido, além de um modo leve que desativa os efeitos visuais.
- **Visual:** barra de título própria, cor de destaque tirada da capa, transparência Mica ou Acrylic e renderização por software em computadores em que o OpenGL não inicia.
- **Atalhos de teclado:** no aplicativo, F1 ou Ctrl+/ abre a lista completa.
- **Sessão privada** e **atualização automática** com verificação de assinatura (apenas na versão instalada pelo instalador).

## Download

Baixe a versão mais recente na [página de Releases do GitHub](https://github.com/alperensu/flowy/releases/latest). Há dois arquivos:

- **`Flowy_<versão>_x64-setup.exe` (recomendado):** o instalador. Não pede permissão de administrador e instala só para o seu usuário, em `%LOCALAPPDATA%\Flowy`. Cria atalhos no menu Iniciar e na área de trabalho e pode ser desinstalado em "Aplicativos e recursos".
- **`Flowy_<versão>_x64-portable.zip`:** a versão portátil. Extraia o zip em uma pasta e execute `Flowy.exe`. Ela não se atualiza sozinha; quando sair uma versão nova, baixe o zip novamente.

É necessário Windows 10 ou 11 (64 bits).

### O aviso "O Windows protegeu o computador"

O instalador do Flowy é assinado com a chave de atualização do próprio Flowy (minisign / Ed25519), e não com um certificado pago de assinatura de código do Windows. O aplicativo confere essa assinatura antes de instalar uma atualização, mas o Windows não conhece essa chave, então o SmartScreen pode exibir um aviso na primeira vez que você abrir o instalador. Para continuar, clique em **Mais informações e depois em Executar assim mesmo**.

Para conferir se o seu arquivo é o mesmo da página da versão, compare o hash SHA-256 com o das notas da versão:

```powershell
Get-FileHash .\Flowy_<versão>_x64-setup.exe -Algorithm SHA256
```

## Privacidade

- O Flowy não tem servidor próprio para os seus dados: sem conta, sem análise de uso, sem telemetria.
- O histórico de reprodução, a biblioteca e as configurações ficam só no seu computador: o banco de dados em `%APPDATA%\Flowy` e os caches em `%LOCALAPPDATA%\Flowy`.
- Para buscar e tocar músicas, o aplicativo se conecta ao YouTube Music e, para as letras, ao LRCLIB. Esses serviços têm suas próprias condições de privacidade. As páginas de artista também podem consultar o MusicBrainz e as páginas públicas do Spotify para mostrar estatísticas.
- O Flowy define o país e o idioma das requisições ao YouTube Music pela região do Windows. Se a região não puder ser lida, usa a Turquia como padrão.
- Ele se conecta ao GitHub (api.github.com e os arquivos das versões) para verificar novas versões. A atualização automática pode ser desligada em Configurações > Atualizações. O link do Spotify ou do YouTube que você informa na importação de playlists é enviado a esse serviço.
- **Contador de reproduções opcional:** o Flowy pode contar as reproduções por artista. Vem desligado e a pergunta aparece uma única vez. Se você aceitar, só o identificador do canal do artista no YouTube e, opcionalmente, o identificador do vídeo da música são enviados a um pequeno Cloudflare Worker (código em [`services/sayac`](../../services/sayac)). Endereço IP, user agent e conta não são armazenados. Na sessão privada nada é enviado. Você pode desligar quando quiser em Configurações.
- Discord, ListenBrainz e Last.fm só recebem dados se você os conectar. Segredos, como tokens, ficam no cofre de credenciais do Windows, não em arquivos de texto simples. A sessão privada não envia nada a eles.
- Se você enviar um feedback pelas Configurações, a nota, o texto que você escreveu e a versão do aplicativo vão para o mesmo Worker.
- Você pode apagar o histórico de reprodução em Configurações > Privacidade.
- Desinstalar o aplicativo não apaga as pastas de dados. Para remover tudo, apague as duas pastas manualmente.

## Compilar a partir do código-fonte

Você precisa do Rust (versão estável, toolchain MSVC) e do Visual Studio Build Tools (carga de trabalho C++).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Para os arquivos de versão (instalador, zip portátil, assinatura), veja [docs/release.md](../release.md) (em turco).

### Desenvolvimento

- `FLOWY_DATA_DIR=<pasta>`: guarda o banco de dados (`flowy.db`) e os caches (`images/`, `ytmusic/`) nesta pasta. Sem isso, o banco fica em `%APPDATA%\Flowy` e os caches em `%LOCALAPPDATA%\Flowy`. Use uma pasta temporária em testes manuais e demonstrações para não mexer em dados reais.
- `--demo-play "consulta"`: pesquisa e toca os primeiros resultados em volume baixo (no máximo 15%), para medições e capturas de tela. Só em builds de depuração.
- `--demo-route <página>`: abre uma página ao iniciar (`home`, `search:<consulta>`, `library`, `artist:<id>`, `album:<id>`, `playlist:<id|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<consulta>]`), para as capturas de tela de `docs/design/shots/`. Só em builds de depuração.
- `--software-fallback`: a opção com que o aplicativo se reinicia quando o OpenGL não consegue iniciar. Ele abre com renderização por software e mostra o aviso de contingência. A marca persistente `ui.gl_failed` é gravada apenas por uma falha real de inicialização do OpenGL, não por esta opção; a opção "Tentar OpenGL novamente" em Configurações > Aparência a remove.

## Como contribuir

Relatos de bugs, ideias e pull requests são bem-vindos. **Traduções também**, tanto destes README quanto da interface do aplicativo. Em [CONTRIBUTING.md](../../CONTRIBUTING.md) (em inglês) você vê como compilar, testar e enviar uma alteração. A CI executa `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` e `cargo test --workspace`.

## Licença

GPL-3.0-or-later. Veja o arquivo [LICENSE](../../LICENSE) para mais detalhes.
