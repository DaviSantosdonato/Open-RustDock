# Reescrita: o que falta

Motor, imagens, construtor e comandos do terminal estão reescritos e testados.

Falta recompilar o motor que vai dentro do aplicativo e repetir tudo pela tela.

Testes: `cargo test` no Windows e, no Linux, os arquivos de `testes/`: `ciclo.sh` compila, `unidade.sh` roda os testes de código e os outros usam contêineres de verdade. `imagens-registro.sh` vem antes de `construtor.sh`. Rode um de cada vez: eles usam as mesmas pastas.

Os arquivos JSON gravados e a versão 1 da conversa com o aplicativo não podem mudar.
