# Reescrita: o que falta

Pronto e testado: contêineres, redes, volumes, isolamento, terminal, supervisor e a parte de imagens do motor.

Falta, nesta ordem:

1. `rd-core`: registro, camadas e armazenamento, com o download mostrado em bytes e a limpeza sem apagar o que está sendo baixado.
2. Construtor de imagens (`rd-engine/src/build`).
3. Comandos do terminal (`rd-cli/src/commands.rs`).
4. Recompilar o motor que vai dentro do aplicativo e repetir tudo pela tela.

Testes: `cargo test` no Linux e no Windows, e no Linux `testes/motor-teste.sh`, `testes/motor-dificil.sh`, `testes/seg.sh` e `testes/seg2.sh`.

Os arquivos JSON gravados e a versão 1 da conversa com o aplicativo não podem mudar.
