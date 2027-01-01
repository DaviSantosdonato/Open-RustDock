# O que o Testcontainers e outros programas pedem ao motor: o socket dentro do contêiner, o "zelador" que limpa
# pelas etiquetas quando a conexão cai, esperar por registros e portas soltas. Tudo pela API, com a alpine e o
# cliente oficial do Docker em /var/tmp/ow-dock/docker-cli.
C=casa-tc; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-tc; cp -a semente $C; mkdir cx-tc; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
mkdir -p cx-tc/s; $R serve --socket cx-tc/s/x >/dev/null 2>&1 < /dev/null & W=$!; sleep 1
api(){ curl -s --unix-socket cx-tc/s/x -X "$1" "http://d/v1.44$2" ${3:+-H 'Content-Type: application/json' -d "$3"}; }
id(){ grep -o '"Id":"[0-9a-f]*"' | cut -d'"' -f4; }
E='"Labels":{"org.testcontainers":"true","org.testcontainers.session-id":"abc"}'
tem "ping" "$(curl -s -i --unix-socket cx-tc/s/x http://d/_ping)" "Api-Version"; tem "info" "$(api GET /info)" '"OSType":"linux"'

# O zelador: porta solta, socket montado como no Windows (duas barras), e apaga o que tem a etiqueta quando a conexão cai.
Z='nc -l -p 8080 >/dev/null; docker rm -f $(docker ps -aq --filter label=org.testcontainers.session-id=abc)'
CMD=$(python3 -c 'import json,sys; print(json.dumps(["sh","-c",sys.argv[1]]))' "$Z")
R1=$(api POST "/containers/create?name=zelador" "{\"Image\":\"alpine\",\"Cmd\":$CMD,\"ExposedPorts\":{\"8080/tcp\":{}},\"HostConfig\":{\"AutoRemove\":true,\"Privileged\":true,\"Binds\":[\"//var/run/docker.sock:/var/run/docker.sock\",\"$PWD/docker-cli/docker:/usr/bin/docker:ro\"],\"PortBindings\":{\"8080/tcp\":[{\"HostPort\":\"\"}]}}}" | id)
api POST /containers/$R1/start; P=$(api GET /containers/$R1/json | python3 -c 'import json,sys; print(json.load(sys.stdin)["NetworkSettings"]["Ports"]["8080/tcp"][0]["HostPort"])'); [ "$P" -gt 0 ]; quero "porta solta" "$?" 0
quero "o socket está lá dentro" "$($R exec zelador stat -c %F /var/run/docker.sock < /dev/null)" socket

R2=$(api POST /containers/create "{\"Image\":\"alpine\",\"Cmd\":[\"sh\",\"-c\",\"sleep 1; echo pronto para receber; exec sleep 100\"],$E,\"HostConfig\":{\"PortBindings\":{\"80/tcp\":[{\"HostPort\":\"0\"}]}},\"ExposedPorts\":{\"80/tcp\":{}}}" | id); api POST /containers/$R2/start
quero "esperar pelo registro" "$(curl -sN --max-time 5 --unix-socket cx-tc/s/x "http://d/v1.44/containers/$R2/logs?follow=1&stdout=1&stderr=1" | grep -a -m1 -c 'pronto para receber')" 1
X=$(api POST /containers/$R2/exec '{"Cmd":["sh","-c","exit 3"],"AttachStdout":true}' | id); api POST /exec/$X/start '{"Detach":false}' >/dev/null; tem "código do exec" "$(api GET /exec/$X/json)" '"ExitCode":3'
printf oi > cx-tc/f; tar c -C cx-tc f | curl -s --unix-socket cx-tc/s/x -X PUT -T - "http://d/v1.44/containers/$R2/archive?path=/tmp"; quero "copiar para dentro" "$($R exec $R2 cat /tmp/f < /dev/null)" oi
N=$(api POST /networks/create "{\"Name\":\"tc-rede\",\"CheckDuplicate\":true,$E}" | id); api POST /networks/$N/connect "{\"Container\":\"$R2\",\"EndpointConfig\":{\"Aliases\":[\"banco\"]}}"; quero "rede e apelido" "$($R run --rm --network tc-rede alpine sh -c 'ping -c1 -W2 banco >/dev/null && echo acha' < /dev/null)" acha

# A conexão com o zelador cai: ele apaga o outro contêiner e depois sai sozinho.
exec 3<>/dev/tcp/127.0.0.1/$P; sleep 0.3; exec 3>&-
for i in $(seq 40); do [ "$($R ps -aq | wc -l)" = 0 ] && break; sleep 0.2; done; quero "o zelador limpa pelas etiquetas e some" "$($R ps -aq | wc -l)" 0; [ "$falhas" = 0 ] || $R logs zelador < /dev/null 2>&1 | tail -5
printf 'services: {a: {image: alpine, command: sleep 60, stop_grace_period: 0s, volumes: ["/var/run/docker.sock:/var/run/docker.sock"]}}\n' > cx-tc/compose.yaml
S=$(XDG_RUNTIME_DIR= $R compose -p tc -f cx-tc/compose.yaml up -d 2>&1 < /dev/null); case "$S" in *"precisa estar atendendo"*) echo "ok    sem ninguém atendendo, diz o que fazer";; *) quero "compose com o socket" "$($R compose -p tc exec -T a stat -c %F /var/run/docker.sock < /dev/null)" socket;; esac
$R compose -p tc down >/dev/null 2>&1 < /dev/null; $R network prune -f >/dev/null 2>&1; kill $W; rm -rf $C cx-tc; echo "FALHAS: $falhas"
