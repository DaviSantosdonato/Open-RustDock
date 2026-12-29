#!/bin/bash
# No Git Bash do Windows: o comando rustdock.exe falando com o motor do aplicativo, que pode estar fechado.
# Só mexe no que tem "prova-" no nome.
export MSYS_NO_PATHCONV=1; falhas=0; R=$(cygpath -u "${RUSTDOCK:-target/debug/rustdock.exe}"); R=$(realpath "$R"); r(){ timeout 60 "$R" "$@"; }
T=$(mktemp -d); mkdir "$T/pasta com espaço"; cd "$T/pasta com espaço" || exit 1; W=$(cygpath -w "$PWD")
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
antes=$(r ps -aq | sort)
# Só baixa se faltar: o Docker Hub limita os downloads.
r images -q alpine:latest | grep -q . || r pull alpine >/dev/null 2>&1; quero "tem o alpine" $? 0; [ $falhas = 0 ] || exit 1
quero "run" "$(r run --rm alpine echo ola 2>&1)" ola
r run --rm alpine sh -c 'exit 7'; quero "código" $? 7
quero "aspas e espaços" "$(r run --rm alpine printf '[%s]' 'a b' '' 'c"d' 'e\' '$HOME' '*')" '[a b][][c"d][e\][$HOME][*]'
quero "run -i: a entrada acaba" "$(printf 'a\nb\n' | r run -i --rm alpine wc -l)" 2
head -c 3000000 /dev/urandom > g; quero "3 MB nos dois sentidos" "$(r run -i --rm alpine cat < g | cmp - g && echo igual)" igual
echo dentro > x.txt
quero "pasta com letra" "$(r run --rm -v "$W:/d:ro" alpine cat /d/x.txt)" dentro
quero "pasta relativa" "$(r run --rm -v '.\:/d' alpine cat /d/x.txt)" dentro
quero "--mount" "$(r run --rm --mount "type=bind,src=$W,dst=/d" alpine cat /d/x.txt)" dentro
quero "-e do Windows" "$(PROVA_V='é ; $x' r run --rm -e PROVA_V alpine sh -c 'echo "$PROVA_V"')" 'é ; $x'
r run -d --name prova-c -p 127.0.0.1:18478:80 alpine sh -c 'while :; do printf "HTTP/1.0 200 OK\r\n\r\nola" | nc -l -p 80; done' >/dev/null; quero "run -d" $? 0
quero "porta no Windows" "$(for i in $(seq 20); do curl -s -m 2 http://127.0.0.1:18478 && break; sleep 0.2; done)" ola
r cp "$W\\x.txt" prova-c:/tmp/x; quero "cp para dentro" "$(r exec prova-c cat /tmp/x)" dentro
r cp prova-c:/tmp/x '.\volta.txt'; quero "cp para fora" "$(cat volta.txt)" dentro
timeout 3 "$R" logs -f prova-c >/dev/null 2>&1; timeout 3 "$R" events >/dev/null 2>&1; sleep 2
quero "quem desistiu não fica preso" "$(wsl.exe -d open-rustdock --cd / --exec /usr/bin/rustdock ps -q | wc -l) $(powershell -NoProfile -Command "@(Get-CimInstance Win32_Process -Filter \"Name='wsl.exe'\" | Where-Object { \$_.CommandLine -match 'rustdock.*(logs|events)' }).Count" | tr -d '\r')" "$(($(r ps -q | wc -l))) 0"
printf 'FROM alpine\nARG QUEM\nCOPY x.txt /x\nRUN echo $QUEM >> /x\nCMD cat /x\n' > Dockerfile
QUEM=eu r build -q --build-arg QUEM -t prova-img-c . >/dev/null 2>&1; quero "build aqui" "$(r run --rm prova-img-c | tr '\n' ' ')" "dentro eu "
(cd / && r build -q -t prova-img-c -f "$W\\Dockerfile" "$W" >/dev/null 2>&1); quero "build de outra pasta" $? 0
r save -o "$W\\i.tar" prova-img-c >/dev/null 2>&1; quero "save" "$? $(tar tf i.tar | grep -c manifest.json)" "0 1"
r load -i '.\i.tar' >/dev/null 2>&1; quero "load" $? 0
printf 'name: prova-loja-c\nservices:\n  a: {image: alpine, command: sleep 300, environment: [PROVA_V], volumes: [".:/d"]}\n' > um.yaml
printf 'services:\n  a: {volumes: ["${USERPROFILE}:/u:ro"]}\n' > dois.yaml
export COMPOSE_FILE="$W\\um.yaml;dois.yaml" PROVA_V=daqui
r compose up -d >/dev/null 2>&1; quero "compose up, com COMPOSE_FILE" "$? $(r compose exec -T a sh -c 'cat /d/x.txt; echo $PROVA_V; ls /u | grep -c .' < /dev/null 2>&1 | sed '3s/.*/x/' | tr '\n' ' ')" "0 dentro daqui x "
r compose down -t 1 >/dev/null 2>&1; quero "compose down" $? 0; unset COMPOSE_FILE
r run --rm -v '\\servidor\x:/d' alpine true >/dev/null 2>&1; quero "pasta de rede: explica e não roda" $? 1
quero "versão" "$(r version | grep -c 'sim, no motor')" 1
quero "sem o motor, explica" "$(USERPROFILE="$W" r ps 2>&1 | grep -c 'abra o aplicativo')" 1
r rm -f prova-c >/dev/null; r rmi -f prova-img-c >/dev/null
quero "não sobrou nada" "$(r ps -aq | sort)" "$antes"
cd /; rm -r "$T"; echo "FALHAS: $falhas"
