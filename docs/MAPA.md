# Mapa do Open RustDock

O alvo: tudo o que se faz com o Docker, com motor, terminal e aplicativo próprios em Rust, até a operação em larga escala. Cada etapa só conta como pronta quando passa em contêiner de verdade, não só nos testes de código.

## Pronto e testado em contêiner de verdade

- Rodar, parar, religar, reiniciar, remover, ver registros e executar comandos.
- Baixar imagens e enviar a um registro.
- Construir com Dockerfile: várias etapas, cache, textos dentro do próprio arquivo, `RUN --mount` com cache, `ONBUILD`, `ADD` de `.tar` e de endereço da internet.
- Volumes, portas publicadas (TCP e UDP), limites de memória, CPU e processos.
- Internet sem `iptables` instalado, redes próprias e contêineres que se acham pelo nome.
- Isolamento: processos, poderes de root reduzidos, filtro de chamadas do sistema (seccomp), dispositivos liberados um a um, ajustes do kernel somente leitura.

## Etapa 1: usável por qualquer pessoa

- [x] No Windows, o aplicativo liga o motor sozinho (WSL 2), sem compilar nada.
- [x] Tela no jeito do Docker Desktop, com as cores e os botões do Open Build: tabelas, busca em tudo, uso de CPU e memória, ações em vários de uma vez.
- [x] Instala no menu Iniciar e se atualiza pelo GitLab e pelo GitHub.

## Etapa 2: igual ao Docker no dia a dia

- [x] Compose: `up`, `down`, `ps`, `logs`, `build` e outros, com o mesmo `docker-compose.yml`, no terminal e no aplicativo.
- [x] Compose: `network_mode: service:`, `cap_add`, `devices`, `dns`, `ulimits`, `privileged` e outros campos de ajuste fino.
- [x] Compose: `include`, `watch`, `secrets` e `configs` escritos no projeto, `post_start`, `pre_stop`, `logging` e os outros comandos do dia a dia.
- [ ] Compose: `gpus`, `domainname`, `blkio_config` e os campos mais raros, que hoje geram aviso.
- [x] Comandos `stats`, `top`, `pause`, `unpause`, `rename`, `cp`, `diff`, `commit`, `save`, `load`, `export`, `import`, `port`, `attach`, `events`, `network connect` e `disconnect`, `container` e `image prune`.
- [x] Teste de saúde (`HEALTHCHECK`), da imagem ou do Compose.
- [x] Dispositivos (`--device`).
- [x] IP fixo, redes internas, IPv6, separação entre as redes e rede isolada até do computador.
- [ ] GPU.
- [x] Contêineres com reinício automático voltam quando o computador liga (no Linux, com `rustdock service install`; no Windows, pelos Ajustes).
- [x] Camadas com overlayfs: o contêiner guarda só o que mudou, sem copiar a imagem.
- [x] Filtro de chamadas do sistema (seccomp) e opções `--cap-add`, `--cap-drop`, `--privileged` e `--read-only`.

## Etapa 3: conversa com o mundo Docker

- [x] API compatível com a do Docker, testada com o `docker` e o `docker compose` oficiais, no Linux e no Windows.
- [x] BuildKit pela API, para o `docker build` novo e o `buildx`.
- [x] API testada com o programa que o VS Code usa para abrir projetos em contêiner (Dev Containers).
- [x] `/var/run/docker.sock` dentro de um contêiner fala com o nosso motor, para programas que criam e limpam outros contêineres. Testado com os mesmos pedidos que o Testcontainers faz.
- [ ] API testada com as bibliotecas do Testcontainers e com ferramentas de CI.
- [x] Segredos e SSH no build, `ADD` de repositório git e de `.tar.xz`, contextos com nome, `COPY --parents` e `--exclude`, limpeza do cache de build.
- [x] Construir para várias arquiteturas de uma vez, guardar, enviar e escolher com `--platform`.
- [ ] Rodar programas de outro processador: testar com um emulador (QEMU) de verdade.
- [x] O motor continua atendendo com o aplicativo fechado, para contêineres que conversam com ele (`testes/atendente.sh`).
- [x] Comando `rustdock` no terminal do Windows, instalado pelo aplicativo.
- [x] Controlar outro computador por SSH, no terminal (contextos). Testado com um SSH imitado; falta testar entre dois computadores.
- [ ] Contextos na tela do aplicativo.

## Etapa 4: o pacote completo do Docker Desktop

- [x] Kubernetes local: ligar um cluster de um nó com um botão e ver pods, Services e cargas no aplicativo. O cluster é nosso, escrito em Rust dentro do motor, e é testado com o `kubectl` oficial.
- [x] Aplicar arquivos do Kubernetes pela tela, pelo `kubectl` e pelo `rustdock kube` (`apply`, `get`, `logs`, `delete`).
- [x] Kubernetes: Ingress (HTTP, HTTPS e WebSocket) e NetworkPolicy, testados também por quem tenta passar sem poder.
- [x] Kubernetes: tipos novos (CRD) e escala automática por CPU e memória.
- [ ] Kubernetes: webhooks de admissão e de conversão, regras CEL e teste com o Helm.
- [ ] Gerar arquivos do Kubernetes a partir de um Compose.
- [x] Página do Hub: procurar, ver versões, baixar e enviar imagens do Docker Hub.
- [x] Terminal dentro do contêiner e navegação pelos arquivos dele, no próprio aplicativo.
- [ ] Busca de falhas conhecidas nas imagens, com a lista do que vem dentro (SBOM).
- [ ] Extensões, ambientes de desenvolvimento e modelos de IA em contêiner, ligados ao Open LLMs.
- [ ] Limites de memória, CPU e disco do motor ajustáveis na tela.

## Etapa 5: Enterprise, larga escala

- [x] Kubernetes com vários servidores: cópias espalhadas, rede criptografada entre eles e programas que recomeçam em outro quando um some (`rustdock kube invite` e `join`).
- [ ] Teste do cluster com máquinas de verdade, em redes diferentes.
- [ ] Volumes com cópia em mais de um servidor.
- [ ] Os comandos do Swarm (`docker service`, `docker stack`) por cima do mesmo cluster.
- [ ] Atualização sem parar o serviço e volta automática quando dá errado.
- [ ] Continua funcionando se um servidor gerente cair (consenso Raft).
- [x] Segredos guardados com criptografia (`rustdock secret`), inclusive os do Kubernetes e as contas dos registros.
- [ ] Trocar a chave dos segredos por outra, e segredos na tela do aplicativo.
- [x] Registro de imagens próprio, neste computador (`rustdock hub`).
- [x] Registro próprio para o time, na rede, com senha por pessoa e imagens separadas por equipe (`rustdock hub on --rede`).
- [x] Imagens assinadas, e só as assinadas podendo rodar, se você quiser (`rustdock trust`).
- [x] Busca de falhas conhecidas nos pacotes do Alpine e do Debian (`rustdock flaws`).
- [ ] Busca de falhas no Ubuntu e nas bibliotecas de Node, Python e outras linguagens.
- [ ] Regras de assinatura na tela do aplicativo, e as assinaturas sem chave do Sigstore.
- [x] No Windows, outros computadores chegando ao time e ao Hub, com o aplicativo aberto.
- [x] Usuários com papéis, chave própria para cada um e histórico de quem fez o quê (`rustdock team`).
- [x] Equipes separadas: cada uma só vê e alcança o que é dela.
- [x] Login da empresa (OIDC e LDAP), com o papel e a equipe pelos grupos de lá (`rustdock team sso`).
- [x] Aguenta centenas de contêineres, programas mortos no meio, cadastro estragado e disco cheio (`testes/carga.sh` e `testes/quedas.sh`).
- [ ] Teste com queda de energia de verdade e dias seguidos de uso.
- [x] Métricas no formato do Prometheus.
- [ ] Alertas e painel web para o time.

Esta etapa precisa de testes com vários servidores e de uma revisão de segurança feita por gente de fora antes de ser oferecida a empresas.
