#!/bin/bash
# No Git Bash do Windows, com o aplicativo aberto: o programa que a extensão Dev Containers do VS Code usa por dentro
# abre três projetos (imagem, Dockerfile e Compose) no motor do aplicativo. Só mexe no que tem "prova-" no nome.
export DOCKER_HOST=npipe:////./pipe/rustdock MSYS_NO_PATHCONV=1; falhas=0
CLI=$(ls -d "$USERPROFILE"/.vscode/extensions/ms-vscode-remote.remote-containers-*/dist/spec-node/devContainersSpecCLI.js 2>/dev/null | tail -1)
[ -f "$CLI" ] || { echo "falta a extensão Dev Containers no VS Code"; exit 1; }
CLI=$(cygpath -w "$CLI"); B="C:\\Program Files\\Docker\\Docker\\resources"; DOCKER="$B\\bin\\docker.exe"
T=$(mktemp -d); W=$(cygpath -w "$T"); mkdir "$T/cfg"; export DOCKER_CONFIG="$W\\cfg"
printf '{"cliPluginsExtraDirs":["%s"]}' "$(cygpath -m "$B\\cli-plugins")" > "$T/cfg/config.json"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
v(){ timeout 100 node "$CLI" "$@" --docker-path "$DOCKER" < /dev/null; }
projeto(){ mkdir -p "$T/$1/.devcontainer"; echo "codigo de $1" > "$T/$1/x.txt"; cat > "$T/$1/.devcontainer/devcontainer.json"; }
projeto prova-imagem <<'FIM'
{"image": "alpine", "containerEnv": {"DENTRO": "sim"}, "remoteEnv": {"MEU": "${containerEnv:DENTRO}"}, "postCreateCommand": "echo criado > /criado", "runArgs": ["--init", "--name", "prova-imagem"], "mounts": ["source=prova-vol,target=/guarda,type=volume"]}
FIM
projeto prova-build <<'FIM'
{"build": {"dockerfile": "Dockerfile", "args": {"QUEM": "eu"}}, "containerUser": "root", "runArgs": ["--name", "prova-build"], "postStartCommand": "echo ligou > /ligou"}
FIM
printf 'FROM alpine\nARG QUEM\nRUN echo "$QUEM" > /quem\n' > "$T/prova-build/.devcontainer/Dockerfile"
projeto prova-compose <<'FIM'
{"dockerComposeFile": "compose.yaml", "service": "app", "workspaceFolder": "/trabalho", "shutdownAction": "stopCompose"}
FIM
printf 'name: prova-compose\nservices:\n  app: {image: alpine, command: sleep 600, volumes: ["..:/trabalho"], depends_on: [vizinho]}\n  vizinho: {image: alpine, command: sleep 600, stop_grace_period: 0s}\n' > "$T/prova-compose/.devcontainer/compose.yaml"
for p in prova-imagem prova-build prova-compose; do (v up --workspace-folder "$W\\$p" > "$T/$p.saida" 2> "$T/$p.erro"; echo $? > "$T/$p.codigo") & done; wait
for p in prova-imagem prova-build prova-compose; do
  quero "$p: abre" "$(cat "$T/$p.codigo") $(grep -o '"outcome":"[a-z]*"' "$T/$p.saida")" '0 "outcome":"success"'; [ "$(cat "$T/$p.codigo")" = 0 ] || tail -25 "$T/$p.erro"
done
e(){ p=$1; shift; v exec --workspace-folder "$W\\$p" "$@" 2>/dev/null | tr -d '\r' | xargs; }
quero "imagem: código, variáveis e postCreate" "$(e prova-imagem sh -c 'cat x.txt; echo $MEU; cat /criado')" "codigo de prova-imagem sim criado"
quero "imagem: grava no Windows" "$(e prova-imagem sh -c 'echo volta > y.txt') $(cat "$T/prova-imagem/y.txt")" " volta"
quero "build: argumento e postStart" "$(e prova-build sh -c 'cat x.txt /quem /ligou')" "codigo de prova-build eu ligou"
quero "compose: código e vizinho" "$(e prova-compose sh -c 'cat x.txt; ping -c1 -W2 vizinho >/dev/null && echo acha')" "codigo de prova-compose acha"
A=$("$DOCKER" ps -q --filter name=prova-imagem); v up --workspace-folder "$W\\prova-imagem" >/dev/null 2>&1; quero "abrir de novo usa o mesmo" "$("$DOCKER" ps -q --filter name=prova-imagem)" "$A"
"$DOCKER" compose -p prova-compose down -v -t 0 >/dev/null 2>&1; "$DOCKER" rm -f prova-imagem prova-build >/dev/null 2>&1; "$DOCKER" volume rm prova-vol >/dev/null 2>&1; "$DOCKER" rmi -f $("$DOCKER" images -q "vsc-prova-build-*") >/dev/null 2>&1
quero "não sobra contêiner" "$("$DOCKER" ps -aq --filter name=prova- | wc -l)" 0
rm -r "$T"; echo "FALHAS: $falhas"
