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

- **Aplicativo nativo:** crie, inicie, pare e remova contêineres, um a um ou vários de uma vez, e veja quanto cada um gasta de CPU e memória. Tema escuro ou claro.
- **Por dentro do contêiner:** registros ao vivo, terminal, arquivos que dá para abrir, mudar e copiar, e gráficos de uso, sem sair do aplicativo.
- **No Windows, liga sozinho:** o motor já vem dentro do aplicativo, que cria um Linux só para ele no WSL 2.
- **Vários contêineres juntos:** abra um `compose.yaml` e o projeto inteiro sobe na ordem certa. [Como usar](#subir-vários-contêineres-juntos).
- **Kubernetes no seu computador ou em vários servidores:** ligue um cluster com um botão e use o `kubectl` de sempre. [Como usar](#kubernetes).
- **Hub:** procure e baixe do Docker Hub sem sair do aplicativo e guarde as suas imagens em um Hub só seu, ou do seu time. [Como usar](#hub).
- **Imagens OCI e do Docker:** baixar, construir com Dockerfile e enviar a um registro.
- **Volumes e pastas:** os dados continuam existindo quando o contêiner é removido.
- **Redes:** portas TCP e UDP, internet sem precisar do `iptables` e contêineres que se acham pelo nome.
- **Isolamento e limites:** o root de dentro do contêiner tem poderes reduzidos e não alcança as partes perigosas do sistema, e dá para limitar memória, processador e processos.
- **Programas do Docker funcionam aqui:** o próprio comando `docker`, o `docker compose` e outros programas conversam com o nosso motor. [Como ligar](#usar-programas-do-docker).
- **Os comandos do Docker no terminal:** `cp`, `stats`, `attach`, `commit`, `save` e quase todos os outros, com as mesmas opções. [Quais são](#no-terminal).

## Subir vários contêineres juntos

No aplicativo, clique em **Abrir projeto** e escolha o arquivo. Os contêineres aparecem juntos e podem ser iniciados, parados, atualizados e removidos de uma vez.

No terminal, o `rustdock compose` lê o mesmo `compose.yaml` (ou `docker-compose.yml`) que o Docker Compose:

| Comando | O que faz |
| --- | --- |
| `rustdock compose up -d` | cria e inicia tudo; rodar de novo recria só o que mudou |
| `rustdock compose ps` | mostra o que está no ar |
| `rustdock compose logs -f` | acompanha o que eles escrevem |
| `rustdock compose watch` | leva para os contêineres o que você mudar no código |
| `rustdock compose down` | remove contêineres e redes; os volumes ficam |

Também há `build`, `create`, `pull`, `push`, `start`, `stop`, `restart`, `kill`, `rm`, `pause`, `unpause`, `scale`, `wait`, `exec`, `run`, `attach`, `cp`, `port`, `top`, `stats`, `images`, `volumes`, `config`, `ls` e `version`. O que o arquivo pode ter:

- `depends_on` com espera pela saúde ou pelo fim do outro serviço, `healthcheck`, `profiles`, `scale` e `restart`;
- `build`, `env_file`, `.env` com `${VARIAVEL:-padrão}`, `extends`, `include` e vários arquivos com `-f`;
- `develop: watch:` com `sync`, `restart`, `rebuild`, `sync+restart` e `sync+exec`;
- `post_start` e `pre_stop`, `links`, `volumes_from` e `logging` com `max-size` e `max-file`;
- volumes, pastas, `tmpfs`, `secrets` (de arquivo, de variável ou do `rustdock secret`) e `configs` (de arquivo, de variável ou escritos ali mesmo), várias redes com apelidos e faixas de portas;
- `privileged`, `cap_add`, `cap_drop`, `devices`, `dns`, `ulimits`, `sysctls`, `read_only`, `init` e `network_mode: service:<nome>`.

Campos que ainda não funcionam, como `gpus`, `domainname` e `blkio_config`, geram um aviso. O `include` só aceita arquivos do seu computador.

## Segredos

Senhas e chaves não precisam ficar em variáveis nem em arquivos abertos:

```sh
rustdock secret create senha-do-banco
rustdock run -d --secret senha-do-banco minha/app
```

O programa lê o valor em `/run/secrets/senha-do-banco`, um arquivo que só existe na memória do contêiner. No Compose, use `external: true` em `secrets:`.

- No disco, o valor fica fechado com AES-256. Os comandos e a API nunca o mostram, e ele não vai para imagens nem para `export`.
- Também ficam fechados os Secrets do Kubernetes, as contas dos registros e o segredo do login da empresa.
- A chave que abre tudo fica fora da pasta de dados, em `/var/lib/rustdock-chaves`. Uma cópia da pasta sozinha não abre nada, então guarde a chave à parte: `rustdock secret key` mostra onde ela está e a leva para outra pasta.
- `secret create --trocar` muda o valor, que vale quando o contêiner reiniciar.
- Quem manda no computador, como o `root`, consegue abrir. Variáveis de ambiente continuam abertas, mesmo as que um pod recebe de um Secret.

## Hub

<div align="center"><img src="docs/img/hub.png" width="820" alt="Página do Hub com as imagens oficiais mais baixadas"></div>

**No Docker Hub**, você procura imagens, vê as versões, o tamanho e em que computadores cada uma roda, lê a página dela, baixa e cria o contêiner. Cada versão mostra se você já tem ela e se saiu uma mais nova. Para isso não precisa de conta. Entrando com a sua, aparecem os seus repositórios, dá para enviar imagens e o limite de downloads é o da conta. No terminal: `rustdock search nginx` e, para ver as versões, `rustdock search --list-tags nginx`.

**O Meu Hub** é um registro que roda neste computador, sem conta, sem limite e sem internet. Ligue com um botão, na página **Hub**, ou pelo terminal:

```sh
rustdock hub on
rustdock hub push minha/app:1.0
rustdock run localhost:5000/minha/app:1.0
```

- Também há `hub ls`, `status`, `rm`, `prune` (apaga as versões antigas que ficaram sem nome) e `off`, que guarda as imagens. Se a porta 5000 estiver ocupada, use `rustdock hub on --porta 5001`.
- Ele fala a língua padrão dos registros (OCI), então `push` e `pull` comuns funcionam com o endereço `localhost:5000`.
- A imagem que o motor já tem não é copiada de novo no disco.
- No começo, só os programas deste computador chegam nele.

### Hub do time

O mesmo Hub pode atender as pessoas do [time](#time), pela rede, com criptografia e uma senha para cada uma. No aplicativo, use **Abrir para o time**, na página **Hub**, e dê as senhas na página **Time**. No terminal:

```sh
rustdock hub on --rede
rustdock team password ana
```

O segundo comando mostra a senha da Ana, uma vez só, e a linha que ela usa para entrar, no computador dela:

```sh
rustdock login 10.0.0.5:5443 -u ana --confere CÓDIGO
rustdock pull 10.0.0.5:5443/loja/web:1.0
```

| Imagem | Quem baixa | Quem envia e apaga |
| --- | --- | --- |
| `loja/web`, com o nome da equipe no começo | a equipe `loja` | os operadores da equipe `loja` |
| `base`, sem barra no nome | todos do time | os operadores que não estão em nenhuma equipe |
| qualquer uma | os administradores | os administradores |

- O código mostra que o servidor é mesmo o seu: o programa só manda a senha depois de conferir. Ele aparece também em `rustdock hub status`.
- Com o programa `docker` no Linux, ponha o `ca.pem` da pasta da pessoa em `/etc/docker/certs.d/10.0.0.5:5443/ca.crt` e use `docker login`.
- Bloquear, remover, mudar o papel ou a equipe e trocar a senha valem na hora, até para quem está no meio de um download. `rustdock team password ana --tirar` só tira a senha. Ela vale enquanto a chave da pessoa valer.
- O histórico do time mostra o que foi enviado, apagado e negado.
- `rustdock hub on --local` fecha a porta do time, e `--porta-rede` muda a 5443. No Windows, deixe o aplicativo aberto: é ele que traz os outros computadores. Se o Windows perguntar, permita o acesso em redes privadas.

### Imagens assinadas

Uma assinatura prova quem fez a imagem e que ninguém mexeu nela. Assine no seu Hub com um clique, no selo ao lado da versão, ou pelo terminal, em qualquer registro:

```sh
rustdock trust sign ghcr.io/loja/web:1.0
rustdock trust key > loja.pub
```

O segundo comando guarda a sua chave pública, que não é segredo. Em outro computador, ela diz de quem aceitar imagens:

```sh
rustdock trust require "ghcr.io/loja/*" --chave loja.pub
```

- Dali em diante, as imagens com esse começo só baixam e só viram contêiner com a assinatura certa. Isso vale também no Compose, no Kubernetes, nos builds e para os programas do Docker. Os contêineres que já existem continuam.
- `rustdock trust require "*"` vale para todas, inclusive as feitas aqui e as usadas pelo ID. `rustdock trust allow "library/*"` abre uma exceção. Para proteger de verdade, use `"*"` com exceções: a regra de um nome só vale para aquele nome.
- `rustdock trust verify IMAGEM` diz quem assinou, e `rustdock trust ls` mostra as regras.
- A chave que assina fica no cofre, junto com os [segredos](#segredos). Para assinar com outra, use `--chave arquivo.pem` (ECDSA P-256).
- A assinatura mora no registro, ao lado da imagem, no formato clássico do cosign (`sha256-....sig`), e acompanha a imagem quando você a envia para outro lugar. As assinaturas sem chave do cosign (Sigstore) não são conferidas.

### Falhas conhecidas

Veja se os pacotes de uma imagem têm falhas de segurança já publicadas. No aplicativo, use o escudo ao lado da imagem, na página **Imagens**. No terminal:

```sh
rustdock flaws update
rustdock flaws check nginx
```

- O `update` baixa as listas públicas do projeto [OSV](https://osv.dev): perto de 10 MB para o Alpine e 100 MB para o Debian. A busca acontece neste computador, e o que há nas suas imagens não sai dele. Sem internet, use `--de all.zip`.
- A resposta diz a gravidade, a nota e a versão que conserta. `--nivel alta` mostra só as graves, e `--corrigidas`, só as que já têm conserto.
- `--reprovar` termina com erro se sobrar alguma, para parar um build automático, e `--json` serve para outros programas.
- Só os pacotes de sistema do Alpine e do Debian são conferidos. Ubuntu e as bibliotecas de Node, Python e outras linguagens ainda não. Quando não dá para saber, o comando diz isso e termina com erro.
- Falhas que só têm nota no CVSS 4 aparecem como "sem nota".

## Time

<div align="center"><img src="docs/img/time.png" width="820" alt="Página do Time com quatro pessoas e o papel de cada uma"></div>

Outras pessoas e programas podem usar o seu motor pela rede, cada um com a sua chave e só com o que pode fazer. Cuide disso na página **Time** ou pelo terminal:

```sh
rustdock team on
rustdock team add ana --papel operador --equipe loja
rustdock team history
```

O `add` cria a pasta `rustdock-ana`, com a chave e um LEIA-ME. Entregue a pasta só para a Ana: ela vale como uma senha, por um ano (`--dias` muda). Com ela, o programa `docker` e as ferramentas que falam com ele usam o seu motor por uma conexão com criptografia.

| Papel | Pode |
| --- | --- |
| `leitor` | ver contêineres, imagens, registros e uso, sem os valores das variáveis, e não mudar nada |
| `operador` | criar e cuidar de contêineres, imagens, redes e volumes, sem nada que alcance o computador |
| `administrador` | tudo; é como entregar o computador inteiro |

Com `--equipe`, a pessoa só vê e usa o que é da equipe dela: contêineres, redes, volumes, imagens, uso e avisos. Para trocar, `rustdock team group ana escola`; sem o nome da equipe, ela sai da que está.

- Os contêineres de uma equipe não conversam com os de outra, a não ser pelas portas que abrirem no computador. A rede `bridge` dela vira uma só dela, a `equipe-loja`.
- As imagens que você baixa servem para todos. As que uma equipe baixa ou constrói são só dela, e duas equipes podem usar o mesmo nome. Já o nome de contêineres, redes e volumes é um só no computador.
- O administrador vê todas as equipes. Quem não está em nenhuma vê só o que não é de nenhuma, como o que você cria aqui. O que já existia não muda de dono.
- Nos builds de quem não é administrador, os passos têm uma rede separada, e nenhum download alcança os programas deste computador.
- O operador não usa pastas do computador em `-v`, `--privileged`, `--cap-add`, `--device`, a rede do computador e outras opções assim. Em contêineres que têm esses poderes, ele só vê, liga, para e reinicia.
- `team block`, `unblock`, `role`, `renew` (chave nova) e `rm` valem na hora, até para quem está com um terminal aberto.
- O histórico diz quem mudou o quê, pela rede, pelo terminal ou pelo aplicativo, e o que foi negado. Não guarda senhas, variáveis nem comandos inteiros.
- No começo, só este computador chega na porta (2376). Em um servidor Linux, `rustdock team on --rede` abre para os outros. No Windows também, com o aplicativo aberto; se o Windows perguntar, permita o acesso em redes privadas.
- Os papéis valem para quem entra com uma chave. Quem já manda no computador, como o `root`, continua podendo tudo.

### Login da empresa

Em vez de uma chave para cada pessoa, o time pode entrar com a conta que já tem no trabalho. Funciona com OpenID Connect (Keycloak, Entra ID, Okta e outros que aceitam a entrada por código) e com LDAP (OpenLDAP e Active Directory):

```sh
rustdock team sso oidc --endereco https://login.empresa.com --cliente rustdock --grupo ti=operador:infra --grupo chefia=administrador
rustdock team sso ldap --endereco ldaps://ldap.empresa.com --base dc=empresa,dc=com --conta cn=consulta,dc=empresa,dc=com --grupo ti=operador:infra
```

O `rustdock team sso status` mostra o comando para cada pessoa usar no computador dela, com o código que confere o servidor:

```sh
rustdock team login servidor.empresa.com --confere CÓDIGO
```

- Os grupos da empresa dizem o papel e a equipe, e vale o primeiro `--grupo` que servir. Quem não está em nenhum não entra.
- Cada entrada vale 12 horas (`--horas` muda) e uma nova derruba a anterior. Quem sai da empresa perde o acesso quando a chave vence; para tirar na hora, `team block`.
- No Active Directory, use `--campo sAMAccountName`. Grupos dentro de outros grupos não contam.
- A senha só vai por conexão com criptografia e não fica guardada. Quem erra muito espera cinco minutos.
- Testamos com servidores de mentira que seguem os padrões, e ainda não com cada um desses produtos.

## Kubernetes

Na página **Kubernetes** do aplicativo, clique em **Ligar o Kubernetes**. Em poucos segundos há um cluster de um nó neste computador, sem baixar nada. Ele é nosso, feito em Rust dentro do próprio motor.

<div align="center"><img src="docs/img/kubernetes.png" width="820" alt="Pods rodando na página do Kubernetes"></div>

- **Pela tela:** aplique um arquivo YAML, veja pods, cargas e Services, abra os registros e o terminal de um pod, mude o número de cópias e troque os pods sem parar o serviço.
- **Com o `kubectl`** (1.31 ou mais novo): se você ainda não tem um `~/.kube/config`, o aplicativo cria. Se já tem, ele não mexe: clique em **Usar com o kubectl** e cole o comando no terminal.
- **No terminal, sem o `kubectl`:** `rustdock kube on`, `off`, `status`, `apply -f arquivo.yaml`, `get`, `logs`, `delete` e `config`.

Funcionam Deployment, StatefulSet, DaemonSet, Job, CronJob, Service (ClusterIP, NodePort e LoadBalancer, que abrem em `localhost`), ConfigMap, Secret, volumes que guardam os dados, verificações de saúde, DNS entre os pods e permissões (RBAC). As imagens que você construiu aqui já valem no cluster.

**Sites pelo nome (Ingress).** As portas 80 e 443 só abrem quando existe um Ingress, e levam cada site ao Service certo, também com WebSocket e HTTPS. O certificado vem do Secret que você indicar; sem ele, usamos um assinado pelo próprio cluster (`kube/ca.crt`, na pasta de dados do motor). Se essas portas já têm dono, escolha outras:

```sh
rustdock kube on --porta-http 8080 --porta-https 8443
```

As anotações de outros programas de Ingress (`nginx.ingress.kubernetes.io/...`) não têm efeito, e o cluster avisa quando encontra uma.

**Quem fala com quem (NetworkPolicy).** As regras valem para entrada e saída, por pod, namespace, faixa IPv4 e porta, inclusive pelos Services, `nodePort`, `hostPort` e Ingress. Um pod novo já nasce com elas. O DNS e o Ingress daqui aparecem para as regras no namespace `kube-system`, com as etiquetas `k8s-app: kube-dns` e `app.kubernetes.io/name: ingress`. Um contêiner com `privileged` ou `NET_ADMIN` consegue mudar a própria rede: não use essas opções em quem você quer isolar.

**Escala automática (HorizontalPodAutoscaler, `autoscaling/v2`).** O número de cópias sobe e desce pelo uso de CPU e memória dos pods, com as mesmas contas e os mesmos ajustes (`behavior`) do Kubernetes. Cada contêiner precisa dizer quanto pede em `resources.requests`. Medidas de fora (`External`, `Object` e `Pods`) são recusadas.

**Tipos novos (CRD).** Programas que ensinam tipos ao cluster funcionam: os campos são conferidos e completados pela definição, com `kubectl explain`, colunas, `status`, `scale` e várias versões. Ainda não há conversão entre versões por um programa de fora, avisos de admissão (webhooks) nem regras em CEL; destas, o cluster avisa que não confere.

Desligar guarda o que você criou, e os dados dos volumes.

### Kubernetes com vários servidores

Com servidores Linux, o cluster pode ocupar mais de uma máquina. A primeira é o gerente. Nela, com o Kubernetes ligado:

```bash
rustdock kube invite
```

Aparece um comando pronto, com um código. Ele vale para um servidor só, por 24 horas. Cole no outro servidor, com o motor atendendo:

```bash
rustdock kube join 10.0.0.5:6444 CÓDIGO
```

Para conferir, no gerente: `rustdock kube get nodes`. O primeiro convite divide a rede do cluster, e por isso os pods recomeçam uma vez.

- **Onde cada programa roda.** O gerente espalha as cópias e respeita `nodeSelector`, `affinity`, `taints`, `topologySpreadConstraints` e o que cada um reserva de CPU e memória. `kubectl cordon` e `drain` funcionam.
- **Rede.** Os pods se falam de um servidor para o outro, e os Services e as portas `nodePort` atendem em todos. O caminho entre os servidores é criptografado (AES-256-GCM).
- **Se um servidor sumir**, as visitas param de ir para ele em uns 20 segundos e, depois de um minuto, os programas de Deployments e Jobs recomeçam nos outros. Os de StatefulSet esperam o servidor voltar, para não haver dois mexendo nos mesmos dados.
- **Se o gerente cair** e ele for o único, os outros servidores continuam atendendo e religam o que parar. Até ele voltar, não dá para mudar nada, e o Ingress e os pods dele ficam fora. Para não depender de um só, veja abaixo.
- **Segredos.** Cada servidor só recebe os que os pods dele usam, e guarda com criptografia.

Abra, só entre os seus servidores, a porta 6444 (TCP) no gerente e a 6445 (UDP) em todos. A API do `kubectl` continua fechada para a rede. Para tirar um servidor, use `rustdock kube leave` nele ou `rustdock kube delete node NOME` no gerente.

#### Mais de um gerente

Para o cluster continuar mesmo se um gerente cair, tenha três. No primeiro:

```bash
rustdock kube invite --gerente
```

Cole o comando que aparecer no segundo servidor e repita para o terceiro. O primeiro convite de gerente reinicia os pods do servidor onde foi feito. `rustdock kube status` mostra quem está no comando.

| Gerentes | Quantos podem cair |
| --- | --- |
| 1 | nenhum |
| 2 | nenhum: o segundo é só uma cópia |
| 3 | 1 |
| 5 | 2 |

- **A troca é sozinha.** Nos nossos testes, outro gerente assumiu em cerca de 4 segundos, sem reiniciar os programas dos servidores que continuaram de pé.
- **Nada confirmado se perde.** Uma mudança só é aceita depois de gravada na maioria dos gerentes (consenso Raft).
- **Sem a maioria, ninguém manda.** Os programas continuam rodando, mas o cluster não aceita mudanças até a maioria voltar.
- **O `kubectl` funciona em qualquer gerente**, e os sites do Ingress atendem em todos eles.
- **Um gerente guarda tudo**, com a chave do cluster e os segredos. Convide só servidores seus.

Com vários gerentes, a porta 6444 precisa estar aberta em todos eles.

O que ainda falta: os volumes ficam no servidor onde nasceram, sem cópia nos outros. Imagens feitas com `build` precisam estar em um registro para todos baixarem. Os testes usam redes separadas dentro de um computador só; ainda não testamos com máquinas de verdade.

## Usar programas do Docker

O motor fala a mesma língua do Docker (a Docker Engine API).

**No Windows**, basta o aplicativo estar aberto. Copie o endereço em **Ajustes** e ponha na variável `DOCKER_HOST`:

```powershell
$env:DOCKER_HOST = "npipe:////./pipe/rustdock"
docker ps
```

Em **Ajustes** também dá para ligar o motor junto com o Windows, sem abrir a janela.

**No Linux**, deixe o serviço ligado junto com o computador:

```sh
sudo rustdock service install
export DOCKER_HOST=unix:///run/rustdock.sock
docker ps
```

Ao ligar com o computador, o motor religa os contêineres com `--restart always`, `unless-stopped` ou `on-failure`. No Linux, tirar o serviço (`rustdock service remove`) não para os contêineres.

Só você, no Windows, ou o root, no Linux, pode usar esse endereço, e nenhuma porta é aberta na rede. O `docker build` de hoje (BuildKit), o `docker buildx build` e o `bake` também funcionam, com segredos, SSH, repositórios git, `--build-context`, `-o pasta` e várias plataformas de uma vez. Swarm e GPU ainda não.

O **VS Code** abre projetos em contêiner (extensão Dev Containers) pelo mesmo endereço: com o programa `docker` instalado e a `DOCKER_HOST` acima definida no Windows, use **Reopen in Container** como sempre. Funciona com imagem, Dockerfile e Compose. Programas que montam `/var/run/docker.sock` dentro de um contêiner também recebem o nosso motor. Enquanto um deles estiver rodando, o motor continua atendendo, mesmo com o aplicativo fechado ou trocado por uma versão nova.

## No terminal

Quem usa o Docker troca `docker` por `rustdock`. Os nomes e as opções são os mesmos:

```sh
rustdock run -d --name site -p 8080:80 nginx
rustdock ps
rustdock compose up -d
```

**No Windows**, o aplicativo instala o comando: abra o Open RustDock uma vez e depois um terminal novo. Ele funciona no PowerShell, no Prompt e no Git Bash, com o aplicativo aberto ou fechado, e aceita os caminhos do Windows, como em `-v C:\dados:/dados`. Pastas de rede (`\\servidor\pasta`) não funcionam: copie para um disco do computador.

| Para | Comandos |
| --- | --- |
| Contêineres | `run`, `create`, `start`, `stop`, `restart`, `pause`, `unpause`, `kill`, `rm`, `rename`, `update`, `wait` |
| Ver o que acontece | `ps`, `logs`, `stats`, `top`, `port`, `diff`, `events`, `inspect` |
| Entrar e copiar | `exec`, `attach`, `cp` |
| Imagens | `pull`, `push`, `search`, `build`, `images`, `tag`, `rmi`, `history`, `commit`, `save`, `load`, `export`, `import` |
| Hub próprio | `hub` (`on`, `off`, `status`, `ls`, `push`, `rm`, `prune`) |
| Time | `team` (`on`, `off`, `status`, `ls`, `add`, `role`, `group`, `renew`, `password`, `block`, `unblock`, `rm`, `sso`, `login`, `history`) |
| Falhas conhecidas | `flaws` (`check`, `update`, `ls`) |
| Assinatura | `trust` (`key`, `sign`, `verify`, `require`, `allow`, `rm`, `ls`) |
| Segredos | `secret` (`create`, `ls`, `inspect`, `rm`, `key`) |
| Redes e volumes | `network` (com `connect` e `disconnect`), `volume` |
| Outros computadores | `context` |
| Limpeza | `container prune`, `image prune`, `network prune`, `volume prune`, `builder prune`, `system prune`, `system df` |

`--filter` e `--format` funcionam nas listas, com os nomes de campo do Docker, e o `inspect` responde no mesmo formato.

No `run` e no `create` também valem as opções de segurança e de ajuste fino: `--cap-add`, `--cap-drop`, `--security-opt` (`no-new-privileges` e `seccomp`), `--privileged`, `--read-only`, `--device`, `--ulimit`, `--sysctl`, `--init`, `--pid`, `--ipc`, `--dns`, `--shm-size` e outras. `rustdock run --help` mostra todas.

O `build` aceita uma pasta, um repositório (`https://site/projeto.git#versão:pasta`) ou um `.tar` da internet, e também `--secret`, `--ssh`, `--build-context` e `-o pasta`, que entrega os arquivos em vez de uma imagem.

### Uma imagem para vários tipos de computador

```sh
rustdock build --platform linux/amd64,linux/arm64 -t minha/app:1.0 .
rustdock push minha/app:1.0
```

O nome passa a ter uma versão para cada tipo, e cada computador baixa a dele. No Compose é o `platforms:`. Copiar arquivos funciona para qualquer tipo; um `RUN` de outro processador precisa de um emulador (QEMU) instalado no Linux, e sem ele o build para e explica isso.

### Controlar outro computador

O outro precisa ser Linux, com o Open RustDock instalado e acesso por SSH. A partir daqui:

```sh
rustdock context create servidor ssh://voce@192.168.0.10
rustdock context use servidor
rustdock ps
```

Daí em diante os comandos valem lá, inclusive `run`, `build`, `cp` e `compose`: os arquivos do projeto vão junto. Para voltar, `rustdock context use default`. Para um comando só, `rustdock -c servidor ps`. Também há `context ls`, `show`, `inspect`, `update` e `rm`.

- Nenhuma porta nova é aberta e nenhuma senha é guardada: quem entra é o `ssh` do seu sistema. Com uma chave SSH ele não pergunta a senha a cada comando. O usuário de lá precisa poder usar o motor (em geral, `root`).
- As pastas de `-v` são do outro computador. No Compose, a pasta do projeto é copiada para lá e só vai de novo o que você mudar aqui; o que os contêineres gravarem fica lá.
- A tela do aplicativo mostra só este computador, e o `compose watch` não funciona à distância.

As redes criadas por você aceitam faixa e gateway escolhidos, IPv6 (`--ipv6`) e podem ser fechadas, sem saída para a internet (`--internal`). Um contêiner pode ter IP fixo (`--ip`, `--ip6`), e uma rede não alcança a outra. Em uma rede selada, os contêineres só se veem entre si, sem alcançar nem o próprio computador, como o gateway isolado do Docker 28:

```sh
rustdock network create --internal -o gateway_mode_ipv4=isolated selada
```

### Muita carga, quedas e medidas

Medido com a 0.3.0 em um PC comum, com o motor no Linux do WSL e o contêiner `alpine`: 400 contêineres ligados em 12 segundos, uns 5 MB de memória cada, `ps` em 13 ms e 13 MB no atendente.

- **Se o atendente cair**, os contêineres seguem no ar, e o próximo atendente acha todos.
- **Se faltar luz** enquanto uma imagem é aberta, ela não fica valendo pela metade.
- **Se o disco encher**, ainda dá para parar e apagar.
- **Se o cadastro de um contêiner estragar**, os outros continuam, o `ps` avisa e o `rm -f` remove.

Para acompanhar de fora, o motor mostra as medidas no formato do Prometheus, com os nomes do cAdvisor:

```sh
rustdock serve --metrics 127.0.0.1:9323
```

No serviço do Linux, use a variável `RUSTDOCK_METRICS`. O endereço só mostra as medidas, não manda no motor, e não pede senha: deixe a porta aberta só para quem mede.

## Telas

Os registros de um contêiner, ao vivo:

<div align="center"><img src="docs/img/registros.png" width="820" alt="Registros de um contêiner"></div>

O terminal dentro dele:

<div align="center"><img src="docs/img/terminal.png" width="820" alt="Terminal de um contêiner aberto no aplicativo"></div>

Quanto ele gasta:

<div align="center"><img src="docs/img/uso.png" width="820" alt="Gráficos de CPU, memória, rede e disco de um contêiner"></div>

Criar um contêiner:

<div align="center"><img src="docs/img/novo.png" width="820" alt="Janela para criar um contêiner"></div>

## Instalar

| Sistema | Arquivo |
| --- | --- |
| **Windows 10 e 11** (64 bits) | [**Baixar**](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/open-rustdock-windows-x64.exe) |
| **Linux** (64 bits) | [**Baixar**](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/open-rustdock-linux-x64.tar.gz) |

- **Windows:** baixe e abra. Ele se instala sozinho, sem pedir administrador, e aparece no menu Iniciar. Se faltar o WSL 2, o aplicativo oferece a instalação. Na primeira vez ele cria o `open-rustdock`, um Linux só do motor, e não altera os seus outros Linux. Os contêineres continuam rodando quando o aplicativo é fechado. O arquivo ainda não tem assinatura digital: se o Windows avisar, clique em **Mais informações** e **Executar assim mesmo**.
- **Linux:** extraia e abra o `rustdock-desktop`. Ele se copia para `~/.local/share/open-rustdock` e entra no menu de aplicativos. O `rustdock`, na mesma pasta, é o motor e o comando do terminal. Redes e portas publicadas precisam de root. Se o motor estiver em outro lugar, informe o caminho em **Ajustes**.

Para conferir o arquivo baixado, compare com o [SHA256SUMS.txt](https://gitlab.com/openworld-lab-group/Open-RustDock/-/releases/permalink/latest/downloads/SHA256SUMS.txt).

O aplicativo procura versões novas ao abrir e a cada hora, no GitLab e no GitHub (a partir da 0.4.1, também [nesta conta](https://github.com/DaviSantosdonato/Open-RustDock/releases)), fica com a mais nova, confere o SHA-256 e se atualiza sozinho: a versão nova abre da próxima vez. Para usar sem instalar, abra com `--portatil`. O comando `rustdock` do Windows é trocado junto. No Linux, `rustdock update` baixa a versão nova do motor e confere o SHA-256.

No Windows, os dados ficam em `%USERPROFILE%\.rustdock\motor`. Para desinstalar, use **Aplicativos instalados** do Windows, que pergunta se você quer guardar os dados. Para apagar tudo à mão, inclusive contêineres, imagens e volumes, use `wsl --unregister open-rustdock`. Quem prefere cuidar do motor em outro Linux do WSL pode apontar para ele em **Ajustes**.

## Compilar

Precisa da versão estável atual do [Rust](https://rustup.rs).

```sh
git clone https://gitlab.com/openworld-lab-group/Open-RustDock.git
cd Open-RustDock
cargo build --locked --release -p rd-cli -p rd-desktop
```

Os programas ficam em `target/release`. No Linux, confira o motor com `./target/release/rustdock self-test`. No Windows, o `rustdock.exe` passa os comandos ao motor que o aplicativo criou no WSL 2.

Para o aplicativo do Windows levar o motor dentro:

1. No Linux, compile o motor em um arquivo só: `RUSTFLAGS="-C target-feature=+crt-static" cargo build --locked --release --target x86_64-unknown-linux-gnu -p rd-cli`.
2. No Windows, compile o comando do terminal: `cargo build --locked --release -p rd-cli`.
3. Aponte `RUSTDOCK_LINUX_ENGINE` para o motor e `RUSTDOCK_WINDOWS_COMMAND` para o `rustdock.exe`, com o caminho inteiro, e rode `cargo build --locked --release -p rd-desktop`.

## Como é feito

| Parte | Cuida de |
| --- | --- |
| `rd-core` | armazenamento, camadas e registros de imagens |
| `rd-engine` | o motor: contêineres, redes, volumes e construção de imagens |
| `rd-cli` | o comando `rustdock`, o Compose, o Kubernetes e a API do Docker |
| `rd-update` | achar, conferir e instalar a versão publicada |
| `rd-desktop` | o aplicativo, feito com [egui](https://github.com/emilk/egui) |

O aplicativo conversa com o motor pela entrada e saída do programa, sem abrir portas. Os programas do Docker são atendidos por um socket no Linux e por um pipe no Windows, também sem portas. O Kubernetes, quando ligado, atende em `127.0.0.1:6443`, com HTTPS e chave, e só abre portas na rede se você convidar outro servidor. O seu Hub, quando ligado, atende em `127.0.0.1:5000`, só para este computador e sem senha: outros usuários da mesma máquina também chegam nele. Aberto para o time, ele atende também na 5443, com HTTPS e a senha de cada pessoa. A porta do time, quando ligada, atende na 2376, com HTTPS, e só aceita quem tem uma chave feita por este motor. No Windows, quando uma dessas duas está aberta na rede, o aplicativo atende no endereço do Windows e leva a conexão até o motor, sem ler o que passa.

`cargo test --workspace --locked` roda os testes de código. Os testes com contêineres de verdade ficam em `testes/` e rodam como root no Linux (no Windows, no Ubuntu do WSL). `ciclo.sh` compila, `imagens-registro.sh` baixa o que os outros usam, e depois vêm `comandos.sh`, `tela.sh` (o que o aplicativo pede ao motor), `construtor.sh`, `compose.sh`, `compose-mais.sh` (`include`, `watch` e os outros comandos), os `docker-*.sh`, `boot.sh`, `motor-dificil.sh`, `seg.sh` e os demais. O `hub.sh` testa o Hub próprio, o `hub-time.sh`, o Hub do time pela rede, o `ponte.sh`, a chegada pelo Windows, o `assinatura.sh`, as imagens assinadas, o `falhas.sh`, a busca de falhas conhecidas, e o `equipe.sh`, os papéis do time, e o `equipes.sh`, a separação entre as equipes, com tentativas de burlar cada coisa, e o `empresa.sh`, o login da empresa; os cinco rodam sozinhos. O `segredos.sh` procura os valores em todo o disco, e roda sozinho também. O `atendente.sh` confere quem atende com o aplicativo aberto, fechado e atualizado; ele e o `servico.sh` rodam sozinhos. O `dois-atendentes.sh` liga dois motores na mesma pasta e confere que só um cuida do cluster, do Hub e do time. Os `motor-*`, `net` e `seg*` usam a mesma pasta e rodam um de cada vez; o `contextos.sh` imita o SSH dentro do mesmo Linux; o `plataformas.sh` precisa do cliente do Docker; o `docker-rede` e o `redes` rodam sozinhos, porque testes juntos podem repetir endereços; o `compose.sh` e o `compose-mais.sh` não rodam ao mesmo tempo, pelo mesmo motivo; o `carga.sh` (muitos contêineres; `bash testes/carga.sh 400`) e o `quedas.sh` também; os outros podem ir juntos, e no Windows o `bash testes/varios.sh docker-comandos comandos` faz isso. O `kubernetes.sh`, o `kubernetes-mais.sh`, o `kubernetes-rede.sh` (Ingress e NetworkPolicy) e o `kubernetes-tipos.sh` (CRD e escala automática) usam o `kubectl` oficial do Docker Desktop e rodam sozinhos. O `servidores.sh` junta três motores em redes separadas, também com o `kubectl`, e o `servidores-quedas.sh` derruba um de cada vez; os dois podem ir juntos. O `gerentes.sh` derruba e isola quem manda, com vários gerentes, e roda sozinho (`PARTE=1`, `2` ou `3` roda um pedaço). O `windows.sh` roda no Git Bash, com o aplicativo aberto e o `docker.exe` oficial, e o `windows-comando.sh` testa ali o comando `rustdock`. O `docker-api.sh` usa o cliente oficial do Docker, que precisa estar em `/var/tmp/ow-dock/docker-cli` (`docker` e `plugins/docker-compose`). O `compose.sh` e o `compose-mais.sh` criam uma pasta nova em `/var/tmp/ow-dock` a cada rodada e não a apagam.

## Documentação

- [Mapa do projeto](docs/MAPA.md): o que está pronto e o que falta para chegar no Docker
- [Padrão de qualidade](QUALITY.md): o que cada versão precisa cumprir

## Licença

Código aberto, sob a licença **MIT** ou a **Apache 2.0**, à sua escolha ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)). O Open RustDock não é feito nem apoiado pela Docker, Inc.

Parte do **Open World — your universe, open source**.
