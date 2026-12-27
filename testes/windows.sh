#!/bin/bash
# No Git Bash do Windows: o docker.exe de verdade falando com o motor do aplicativo, que precisa estar aberto.
# Usa o Linux do aplicativo; só mexe no que tem "prova-" no nome.
export DOCKER_HOST=npipe:////./pipe/rustdock MSYS_NO_PATHCONV=1 DOCKER_BUILDKIT=0 COMPOSE_BAKE=false; falhas=0
D="timeout 40 ${DOCKER:-/c/Program Files/Docker/Docker/resources/bin/docker.exe}"; d(){ timeout 40 "${DOCKER:-/c/Program Files/Docker/Docker/resources/bin/docker.exe}" "$@"; }
T=$(mktemp -d); W=$(cygpath -w "$T"); mkdir "$T/cfg"; export DOCKER_CONFIG="$W\\cfg"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
quero "version" "$(d version --format '{{.Server.Platform.Name}} {{.Server.Os}}' 2>&1)" "Open RustDock linux"
d pull -q alpine >/dev/null 2>&1; quero "pull" $? 0
quero "run" "$(d run --rm alpine echo ola 2>&1)" ola
d run --rm alpine sh -c 'exit 7'; quero "código" $? 7
quero "run -i: a entrada acaba" "$(printf 'a\nb\n' | d run -i --rm alpine wc -l)" 2
head -c 3000000 /dev/urandom > "$T/g"; quero "3 MB nos dois sentidos" "$(d run -i --rm alpine cat < "$T/g" | cmp - "$T/g" && echo igual)" igual
echo dentro > "$T/x.txt"; quero "pasta do Windows" "$(d run --rm -v "$W:/d" alpine cat /d/x.txt)" dentro
d run -d --name prova-w --restart always -p 127.0.0.1:18477:80 alpine sh -c 'while :; do printf "HTTP/1.0 200 OK\r\n\r\nola" | nc -l -p 80; done' >/dev/null; sleep 1
# o WSL leva perto de meio segundo para mostrar uma porta nova ao Windows
quero "porta no Windows" "$(for i in $(seq 20); do curl -s -m 2 http://127.0.0.1:18477 && break; sleep 0.2; done)" ola
quero "exec" "$(d exec prova-w cat /etc/hostname | wc -c)" 13
timeout 3 "${D#timeout 40 }" events >/dev/null 2>&1; sleep 1; quero "quem desistiu não fica preso" "$(wsl.exe -d open-rustdock --cd / --exec /usr/bin/rustdock ps -q | wc -l)" 1
printf 'FROM alpine\nRUN echo feito > /f\nCMD cat /f\n' > "$T/Dockerfile"; d build -q -t prova-img "$W" >/dev/null 2>&1; quero "build" "$(d run --rm prova-img)" feito
C="/c/Program Files/Docker/Docker/resources/cli-plugins/docker-compose.exe"; printf 'name: prova-loja\nservices:\n  a: {image: alpine, command: sleep 300, volumes: [".:/d"]}\n' > "$T/compose.yaml"
timeout 60 "$C" -f "$W\\compose.yaml" up -d >/dev/null 2>&1; quero "compose up" "$? $(timeout 40 "$C" -f "$W\\compose.yaml" exec -T a cat /d/x.txt < /dev/null 2>&1)" "0 dentro"
timeout 60 "$C" -f "$W\\compose.yaml" down -t 1 >/dev/null 2>&1; quero "compose down" "$? $(d ps -q | wc -l)" "0 1"
[ -n "$FICA" ] || { d rm -f prova-w >/dev/null; d rmi prova-img >/dev/null; }
rm -r "$T"; echo "FALHAS: $falhas"
