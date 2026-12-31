# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · [Deutsch](README.de.md) · **Português (BR)** · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

O Flowy é um player de música sem anúncios, leve e de código aberto para Windows e Android, escrito em Rust e Slint. Ele usa o YouTube Music como fonte de músicas e você não precisa criar conta. Ao parear o celular com o computador, os dois compartilham uma única biblioteca pela sua rede doméstica, sem servidor na nuvem.

> A interface está disponível em turco, inglês, espanhol, alemão, português (Brasil), francês, russo e japonês; ela segue o idioma do sistema e, sem correspondência, usa inglês. Traduções são bem-vindas; veja [Como contribuir](#como-contribuir).

## Recursos

- **Busca e navegação:** músicas e vídeos do YouTube Music, além de páginas de artistas, álbuns e playlists. A página do artista mostra o último lançamento e a discografia completa, com busca, filtros e ordenação. Os resultados são ordenados pelo que você ouve, e as músicas da sua biblioteca aparecem na hora, mesmo sem conexão. Isso acontece no seu dispositivo e pode ser desativado nas configurações.
- **Início personalizado:** a página inicial pode acompanhar o seu histórico de reprodução. O histórico nunca sai do seu computador. Se preferir, você pode trocar por listas genéricas ou ocultar os artistas que não quer ver.
- **Reprodução:** tela de reprodução atual, letras do LRCLIB com leitura em letras latinas para japonês, coreano e chinês, fila que você pode reordenar, transição entre músicas (crossfade), normalização de volume, pular silêncio, efeitos sonoros (como lo-fi, eco e reverberação), velocidade e tom salvos por música e timer para dormir.
- **Equalizador de 10 bandas** com predefinições e pré-amplificador.
- **Aleatório inteligente:** mistura músicas recomendadas na fila; o aleatório comum também empurra para o fim o que tocou há pouco e artistas repetidos em sequência.
- **Downloads e modo offline:** baixe músicas de propósito, escolha a qualidade e ouça sem conexão.
- **Painel de acordes e instrumentos:** os acordes e o tom são reconhecidos localmente a partir do áudio (sem rede), com diagramas de violão, ukulele e piano, transposição e capotraste.
- **Biblioteca:** músicas curtidas, playlists locais, filtro e ordenação, e uma paleta de busca rápida (Ctrl+K).
- **Sua própria música:** adicione pastas nas configurações (Biblioteca, Arquivos locais) e o Flowy toca MP3, FLAC, M4A, OGG Vorbis, Opus e WAV com tags e capas, misturados às músicas do YouTube Music. Os arquivos só são lidos, nunca copiados nem enviados.
- **Idiomas da interface:** turco, inglês, espanhol, alemão, português (Brasil), francês, russo e japonês, escolhidos pelo sistema ou nas configurações.
- **Retrospectiva do ano e arquivos:** a página de estatísticas toca uma retrospectiva do ano ("Yılın özeti") no computador e no celular; o ano, o mês, a semana, as músicas mais ouvidas ou uma única música podem virar um cartão para salvar, copiar no computador ou compartilhar no celular. As configurações são exportadas e importadas como arquivo JSON, e as playlists são exportadas como M3U8 ou JSON.
- **Celular e computador:** pareamento por QR code, uma biblioteca compartilhada, controle remoto, transferência da reprodução e downloads automáticos pela sua rede doméstica (veja abaixo).
- **Importação:** traga playlists do Spotify e do YouTube colando um link (Biblioteca, depois Importar lista). O caminho do Spotify sem conta lê no máximo as 100 primeiras músicas de uma lista; copiar a lista inteira pelo Spotify resolve isso. Você também pode transferir seu perfil do YouTube Music (curtidas e playlists) fazendo login.
- **Conexões:** Discord Rich Presence e scrobble para ListenBrainz e Last.fm (no Last.fm você usa a sua própria chave de API).
- **Estatísticas de artistas:** dados públicos nas páginas de artista (ouvintes mensais do Spotify por meio de uma correspondência com o MusicBrainz) e a contagem mensal de reproduções do Flowy, que é opcional. Suas próprias estatísticas de audição são calculadas no seu computador.
- **Modo jogo:** enquanto um jogo está aberto, o Flowy usa o mínimo de recursos e a música continua tocando.
- **Perfis de desempenho:** Economia de bateria, Equilibrado e Fluido, além de um modo leve que desativa os efeitos visuais.
- **Temas:** Klasik, Plakçı (uma loja de discos com toca-discos) e Sinema (a capa ocupa a janela inteira, com a letra por cima), no computador e no celular.
- **Visual:** barra de título própria, cor de destaque tirada da capa, transparência Mica ou Acrylic e renderização por software em computadores em que o OpenGL não inicia.
- **Miniplayer (Windows):** uma janela pequena que fica sempre visível, em três tamanhos, com as cores da capa, a linha atual da letra e controles de curtir, volume e posição. Também funciona no modo jogo.
- **Cartões de letra:** escolha até cinco linhas e transforme-as em uma imagem com a capa, as cores dela e a forma de onda da música. Escolha o visual e o formato (publicação ou story) e salve ou copie no computador, ou salve ou compartilhe no celular.
- **Atalhos de teclado:** no aplicativo, F1 ou Ctrl+/ abre a lista completa.
- **Sessão privada** e **atualização automática** com verificação de assinatura (apenas na versão instalada pelo instalador).

## Celular e computador

O Flowy para Android é o mesmo player no celular. O computador é o lar da sua biblioteca; um celular pareado guarda uma cópia completa e a edita diretamente. Nada passa por um servidor do Flowy.

- **Pareamento por QR code:** no computador, abra Configurações > Dispositivos, ative o compartilhamento e escolha "Adicionar dispositivo". O QR code e o texto de pareamento expiram em 2 minutos. Leia o código com o celular (a permissão da câmera só é pedida quando o leitor abre) e aprove o pedido no computador. Nada é compartilhado sem a sua aprovação.
- **Uma biblioteca compartilhada:** as mudanças no computador (curtidas, playlists, pastas compartilhadas) chegam ao celular em poucos segundos. No celular você pode criar, renomear, apagar e ordenar playlists e adicionar ou remover músicas; alterações feitas quando o computador está fora de alcance esperam numa fila e são enviadas em ordem. Cada dispositivo pode ou não ter permissão para editar e para controlar a reprodução.
- **Controle remoto e transferência:** o celular pode tocar, pausar, pular e ajustar o volume no computador. "Continuar neste dispositivo" passa a fila e a posição para um dispositivo pareado, nos dois sentidos.
- **Feito para o celular:** menus em painéis inferiores, deslizar para trocar de música, controles na tela de bloqueio e nas notificações, widget na tela inicial, timer de sono, cartões de letra e Android Auto (abra o Flowy uma vez no celular antes).

**Limites conhecidos:** o compartilhamento só funciona na mesma rede local. As curtidas feitas no celular antes do pareamento ou antes da versão 0.5.6 precisam ser transferidas uma vez. O app Android é instalado pelo GitHub, não pelo Google Play. Os recursos foram testados com testes automáticos e no emulador Android, ainda não em muitos celulares reais, e o Android Auto não foi testado em um carro de verdade.

## Download

Baixe a versão mais recente na [página de Releases do GitHub](https://github.com/alperensu/flowy/releases/latest). Os arquivos para Windows e Android ficam na mesma página da versão. Para Windows, escolha um destes dois arquivos:

- **`Flowy_<versão>_x64-setup.exe` (recomendado):** o instalador. Não pede permissão de administrador e instala só para o seu usuário, em `%LOCALAPPDATA%\Flowy`. Cria atalhos no menu Iniciar e na área de trabalho e pode ser desinstalado em "Aplicativos e recursos".
- **`Flowy_<versão>_x64-portable.zip`:** a versão portátil. Extraia o zip em uma pasta e execute `Flowy.exe`. Ela não se atualiza sozinha; quando sair uma versão nova, baixe o zip novamente.

É necessário Windows 10 ou 11 (64 bits).

### O aviso "O Windows protegeu o computador"

O instalador do Flowy é assinado com a chave de atualização do próprio Flowy (minisign / Ed25519), e não com um certificado pago de assinatura de código do Windows. O aplicativo confere essa assinatura antes de instalar uma atualização, mas o Windows não conhece essa chave, então o SmartScreen pode exibir um aviso na primeira vez que você abrir o instalador. Para continuar, clique em **Mais informações e depois em Executar assim mesmo**.

Para conferir se o seu arquivo é o mesmo da página da versão, compare o hash SHA-256 com o das notas da versão:

```powershell
Get-FileHash .\Flowy_<versão>_x64-setup.exe -Algorithm SHA256
```

### Android

O app Android não está no Google Play. Baixe o APK assinado na mesma página do GitHub que os arquivos para Windows. Para quase todos os celulares serve o `arm64-v8a`; o `x86_64` é para emuladores e dispositivos x86. É necessário Android 8.0 ou mais novo, e o Android vai pedir que você permita instalar apps a partir do navegador ou do gerenciador de arquivos usado. Os hashes SHA-256 estão no arquivo `SHA256SUMS.txt` nessa mesma página.

## Privacidade

- O Flowy não tem servidor próprio para os seus dados: sem conta, sem análise de uso, sem telemetria.
- O histórico de reprodução, a biblioteca e as configurações ficam só no seu computador: o banco de dados em `%APPDATA%\Flowy` e os caches em `%LOCALAPPDATA%\Flowy`.
- O compartilhamento com o celular fica desligado até você ativá-lo e aprovar um dispositivo. Ele funciona só na rede local; nenhum dado da biblioteca vai para um servidor do Flowy. As conexões são criptografadas com um certificado fixado e só aceitam endereços de rede privada.
- Opcional: se você ativar o SponsorBlock, um resumo curto do identificador da música atual é enviado ao SponsorBlock. Se você conectar o Discord e permitir ouvir junto, a música e a posição passam pelo mesmo Worker do contador de reproduções.
- Para buscar e tocar músicas, o aplicativo se conecta ao YouTube Music e, para as letras, ao LRCLIB. Esses serviços têm suas próprias condições de privacidade. As páginas de artista também podem consultar o MusicBrainz e as páginas públicas do Spotify para mostrar estatísticas.
- **Entrar no YouTube é opcional.** "Entrar com o YouTube Music" abre a página do próprio Google em uma janela separada (Microsoft Edge WebView2) que só abre, por https, páginas de login do Google e do YouTube. O Flowy não vê sua senha nem lê a página. Ele guarda apenas os cookies da sua sessão do YouTube, no armazenamento de credenciais do Windows, e os apaga quando você sai; o perfil temporário do navegador é apagado quando a janela fecha. As sessões vinculadas ao dispositivo do Chromium ficam desativadas nessa janela, porque a chave se perderia com o perfil temporário. O login com código continua disponível.
- O Flowy define o país e o idioma das requisições ao YouTube Music pela região do Windows. Se a região não puder ser lida, usa a Turquia como padrão.
- Ele se conecta ao GitHub (api.github.com e os arquivos das versões) para verificar novas versões. A atualização automática pode ser desligada em Configurações > Atualizações. O link do Spotify ou do YouTube que você informa na importação de playlists é enviado a esse serviço.
- **Contador de reproduções opcional:** o Flowy pode contar as reproduções por artista. Vem desligado e a pergunta aparece uma única vez. Se você aceitar, só o identificador do canal do artista no YouTube e, opcionalmente, o identificador do vídeo da música são enviados a um pequeno Cloudflare Worker (código em [`services/sayac`](../../services/sayac)). User agent e conta não são armazenados. Seu endereço IP é usado para limitar a frequência de pedidos e não é gravado no banco de dados do contador. Na sessão privada nada é enviado. Você pode desligar quando quiser em Configurações.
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
