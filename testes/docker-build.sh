# O `docker build` novo (BuildKit), o buildx e o compose build falando com o nosso motor (precisa de testes/imagens-registro.sh antes e do cliente em docker-cli/)
C=casa-bk; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
[ -x docker-cli/docker ] || { echo "falta docker-cli/docker"; exit 1; }
rm -rf $C cx-bk; cp -a semente $C; mkdir -p cx-bk/cfg/cli-plugins cx-bk/a/p; for p in compose buildx; do ln -s $PWD/docker-cli/plugins/docker-$p cx-bk/cfg/cli-plugins/; done; falhas=0; N="--network none"
export DOCKER_CONFIG=$PWD/cx-bk/cfg DOCKER_HOST=unix://$PWD/cx-bk/s BUILDKIT_PROGRESS=plain; D="timeout --foreground -k 1 ${ESPERA:-15} docker-cli/docker"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
$R serve --socket cx-bk/s > cx-bk/log 2>&1 & SRV=$!; for i in $(seq 50); do [ -S cx-bk/s ] && break; sleep 0.1; done
A=cx-bk/a; echo dentro > $A/p/x; echo fora > $A/segredo.txt; ln -s x $A/p/elo; chmod 750 $A/p/x; echo segredo.txt > $A/.dockerignore; echo ação > "$A/ação é.txt"
printf 'FROM alpine AS base\nARG A=1\nCOPY p /p\nCOPY . /tudo\nRUN echo $A > /a; echo construindo; echo no-erro >&2\nFROM base\nLABEL q=1\nCMD cat /a /p/x\n' > $A/Dockerfile
# o básico
B=$($D build --build-arg A=9 --label r=2 -t bk:1 $A 2>&1 < /dev/null); tem "build" "$B" "exporting to image"; tem "saída do RUN" "$B" construindo; tem "saída de erro do RUN" "$B" no-erro
quero "roda" "$($D run --rm $N bk:1 2>&1 | xargs)" "9 dentro"
quero "rótulos" "$($D image inspect -f '{{.Config.Labels.q}}{{.Config.Labels.r}}' bk:1)" 12
quero ".dockerignore, link, permissão e acento" "$($D run --rm $N bk:1 sh -c 'ls /tudo | wc -l; readlink /p/elo; stat -c %a%u /p/x; cat "/tudo/ação é.txt"' 2>&1 | xargs)" "3 x 7500 ação"
B=$($D build --build-arg A=9 -t bk:2 --iidfile cx-bk/iid $A 2>&1 < /dev/null); quero "segundo vem do cache" "$(grep -c CACHED <<< "$B")" 3
quero "iidfile" "$(cat cx-bk/iid)" "$($D image inspect -f '{{.Id}}' bk:2)"
quero "-q" "$($D build -q --build-arg A=9 $A 2>/dev/null < /dev/null)" "$(cat cx-bk/iid)"
quero "--no-cache" "$($D build --no-cache --build-arg A=9 $A 2>&1 < /dev/null | grep -c CACHED)" 0
quero "--no-cache-filter" "$($D buildx build --no-cache-filter base --build-arg A=9 $A 2>&1 < /dev/null | grep -c 'CACHED')" 0
quero "Dockerfile pela entrada" "$(printf 'FROM alpine\nCMD echo oi\n' | $D build -q - 2>/dev/null | xargs $D run --rm $N)" oi
printf 'FROM alpine\nCOPY p/x /x\n' > cx-bk/outro; tem "-f de outra pasta, sem trazer o resto" "$($D build -f cx-bk/outro $A 2>&1 < /dev/null)" "COPY p/x /x"
quero "--target" "$($D build -q --target base $A 2>/dev/null </dev/null | xargs -I{} $D image inspect -f '{{.Config.Labels.q}}' {})" "<no value>"
# erros
printf 'FROM alpine\nRUN echo antes; exit 3\n' > cx-bk/ruim; B=$($D build -f cx-bk/ruim $A 2>&1 < /dev/null); quero "erro: código" $? 1; tem "erro: saída" "$B" antes; tem "erro: motivo" "$B" "terminou com erro 3"
tem "arquivo que falta" "$(printf 'FROM alpine\nCOPY nada /\n' | $D build -f - $A 2>&1)" nada
tem "Dockerfile que falta" "$($D build -f $A/nao $A 2>&1 < /dev/null)" "nao"
tem "imagem que falta" "$(printf 'FROM localhost:1/nada\n' | $D build - 2>&1)" "localhost:1"
# segredo e ssh
printf 'FROM alpine\nRUN --mount=type=secret,id=s cat /run/secrets/s | md5sum > /r\nRUN --mount=type=secret,id=s,env=S echo ${#S} >> /r; ls -A /run/secrets >> /r 2>&1 || true\nCMD cat /r\n' > cx-bk/seg; printf abc > cx-bk/s.txt
$D build -t seg:1 --secret id=s,src=cx-bk/s.txt -f cx-bk/seg $A > cx-bk/o 2>&1 < /dev/null; quero "segredo" "$($D run --rm $N seg:1 2>&1 | head -2 | xargs)" "900150983cd24fb0d6963f7d28e17f72 - 3"
printf 'FROM alpine\nRUN --mount=type=secret,id=s,required cat /run/secrets/s\n' > cx-bk/seg2; tem "segredo que falta" "$($D build -f cx-bk/seg2 $A 2>&1 < /dev/null)" "falta o segredo 's'"
if command -v ssh-agent > /dev/null; then
  eval "$(ssh-agent)" > /dev/null; ssh-keygen -q -t ed25519 -N '' -C chave-de-teste -f cx-bk/k; ssh-add -q cx-bk/k 2>/dev/null
  # Pergunta as chaves ao agente sem precisar do ssh na imagem.
  printf 'FROM alpine\nRUN --mount=type=ssh (printf "\\000\\000\\000\\001\\013"; sleep 1) | nc local:$SSH_AUTH_SOCK | strings | grep chave > /k\nCMD cat /k\n' > cx-bk/ssh
  $D build -t ssh:1 --ssh default -f cx-bk/ssh $A > cx-bk/o 2>&1 < /dev/null; tem "ssh" "$($D run --rm $N ssh:1 2>&1; tail -5 cx-bk/o)" chave-de-teste; ssh-agent -k > /dev/null
fi
# saídas e contextos
printf 'FROM alpine AS b\nRUN mkdir /s; echo 1 > /s/um; ln -s um /s/dois; chmod 4755 /s/um; mkdir /s/v\nFROM scratch\nCOPY --from=b /s /\n' > cx-bk/sai
$D build -o cx-bk/saida -f cx-bk/sai $A > cx-bk/o 2>&1 < /dev/null; quero "-o pasta" "$(cat cx-bk/saida/dois) $(readlink cx-bk/saida/dois) $(stat -c %a cx-bk/saida/um) $(ls cx-bk/saida | xargs)" "1 um 4755 dois um v"
$D build -o type=tar,dest=cx-bk/saida.tar -f cx-bk/sai $A > cx-bk/o 2>&1 < /dev/null; quero "-o tar" "$(tar xOf cx-bk/saida.tar ./um 2>/dev/null || tar xOf cx-bk/saida.tar um)" 1
mkdir cx-bk/lado; echo ladinho > cx-bk/lado/l; printf 'FROM troca\nCOPY --from=lado l /l\nRUN --mount=from=lado,target=/m cat /m/l /l > /j\nCMD cat /j\n' > cx-bk/ctx
$D build -t ctx:1 --build-context lado=cx-bk/lado --build-context troca=docker-image://alpine -f cx-bk/ctx $A > cx-bk/o 2>&1 < /dev/null; quero "--build-context" "$($D run --rm $N ctx:1 2>&1 | xargs)" "ladinho ladinho"
quero "--add-host e --network none" "$(printf 'FROM alpine\nRUN grep casa /etc/hosts | cut -f1; ls /sys/class/net | wc -l\n' | $D build --no-cache --add-host casa:10.1.2.3 --network none -f - $A 2>&1 | grep -oE '10.1.2.3|[0-9.]+ [12]$' | awk '{print $NF}' | xargs)" "10.1.2.3 1"
# git, .tar pela entrada e endereços
quero ".tar pela entrada" "$(tar c -C $A . | $D build -q --build-arg A=7 - 2>/dev/null | xargs $D run --rm $N 2>&1 | xargs)" "7 dentro"
G=https://github.com/alpinelinux/docker-alpine.git; D="timeout --foreground -k 1 40 docker-cli/docker"; $D build -t gitctx:1 "$G#v3.20:x86_64" > cx-bk/o 2>&1 < /dev/null; tem "endereço git" "$($D run --rm $N gitctx:1 cat /etc/alpine-release 2>&1)" 3.20
DOCKER_BUILDKIT=0 $D build -t gitctx:2 "$G#v3.20:x86_64" > cx-bk/o 2>&1 < /dev/null; tem "endereço git no build antigo" "$($D run --rm $N gitctx:2 cat /etc/alpine-release 2>&1)" 3.20
printf "FROM alpine\nADD $G#v3.20:x86_64 /g\nCOPY --parents --exclude=segredo.txt p /pais/\nCMD ls /g/Dockerfile /pais/p/x\n" > cx-bk/gg; $D build -t gitadd:1 -f cx-bk/gg $A > cx-bk/o 2>&1 < /dev/null; quero "ADD de git e --parents" "$($D run --rm $N gitadd:1 2>&1 | xargs)" "/g/Dockerfile /pais/p/x"
cp cx-bk/outro $A/Regra; echo 'package docker' > $A/Regra.rego; echo 'default decision := {"allow": false}' >> $A/Regra.rego; tem "regras que não sabemos aplicar" "$($D build -f $A/Regra $A 2>&1 < /dev/null)" "ERROR"; rm $A/Regra $A/Regra.rego
# desistir no meio
printf 'FROM alpine\nRUN echo comecou; sleep 77.7\n' > cx-bk/longo; timeout -s INT 3 docker-cli/docker build -f cx-bk/longo $A > cx-bk/o 2>&1 < /dev/null; tem "Ctrl+C: tinha começado" "$(cat cx-bk/o)" comecou
for i in $(seq 30); do pgrep -f 'sleep 77.7' > /dev/null || break; sleep 0.1; done; quero "Ctrl+C: o comando parou" "$(pgrep -fc 'sleep 77.7')" 0
# muitos arquivos, arquivo grande e dois ao mesmo tempo
mkdir -p cx-bk/g/m; for i in $(seq 1500); do echo $i > cx-bk/g/m/$i; done; head -c 40000000 /dev/urandom > cx-bk/g/grande; printf 'FROM alpine\nCOPY . /g\nRUN cat /g/grande | md5sum; ls /g/m | wc -l; cat /g/m/* | md5sum\n' > cx-bk/g/Dockerfile
B=$($D build cx-bk/g 2>&1 < /dev/null); tem "40 MB" "$B" "$(md5sum < cx-bk/g/grande | cut -c1-32)"; tem "1500 arquivos" "$B" "$(cat cx-bk/g/m/* | md5sum | cut -c1-20 | head -c 0)1500"
for i in 1 2 3; do (printf "FROM alpine\nRUN sleep 1; echo v$i > /v\nCMD cat /v\n" | $D build -t par:$i - > cx-bk/par$i 2>&1) & done; wait %2 %3 %4 2>/dev/null; sleep 0.2
quero "três ao mesmo tempo" "$(for i in 1 2 3; do $D run --rm $N par:$i 2>&1; done | xargs)" "v1 v2 v3"
# buildx e compose
tem "buildx ls" "$($D buildx ls 2>&1)" running; tem "buildx inspect" "$($D buildx inspect 2>&1)" "linux/amd64"
printf '{"target": {"um": {"context": "%s", "tags": ["bake:1"]}, "dois": {"context": "%s", "dockerfile-inline": "FROM alpine\\nCMD echo daqui", "tags": ["bake:2"]}}, "group": {"default": {"targets": ["um", "dois"]}}}' $PWD/$A $PWD/$A > cx-bk/docker-bake.json
$D buildx bake -f cx-bk/docker-bake.json > cx-bk/bk 2>&1 < /dev/null; quero "bake com dois" "$($D run --rm $N bake:1 2>&1 | xargs) $($D run --rm $N bake:2 2>&1)" "1 dentro daqui"; nao "bake sem reclamação" "$(cat cx-bk/bk)" http2
printf 'services:\n  a:\n    build: {context: a, args: {A: 5}}\n    image: comp:1\n    network_mode: none\n  b:\n    build: {context: a, dockerfile_inline: "FROM alpine\\nCMD echo b"}\n    image: comp:2\n    network_mode: none\n' > cx-bk/compose.yaml
$D compose -f cx-bk/compose.yaml build > cx-bk/o 2>&1 < /dev/null; quero "compose build" "$($D run --rm $N comp:1 2>&1 | xargs) $($D run --rm $N comp:2 2>&1)" "5 dentro b"
# cache
tem "buildx du" "$($D buildx du 2>&1)" "Total:"; tem "system df" "$($D system df 2>&1)" "Build Cache"
$D builder prune -f --filter until=1h > cx-bk/o 2>&1; quero "prune com filtro" $? 0; tem "prune: o de agora fica" "$($D build --build-arg A=9 $A 2>&1 < /dev/null)" CACHED
$D builder prune -af > cx-bk/pr 2>&1; quero "prune: sai tudo" "$($D build --build-arg A=9 $A 2>&1 < /dev/null | grep -c CACHED)" 0
quero "imagens continuam boas" "$($D run --rm $N bk:1 2>&1 | xargs)" "9 dentro"
sleep 0.5; quero "nada ficou para trás" "$(ls $C/tmp 2>/dev/null | wc -l)" 0
kill $SRV; wait $SRV 2>/dev/null; tail -3 cx-bk/log; echo "falhas: $falhas em ${SECONDS}s"
