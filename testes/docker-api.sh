# O programa `docker` de verdade falando com o nosso motor (precisa de testes/imagens-registro.sh antes e do cliente em docker-cli/)
C=casa-api; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
[ -x docker-cli/docker ] || { echo "falta docker-cli/docker"; exit 1; }
rm -rf $C cx-api; cp -a semente $C; mkdir -p cx-api/cfg/cli-plugins; ln -s /var/tmp/ow-dock/docker-cli/plugins/docker-compose cx-api/cfg/cli-plugins/; falhas=0; N="--network none"
export DOCKER_CONFIG=$PWD/cx-api/cfg DOCKER_HOST=unix://$PWD/cx-api/s DOCKER_BUILDKIT=0 COMPOSE_BAKE=false; D="timeout --foreground -k 1 10 docker-cli/docker"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
$R serve --socket cx-api/s > cx-api/log 2>&1 & SRV=$!; for i in $(seq 50); do [ -S cx-api/s ] && break; sleep 0.1; done
quero "socket fechado para os outros" "$(stat -c %a cx-api/s)" 600
tem "segundo servidor" "$($R serve --socket cx-api/s 2>&1)" "já há alguém"
quero "version" "$($D version --format '{{.Server.Platform.Name}} {{.Server.APIVersion}} {{.Client.APIVersion}}' 2>&1)" "Open RustDock 1.47 1.47"
quero "info" "$($D info --format '{{.OSType}} {{.CgroupVersion}} {{.Swarm.LocalNodeState}}' 2>&1)" "linux 2 inactive"
# run
quero "run" "$($D run --rm $N alpine sh -c 'echo saida; echo erro >&2' 2>cx-api/e)|$(cat cx-api/e)" "saida|erro"
$D run --rm $N alpine sh -c 'exit 7'; quero "código de saída" $? 7
quero "run -i" "$(echo ola | $D run -i --rm $N alpine cat 2>&1)" ola
head -c 5000000 /dev/urandom > cx-api/g; quero "5 MB nos dois sentidos" "$($D run -i --rm $N alpine cat < cx-api/g | cmp - cx-api/g && echo igual)" igual
quero "run -t" "$(script -qec "$D run -t --rm $N alpine sh -c 'test -t 0 && test -t 1 && echo sim'" /dev/null < /dev/null | tr -d "\r")" sim
$D run --rm $N alpine nao-existe >/dev/null 2>&1; quero "programa que não existe" $? 127
quero "nada sobrou" "$($D ps -aq | wc -l)" 0
$D run -d $N --name a -l cor=azul -e X=1 -w /tmp -m 64m --cpus 0.5 --restart on-failure:3 --cap-drop ALL --read-only --tmpfs /t:size=1m alpine sh -c 'echo saida; echo problema >&2; exec sleep 300' > cx-api/id 2>&1
quero "run -d" "$(wc -c < cx-api/id)" 65
quero "inspect" "$($D inspect -f '{{.State.Running}} {{.Config.Labels.cor}} {{.HostConfig.Memory}} {{.HostConfig.RestartPolicy.Name}} {{.Config.WorkingDir}}' a)" "true azul 67108864 on-failure /tmp"
quero "ps" "$($D ps --format '{{.Names}} {{.Image}} {{.State}}' -f label=cor=azul)" "a alpine:latest running"
quero "logs" "$($D logs a 2>/dev/null)|$($D logs a 2>&1 >/dev/null)" "saida|problema"
quero "logs -t e --tail" "$($D logs -t --tail 1 a 2>&1 | grep -cE '^20.*Z ')" 1
quero "só leitura e /t" "$($D exec a sh -c 'touch /x 2>/dev/null || echo nao; touch /t/x && echo sim' | xargs)" "nao sim"
# exec
quero "exec" "$($D exec -e Y=2 -w / a sh -c 'echo $X$Y; pwd; echo mal >&2' 2>/dev/null | xargs)" "12 /"
$D exec a sh -c 'exit 5'; quero "exec: código" $? 5
quero "exec -i responde antes de a entrada fechar" "$( (echo 'echo um'; sleep 1.5) | $D exec -i a sh | { read -r -t 1 x; echo "$x"; } )" um
quero "exec -i" "$(echo oi | $D exec -i a cat)" oi
quero "exec -t" "$(script -qec "stty rows 33 cols 77; $D exec -it a sh -c 'sleep 0.3; stty size'" /dev/null < /dev/null | grep -o '33 77')" "33 77"
$D exec -d a sh -c 'echo feito > /t/d'; sleep 0.5; quero "exec -d" "$($D exec a cat /t/d)" feito
tem "exec em quem não existe" "$($D exec nada true 2>&1)" "não encontrado"
# mexer
tem "top" "$($D top a)" "sleep 300"; tem "stats" "$($D stats --no-stream --format '{{.Name}} {{.MemUsage}} {{.PIDs}}' a)" "/ 64MiB"
$D pause a >/dev/null; quero "pause" "$($D inspect -f '{{.State.Status}}' a)" paused; $D unpause a >/dev/null
$D rename a b; quero "rename" "$($D ps --format '{{.Names}}')" b
$D update --memory 32m b >/dev/null; quero "update" "$($D exec b cat /sys/fs/cgroup/memory.max)" 33554432
$D stop -t 1 b >/dev/null; quero "stop" "$($D inspect -f '{{.State.Status}} {{.State.ExitCode}}' b)" "exited 137"
$D start b >/dev/null; $D restart -t 0 b >/dev/null; $D kill -s KILL b >/dev/null; quero "start, restart, kill" "$($D wait b)" 137
tem "rm de ligado" "$($D start b >/dev/null; $D rm b 2>&1)" "em execução"; $D rm -f b >/dev/null; quero "rm -f" "$($D ps -aq | wc -l)" 0
# cp, diff, commit, export
mkdir -p cx-api/p/sub; echo dentro > cx-api/p/sub/x
$D create $N --name c alpine sleep 300 >/dev/null; $D cp cx-api/p c:/novo >/dev/null 2>&1; $D start c >/dev/null
quero "cp para dentro" "$($D exec c cat /novo/sub/x)" dentro; $D cp c:/novo cx-api/volta >/dev/null 2>&1; quero "cp para fora" "$(cat cx-api/volta/sub/x)" dentro
tem "cp do que não existe" "$($D cp c:/nada . 2>&1)" "não existe"
tem "diff" "$($D diff c)" "A /novo/sub/x"
$D commit -c 'CMD ["cat","/novo/sub/x"]' c feita:1 >/dev/null; quero "commit" "$($D run --rm $N feita:1)" dentro
quero "export" "$($D export c | tar t | grep -c '^novo/sub/x$')" 1
# attach
$D run -dit $N --name t alpine sh >/dev/null; (sleep 0.5; echo 'echo so$((40+2))'; sleep 0.5; echo exit) | script -qec "$D attach t" /dev/null > cx-api/at 2>&1; tem "attach com terminal" "$(cat cx-api/at)" so42; $D rm -f t >/dev/null
# imagens
quero "images" "$($D images --format '{{.Repository}}:{{.Tag}}' alpine 2>/dev/null)" "alpine:latest"
$D save feita:1 -o cx-api/s.tar; $D rmi feita:1 >/dev/null; tem "save e load" "$($D load -i cx-api/s.tar)" "feita:1"
$D tag feita:1 outra:2; quero "tag e rmi" "$($D rmi outra:2)" "Untagged: outra:2"
tem "history" "$($D history --format '{{.CreatedBy}}' alpine)" "CMD"
tem "imagem que não existe" "$($D image inspect nada:1 2>&1)" "nada:1"
printf "s\ncfg\ng\nid\n" > cx-api/.dockerignore; printf 'FROM alpine\nARG A=1\nCOPY p /p\nRUN echo $A > /a; echo construindo\nCMD cat /a /p/sub/x\n' > cx-api/Dockerfile
B=$($D build --build-arg A=9 --label q=1 -t minha:1 cx-api 2>&1 < /dev/null); tem "build" "$B" "Successfully tagged minha:1"; tem "saída do RUN" "$B" construindo
quero "a imagem funciona" "$($D run --rm $N minha:1 | xargs) $($D image inspect -f '{{.Config.Labels.q}}' minha:1)" "9 dentro 1"
printf 'FROM alpine\nRUN exit 3\n' > cx-api/Ruim; $D build -f cx-api/Ruim cx-api >/dev/null 2>&1; quero "build que falha" $? 1
quero "build -q" "$($D run --rm $N $($D build -q cx-api) | xargs)" "1 dentro"
# volumes e redes
$D volume create --label a=1 v >/dev/null; $D run --rm $N -v v:/d alpine sh -c 'echo guardado > /d/x'; quero "volume" "$($D run --rm $N --mount type=volume,src=v,dst=/d,readonly alpine cat /d/x) $($D volume ls -q -f label=a=1)" "guardado v"
quero "pasta do computador" "$($D run --rm $N -v $PWD/cx-api/p:/d alpine cat /d/sub/x)" dentro
$D network create --subnet 10.93.7.0/24 redeapi >/dev/null; $D run -d --name w --network redeapi --network-alias casa -p 127.0.0.1:18391:80 alpine sh -c 'while :; do printf "HTTP/1.0 200 OK\r\n\r\nola" | nc -l -p 80; done' >/dev/null; sleep 0.5
quero "porta" "$(curl -s -m 5 http://127.0.0.1:18391) $($D port w)" "ola 80/tcp -> 127.0.0.1:18391"
quero "nome na rede" "$($D run --rm --network redeapi alpine sh -c 'getent hosts casa | cut -d" " -f1')" "$($D inspect -f '{{.NetworkSettings.Networks.redeapi.IPAddress}}' w)"
quero "network inspect" "$($D network inspect -f '{{(index .IPAM.Config 0).Subnet}} {{len .Containers}}' redeapi)" "10.93.7.0/24 1"
$D network disconnect redeapi w; $D network connect redeapi w; quero "connect" "$($D network inspect -f '{{len .Containers}}' redeapi)" 1
$D run -d -P --expose 81 --name p alpine sleep 99 >/dev/null; tem "-P" "$($D port p)" "81/tcp -> 0.0.0.0:"
$D rm -f w p >/dev/null; $D network rm redeapi >/dev/null; $D volume rm v >/dev/null; quero "limpou" "$($D network ls -q -f type=custom | wc -l)$($D volume ls -q | wc -l)" 00
# acontecimentos
($D events --since 0s --format '{{.Type}} {{.Action}}' -f container=ev > cx-api/ev & E=$!; sleep 0.7; $D run --rm $N --name ev alpine true; sleep 0.5; kill $E) 2>/dev/null
quero "events" "$(xargs < cx-api/ev)" "container create container attach container start container die container destroy"
tem "system df" "$($D system df 2>&1)" "Local Volumes"
# compose de verdade
mkdir -p cx-api/loja; printf 'services:\n  web:\n    build: .\n    command: sleep 300\n    environment: {A: "1"}\n    depends_on: {db: {condition: service_healthy}}\n    volumes: [dados:/d]\n  db:\n    image: alpine\n    command: sleep 300\n    healthcheck: {test: "true", interval: 300ms}\nvolumes: {dados: {}}\n' > cx-api/loja/compose.yaml
printf 'FROM alpine\nRUN echo feito > /f\n' > cx-api/loja/Dockerfile; K="$D compose --progress plain -f cx-api/loja/compose.yaml"
K1=$($K up -d 2>&1); quero "docker compose up" "$? $($K ps --format '{{.Service}} {{.State}}' 2>&1 | sort | xargs)" "0 db running web running"; [ "$falhas" = 0 ] || echo "$K1" | tail -5
quero "compose exec e nome" "$($K exec -T web sh -c 'cat /f; getent hosts db | wc -l' 2>&1 < /dev/null | xargs)" "feito 1"
quero "up de novo não recria" "$($K up -d 2>&1 | grep -ciE 'recreat|created')" 0
$K down -v -t 1 >/dev/null 2>&1; quero "compose down" "$? $($D ps -aq | wc -l)" "0 1"
$D system prune -af --volumes >/dev/null; $D rm -f c >/dev/null
quero "o servidor aguentou" "$(kill -0 $SRV && echo vivo)" vivo; tem "log limpo" "$(grep -ci panic cx-api/log; true)" 0
kill $SRV; wait $SRV 2>/dev/null; for i in $($R ps -aq); do $R rm -f $i >/dev/null; done; rm -rf $C cx-api; echo "FALHAS: $falhas"
