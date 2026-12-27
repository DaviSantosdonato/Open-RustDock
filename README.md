<p align="center"><img src="docs/banner.png" alt="Open RustDock" width="100%"></p>

<div align="center">

# Open-RustDock

</div>

Motor de contêineres Linux escrito em Rust, com linha de comando e aplicativo desktop nativo. O aplicativo usa o motor do RustDock e não precisa de navegador.

## O que está disponível

- Contêineres — criar com porta (TCP ou UDP), variáveis, pastas, volumes e rede; iniciar, parar, reiniciar, remover, abrir no navegador e ver os registros ao vivo.
- Imagens OCI/Docker — baixar, listar, remover, construir com Dockerfile e enviar ao registro pela CLI.
- Compose — subir vários contêineres juntos com um `compose.yaml`, pelo terminal ou pelo aplicativo.
- Volumes e redes — listar, criar e remover.
- Armazenamento local e comandos de diagnóstico pela CLI.

O motor executa contêineres no Linux. No Windows, o aplicativo já traz o motor e cria sozinho um Linux mínimo para ele no WSL 2. A CLI nativa do Windows também permite trabalhar com imagens e registros, mas não executa contêineres Linux diretamente.

## Compilar

Instale a versão estável atual do Rust com Cargo. Na raiz do projeto, execute

```sh
cargo build --locked -p rd-cli -p rd-desktop
```

Os executáveis ficam em `target/debug`. Para compilar em modo otimizado, acrescente `--release`.

## Usar no Linux

Compile os dois programas e abra `target/debug/rustdock-desktop`. O aplicativo procura `rustdock` na mesma pasta. Se estiver em outro lugar, informe o caminho em **Ajustes**.

```sh
./target/debug/rustdock-desktop
./target/debug/rustdock --help
./target/debug/rustdock self-test
```

O runtime usa recursos do kernel Linux. Permissões de rede, namespaces e cgroups dependem da configuração do sistema. A rede bridge e a publicação de portas exigem root.

Os contêineres acessam a internet sem `iptables` instalado (o motor fala direto com o `nf_tables` do kernel) e se encontram pelo nome quando estão na mesma rede. O root de dentro do contêiner tem poderes reduzidos e não altera ajustes do kernel do host.

O que já funciona e o que ainda falta para chegar no Docker está no [mapa do projeto](docs/MAPA.md).

## Subir vários contêineres juntos

O `rustdock compose` lê o mesmo `compose.yaml` (ou `docker-compose.yml`) que o Docker Compose.

```sh
rustdock compose up -d      # cria e inicia tudo, na ordem certa
rustdock compose ps         # mostra o que está no ar
rustdock compose logs -f    # acompanha o que eles escrevem
rustdock compose down       # remove contêineres e redes; os volumes ficam
```

Também há `build`, `pull`, `start`, `stop`, `restart`, `exec`, `run`, `config` e `ls`. Rodar `up` de novo recria só o que mudou no arquivo. O que ele aceita:

- `depends_on` com espera pela saúde ou pelo fim do outro serviço, `healthcheck`, `profiles`, `scale` e `restart`;
- `build`, `env_file`, `.env` com `${VARIAVEL:-padrão}`, `extends` e vários arquivos com `-f`;
- volumes, pastas, `tmpfs`, `secrets` e `configs` de arquivo, várias redes com apelidos e faixas de portas.

Campos do Docker que ainda não funcionam, como `privileged`, `cap_add`, `devices`, `dns` e `ulimits`, geram um aviso. `include` e `network_mode: service:` são recusados com o motivo.

No aplicativo, clique em **Abrir projeto** e escolha o arquivo. Os contêineres do projeto aparecem juntos e podem ser iniciados, parados, atualizados e removidos de uma vez.

## Usar no Windows

Abra o aplicativo. Na primeira vez ele cria o `open-rustdock`, um Linux só do motor no WSL 2, com nada além do próprio motor. Os outros Linux da pessoa não são alterados. Se o Windows ainda não tiver o WSL 2, o aplicativo oferece a instalação.

Os contêineres continuam rodando quando o aplicativo é fechado. Os dados ficam em `%USERPROFILE%\.rustdock\motor`. Para apagar tudo, inclusive contêineres, imagens e volumes, use `wsl --unregister open-rustdock`.

Quem prefere cuidar do motor em outro Linux do WSL pode apontar para ele em **Ajustes**.

Para compilar o aplicativo com o motor dentro:

1. No Linux, compile o motor em um arquivo só: `RUSTFLAGS="-C target-feature=+crt-static" cargo build --locked --release --target x86_64-unknown-linux-gnu -p rd-cli`.
2. No Windows, aponte `RUSTDOCK_LINUX_ENGINE` para esse arquivo e rode `cargo build --locked --release -p rd-desktop`.

## Desenvolvimento

```sh
cargo test --workspace --locked
cargo check --workspace --locked
```

Os crates `rd-core`, `rd-engine`, `rd-cli` e `rd-desktop` contêm respectivamente o armazenamento e os registros, o motor, a CLI e a janela nativa. O desktop conversa com a CLI por um protocolo JSON local via entrada e saída padrão, sem servidor HTTP.

Os testes com contêineres de verdade ficam em `testes/` e rodam como root no Linux (no Windows, no Ubuntu do WSL). `ciclo.sh` compila, `imagens-registro.sh` baixa o que os outros usam, e depois vêm `comandos.sh`, `construtor.sh`, `compose.sh`, `motor-dificil.sh`, `seg.sh` e os demais. Rode um de cada vez, porque eles usam as mesmas pastas. O `compose.sh` cria uma pasta nova em `/var/tmp/ow-dock` a cada rodada e não a apaga. Testes unitários no Windows cobrem as partes portáveis.

## Telas

O aplicativo é nativo, sem servidor HTTP, e segue o visual do Open World: escuro por padrão, com tema claro em **Ajustes**.

<p align="center"><img src="docs/img/conteineres.png" alt="Lista de contêineres" width="100%"></p>

## Baixar

Releases são publicadas no GitHub em [`OpenWorld-lab/Open-RustDock/releases`](https://github.com/OpenWorld-lab/Open-RustDock/releases). Cada release anexa:

- `rustdock.exe` / `rustdock-linux-x86_64` — CLI
- `rustdock-desktop.exe` / `rustdock-desktop-linux-x86_64` — aplicativo desktop
- `build.json` — SHA-256 de cada binário para conferência antes de instalar

## Qualidade e licença

Este projeto segue o [padrão de qualidade do Open World](QUALITY.md) (portão automático no GitHub, testes reais, honestidade, privacidade) e é distribuído sob licenças duplas [MIT](LICENSE-MIT) e [Apache-2.0](LICENSE-APACHE).
