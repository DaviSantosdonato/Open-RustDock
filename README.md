<div align="center"><img src="docs/banner.png" alt="Open RustDock" width="100%"></div>

<div align="center"><img src="brand/logo.png" width="96" alt="Logo do Open RustDock: uma baleia carregando blocos, com um deles em ciano"></div>

<div align="center"><h1>Open RustDock</h1></div>
<div align="center"><b>Contêineres com motor próprio, em Rust.</b><br>Rode, construa e junte contêineres Linux pelo aplicativo ou pelo terminal.</div>

<div align="center">
<a href="#instalar"><img src="https://img.shields.io/badge/baixar-Windows%20e%20Linux-00b8d9" alt="Baixar para Windows e Linux"></a>
<a href="#licença"><img src="https://img.shields.io/badge/licen%C3%A7a-MIT%20ou%20Apache%202.0-blue" alt="Licença MIT ou Apache 2.0"></a>
</div>

---

<div align="center"><img src="docs/img/conteineres.png" width="820" alt="Lista de contêineres, com um projeto do Compose aberto"></div>

> **Em desenvolvimento.** Já dá para usar, e ainda faltam partes do Docker. O que está pronto e o que vem depois está no [mapa do projeto](docs/MAPA.md).

## O que já funciona

- **Aplicativo nativo:** crie, inicie, pare e remova contêineres, abra a porta no navegador e veja os registros ao vivo. Tema escuro ou claro.
- **No Windows, liga sozinho:** o motor já vem dentro do aplicativo, que cria um Linux só para ele no WSL 2.
- **Vários contêineres juntos:** abra um `compose.yaml` e o projeto inteiro sobe na ordem certa. [Como usar](#subir-vários-contêineres-juntos).
- **Imagens OCI e do Docker:** baixar, construir com Dockerfile e enviar a um registro.
- **Volumes e pastas:** os dados continuam existindo quando o contêiner é removido.
- **Redes:** portas TCP e UDP, internet sem precisar do `iptables` e contêineres que se acham pelo nome.
- **Isolamento e limites:** o root de dentro do contêiner tem poderes reduzidos, e dá para limitar memória, processador e processos.

## Subir vários contêineres juntos

No aplicativo, clique em **Abrir projeto** e escolha o arquivo. Os contêineres aparecem juntos e podem ser iniciados, parados, atualizados e removidos de uma vez.

No terminal, o `rustdock compose` lê o mesmo `compose.yaml` (ou `docker-compose.yml`) que o Docker Compose:

| Comando | O que faz |
| --- | --- |
| `rustdock compose up -d` | cria e inicia tudo; rodar de novo recria só o que mudou |
| `rustdock compose ps` | mostra o que está no ar |
| `rustdock compose logs -f` | acompanha o que eles escrevem |
| `rustdock compose down` | remove contêineres e redes; os volumes ficam |

Também há `build`, `pull`, `start`, `stop`, `restart`, `exec`, `run`, `config` e `ls`. O que o arquivo pode ter:

- `depends_on` com espera pela saúde ou pelo fim do outro serviço, `healthcheck`, `profiles`, `scale` e `restart`;
- `build`, `env_file`, `.env` com `${VARIAVEL:-padrão}`, `extends` e vários arquivos com `-f`;
- volumes, pastas, `tmpfs`, `secrets` e `configs` de arquivo, várias redes com apelidos e faixas de portas.

Campos do Docker que ainda não funcionam, como `privileged`, `cap_add`, `devices`, `dns` e `ulimits`, geram um aviso. `include` e `network_mode: service:` são recusados com o motivo.

## Telas

Os registros de um contêiner, ao vivo:

<div align="center"><img src="docs/img/registros.png" width="820" alt="Registros de um contêiner"></div>

Criar um contêiner:

<div align="center"><img src="docs/img/novo.png" width="820" alt="Janela para criar um contêiner"></div>

## Instalar

| Sistema | Arquivo |
| --- | --- |
| **Windows 10 e 11** (64 bits) | [**Baixar**](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/open-rustdock-windows-x64.exe) |
| **Linux** (64 bits) | [**Baixar**](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/open-rustdock-linux-x64.tar.gz) |

- **Windows:** baixe e abra. Se faltar o WSL 2, o aplicativo oferece a instalação. Na primeira vez ele cria o `open-rustdock`, um Linux só do motor, e não altera os seus outros Linux. Os contêineres continuam rodando quando o aplicativo é fechado. O arquivo ainda não tem assinatura digital: se o Windows avisar, clique em **Mais informações** e **Executar assim mesmo**.
- **Linux:** extraia e abra o `rustdock-desktop`. O `rustdock`, na mesma pasta, é o motor e o comando do terminal. Redes e portas publicadas precisam de root. Se o motor estiver em outro lugar, informe o caminho em **Ajustes**.

Para conferir o arquivo baixado, compare com o [SHA256SUMS.txt](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/SHA256SUMS.txt).

O aplicativo ainda não se atualiza sozinho: para trocar de versão, baixe de novo. No terminal, `rustdock update` baixa a versão nova do motor e confere o SHA-256.

No Windows, os dados ficam em `%USERPROFILE%\.rustdock\motor`. Para apagar tudo, inclusive contêineres, imagens e volumes, use `wsl --unregister open-rustdock`. Quem prefere cuidar do motor em outro Linux do WSL pode apontar para ele em **Ajustes**.

## Compilar

Precisa da versão estável atual do [Rust](https://rustup.rs).

```sh
git clone https://gitlab.com/openworld-lab-group/Open-RustDock.git
cd Open-RustDock
cargo build --locked --release -p rd-cli -p rd-desktop
```

Os programas ficam em `target/release`. No Linux, confira o motor com `./target/release/rustdock self-test`. No Windows, o `rustdock.exe` cuida de imagens e registros, mas não roda contêineres sozinho.

Para o aplicativo do Windows levar o motor dentro:

1. No Linux, compile o motor em um arquivo só: `RUSTFLAGS="-C target-feature=+crt-static" cargo build --locked --release --target x86_64-unknown-linux-gnu -p rd-cli`.
2. No Windows, aponte `RUSTDOCK_LINUX_ENGINE` para esse arquivo e rode `cargo build --locked --release -p rd-desktop`.

## Como é feito

| Parte | Cuida de |
| --- | --- |
| `rd-core` | armazenamento, camadas e registros de imagens |
| `rd-engine` | o motor: contêineres, redes, volumes e construção de imagens |
| `rd-cli` | o comando `rustdock` e o Compose |
| `rd-desktop` | o aplicativo, feito com [egui](https://github.com/emilk/egui) |

O aplicativo conversa com o motor pela entrada e saída do programa, sem servidor HTTP e sem abrir portas.

`cargo test --workspace --locked` roda os testes de código. Os testes com contêineres de verdade ficam em `testes/` e rodam como root no Linux (no Windows, no Ubuntu do WSL). `ciclo.sh` compila, `imagens-registro.sh` baixa o que os outros usam, e depois vêm `comandos.sh`, `construtor.sh`, `compose.sh`, `motor-dificil.sh`, `seg.sh` e os demais. Rode um de cada vez, porque eles usam as mesmas pastas. O `compose.sh` cria uma pasta nova em `/var/tmp/ow-dock` a cada rodada e não a apaga.

## Documentação

- [Mapa do projeto](docs/MAPA.md): o que está pronto e o que falta para chegar no Docker
- [Padrão de qualidade](QUALITY.md): o que cada versão precisa cumprir

## Licença

Código aberto, sob a licença **MIT** ou a **Apache 2.0**, à sua escolha ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)). O Open RustDock não é feito nem apoiado pela Docker, Inc.

Parte do **Open World — your universe, open source**.
