# Padrão de qualidade do Open-RustDock

O nível é o máximo, sem exceção. Cada push no `main` vira atualização no PC de todo mundo em poucas horas, então nada sai sem passar por tudo abaixo. Se uma etapa não passar, não publica: conserta primeiro.

## 1. Portão automático (o GitHub trava sozinho)

O workflow [`release.yml`](.github/workflows/release.yml) roda estas etapas antes de publicar. Se qualquer uma falhar, **a versão não é publicada** e quem já tem o app continua na versão anterior, que funciona.

| Etapa | O que garante |
| --- | --- |
| Compila com `--locked` | o código compila do zero, com as mesmas dependências testadas |
| `cargo test --workspace` | os testes passam (Windows e Linux) |
| `rustdock --self-test` | o armazenamento abre, lê o estado e fecha sem travar |
| Conferência do pacote | o `.exe` / binário publicado e o `build.json` têm o mesmo SHA-256 |

O workflow [`quality.yml`](.github/workflows/quality.yml) roda o mesmo portão em pull requests, para ninguém de fora mandar algo quebrado.

## 2. Antes de cada push (você confere)

### Funciona de verdade, não só no código

- [ ] Testei a função contra o mundo real: o Windows de verdade, o Linux de verdade, o contêiner de verdade. Exemplo: `run`, `logs`, `exec`, `-p`, `-v`, `--network bridge` foram testados em contêiner privilegiado.
- [ ] Testei os casos ruins: sem internet, registro recusando, arquivo em uso, sem administrador, WSL ausente. O app explica o que aconteceu em vez de travar ou mostrar número errado.
- [ ] `rustdock self-test` roda sem erro e confere gravação/leitura no armazenamento.
- [ ] Nada finge funcionar: se o runtime Linux não está disponível, diz com clareza (WSL2 ou uma máquina Linux).
- [ ] A atualização automática confere o SHA-256 contra o `build.json` antes de instalar.

### Bonito em qualquer tamanho

- [ ] A logo segue a identidade visual do Open World (`brand/BRAND.md`): fundo creme `#f9f8f4`, símbolo escuro `#1b1f27`, detalhe ciano `#00e5ff`, sem carinha, símbolo de ferramenta.
- [ ] A tipografia do app desktop e dos prints é Segoe UI.
- [ ] Ficou igual ou mais bonito que a versão anterior, nunca pior.

### Privacidade e respeito ao PC de quem usa

- [ ] Prints públicos (README, site) sem dados reais: IP, rede, provedor, cidade, nome de usuário, nada pessoal.
- [ ] O app não manda nenhum dado pessoal para fora. A atualização consulta apenas o release do GitHub e baixa o binário daí, conferindo o SHA-256 do `build.json`.
- [ ] Os testes não deixam rastro no PC: processos fechados, arquivos temporários apagados.
- [ ] Nada mexe no sistema da pessoa sem ela pedir ou confirmar.

### Publicação

- [ ] O README está atualizado com o que mudou (texto e prints).
- [ ] O título do commit explica a mudança em português claro.
- [ ] Se a mudança merece número novo, subiu a `version` no `Cargo.toml`.
- [ ] Depois que o GitHub publicou: baixei o binário da página de release e confiri que o SHA-256 bate com o `build.json`.

## 3. Estrutura do projeto

Todo release do Open-RustDock traz:

- `crates/rd-core` — armazenamento, camadas, digests, referência de imagem, registro
- `crates/rd-engine` — motor de contêineres (Linux), build Dockerfile, rede, volumes
- `crates/rd-cli` — linha de comando `rustdock` e protocolo local para o desktop
- `crates/rd-desktop` — aplicativo desktop nativo (egui), sem servidor HTTP
- `brand/` — identidade visual própria (logo, wordmark, ícone)
- `.github/workflows/quality.yml` e `release.yml` — portão automático
- `QUALITY.md`, `LICENSE-MIT`, `LICENSE-APACHE` — qualidade e licenças duplas
- `build.json` — SHA-256 de cada binário publicado para atualização segura
