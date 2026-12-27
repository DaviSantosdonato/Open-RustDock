# Reescrita: o que falta

Pronto e testado no Linux: contêineres, redes, volumes, isolamento, terminal, supervisor, imagens, camadas, registro e o construtor de imagens.

Falta, nesta ordem:

1. Comandos do terminal (`rd-cli/src/commands.rs` e vizinhos).
2. Recompilar o motor que vai dentro do aplicativo e repetir tudo pela tela.

Testes: `cargo test` no Windows e, no Linux, os arquivos de `testes/`: `ciclo.sh` compila, `unidade.sh` roda os testes de código e os outros usam contêineres de verdade. `imagens-registro.sh` vem antes de `construtor.sh`. Rode um de cada vez: eles usam as mesmas pastas.

Os arquivos JSON gravados e a versão 1 da conversa com o aplicativo não podem mudar.
