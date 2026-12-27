# Reescrita do motor: onde parou

Esta ramificação ainda NÃO compila. A última versão que funciona é `reparos-e-tela-nova` (b179422).

Já escrito, sem compilar: `runtime.rs`, `runtime/` inteiro, `netlink.rs`, `nft.rs`.

Falta, nesta ordem:

1. `rd-core`: `Error::Program { code, reason }` (código de saída como no shell).
2. `container.rs` novo: pasta `upper`/`work`/`rootfs` quando `overlay_works`, senão cópia; `own_container` (trava `supervisor.lock`, que também diz se está vivo), `prepare_start`, `update_record` com trava, `delete_container`, `should_restart`, `Status::Restarting`, `unless-stopped`; parar espera a trava soltar; logs seguem o arquivo mesmo quando ele recomeça; volume vazio recebe os arquivos da imagem.
3. `network.rs`: `range()` com `base`, `prefix` e `gateway()`, `bridge_name()`, `cable_name()`; não escolher sub-rede que já exista no computador nem fora das faixas privadas.
4. `engine.rs`: imagens separadas; a limpeza guarda o rootfs de imagens usadas por contêineres; tamanho do contêiner é o do `upper`.
5. `build.rs::run_build_command` com o `StepSpec` novo; comandos internos `__init` e `__exec` sem argumento, sem `__step`; `-p` com `/udp`.
6. Avisos de `init.rs`: `setsid` quando não há terminal e repassar todos os sinais.
7. `rd-core` (registro, camadas, armazenamento): download mostrado em bytes; limpeza não pode apagar o que está sendo baixado.
8. Construtor de imagens e comandos do terminal.
9. Testes: `cargo test` no Linux e no Windows, `testes/motor-teste.sh`, `testes/seg.sh`, `testes/seg2.sh`, e contêiner vivo depois de fechar o aplicativo.

Os arquivos JSON gravados e a versão 1 da conversa com o aplicativo não podem mudar.
