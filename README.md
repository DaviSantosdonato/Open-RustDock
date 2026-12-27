<p align="center"><img src="docs/banner.png" alt="Open RustDock" width="100%"></p>

<div align="center">

# Open-RustDock

</div>

Motor de contêineres Linux escrito em Rust, com linha de comando e aplicativo desktop nativo. O aplicativo usa o motor do RustDock e não precisa de navegador.

## O que está disponível

- Contêineres — criar, iniciar, parar, reiniciar, remover, consultar detalhes e ver logs.
- Imagens OCI/Docker — baixar, listar, remover, construir com Dockerfile e enviar ao registro pela CLI.
- Volumes e redes — listar, criar e remover.
- Armazenamento local e comandos de diagnóstico pela CLI.

O motor executa contêineres no Linux. No Windows, o aplicativo desktop pode conectar-se a um motor instalado no WSL 2. A CLI nativa do Windows também permite trabalhar com imagens e registros, mas não executa contêineres Linux diretamente.

## Compilar

Instale a versão estável atual do Rust com Cargo. Na raiz do projeto, execute

```sh
cargo build --locked -p rd-cli -p rd-desktop
```

Os executáveis ficam em `target/debug`. Para compilar em modo otimizado, acrescente `--release`.

## Usar no Linux

Compile os dois programas e abra `target/debug/rustdock-desktop`. O aplicativo procura `rustdock` na mesma pasta. Se estiver em outro lugar, configure o caminho em **Conexão**.

```sh
./target/debug/rustdock-desktop
./target/debug/rustdock --help
./target/debug/rustdock self-test
```

O runtime usa recursos do kernel Linux. Permissões de rede, namespaces e cgroups dependem da configuração do sistema. A rede bridge e a publicação de portas exigem root.

Os contêineres acessam a internet sem `iptables` instalado (o motor fala direto com o `nf_tables` do kernel) e se encontram pelo nome quando estão na mesma rede. O root de dentro do contêiner tem poderes reduzidos e não altera ajustes do kernel do host.

O que já funciona e o que ainda falta para chegar no Docker está no [mapa do projeto](docs/MAPA.md).

## Usar no Windows com WSL 2

1. Tenha uma distribuição Linux no WSL 2, como Ubuntu, com Rust e Cargo instalados.
2. Dentro dessa distribuição, abra a pasta do projeto e compile a CLI com `cargo build --locked --release -p rd-cli`.
3. Copie `target/release/rustdock` para uma pasta de executáveis da distribuição, ou use o caminho absoluto desse arquivo na configuração do aplicativo.
4. Compile o aplicativo no Windows com `cargo build --locked --release -p rd-cli -p rd-desktop` e abra `target/release/rustdock-desktop.exe`.
5. Em **Conexão**, ative WSL, informe a distribuição se necessário e indique o caminho Linux do executável. Salve para conectar.

Sem WSL, o aplicativo pode usar a CLI do Windows para imagens e armazenamento. Para executar contêineres Linux, configure a conexão WSL.

O aplicativo e a CLI usados na conexão precisam ser da mesma versão do protocolo. A distribuição interna `docker-desktop` não deve ser usada como ambiente de desenvolvimento. O armazenamento do motor fica na distribuição escolhida, normalmente em `~/.rustdock`. É possível alterar a pasta com `RUSTDOCK_HOME` ao executar a CLI.

## Desenvolvimento

```sh
cargo test --workspace --locked
cargo check --workspace --locked
```

Os crates `rd-core`, `rd-engine`, `rd-cli` e `rd-desktop` contêm respectivamente o armazenamento e os registros, o motor, a CLI e a janela nativa. O desktop conversa com a CLI por um protocolo JSON local via entrada e saída padrão, sem servidor HTTP.

Testes de execução real de contêineres exigem Linux com os recursos e permissões necessários. Testes unitários no Windows cobrem as partes portáveis.

## Telas

O aplicativo desktop é nativo (sem servidor HTTP) e usa a identidade visual do Open World: fundo creme, tons escuros `#1b1f27` e destaque ciano `#00e5ff`.

| Tela | O que faz |
| --- | --- |
| Visão geral | Contadores de contêineres, imagens, volumes e disco; estado do motor e armazenamento. |
| Contêineres | Iniciar, parar, reiniciar, remover, ver logs e detalhes de cada contêiner. |
| Imagens | Baixar (`pull`), listar, remover imagens locais. |
| Volumes | Criar e remover volumes persistentes. |
| Redes | Criar e remover redes personalizadas. |

*Prints serão adicionados em `docs/img/` após os primeiros testes de execução real.*

## Baixar

Releases são publicadas no GitHub em [`OpenWorld-lab/Open-RustDock/releases`](https://github.com/OpenWorld-lab/Open-RustDock/releases). Cada release anexa:

- `rustdock.exe` / `rustdock-linux-x86_64` — CLI
- `rustdock-desktop.exe` / `rustdock-desktop-linux-x86_64` — aplicativo desktop
- `build.json` — SHA-256 de cada binário para conferência antes de instalar

## Qualidade e licença

Este projeto segue o [padrão de qualidade do Open World](QUALITY.md) (portão automático no GitHub, testes reais, honestidade, privacidade) e é distribuído sob licenças duplas [MIT](LICENSE-MIT) e [Apache-2.0](LICENSE-APACHE).
