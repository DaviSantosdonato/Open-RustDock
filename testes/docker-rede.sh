# Redes e portas do jeito do Docker (precisa de testes/imagens-registro.sh antes)
C=casa-dkr; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-dkr; cp -a semente $C; mkdir cx-dkr; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
pega(){ for i in 1 2 3 4 5 6 7 8; do curl -sm 2 "$1" && return; sleep 0.25; done; }
$R network create --label k=v n1 >/dev/null; $R network create n2 >/dev/null
SITE='printf "HTTP/1.0 200 OK\r\nContent-Length: 7\r\n\r\npagina\n" > /tmp/r; exec nc -lk -p 80 -e cat /tmp/r'
$R run -d --name web --network n1 --network-alias site -p 127.0.0.1::80 alpine sh -c "$SITE" >/dev/null
P=$($R port web 80); tem "porta escolhida sozinha" "$P" "127.0.0.1:"; quero "e responde" "$(pega $P)" pagina
quero "nome e apelido" "$($R run --rm --network n1 alpine sh -c 'wget -qO- web; wget -qO- site' | xargs)" "pagina pagina"
$R run -d --name cli --network n2 alpine sleep 60 >/dev/null; quero "outra rede não vê" "$($R exec cli timeout 1 wget -qO- web 2>/dev/null || echo nao)" nao
$R network connect --alias porta2 n2 web; quero "network connect ao vivo" "$($R exec cli wget -T 3 -qO- web)" pagina
quero "aparece nas duas" "$($R inspect -f '{{range $k, $v := .NetworkSettings.Networks}}{{$k}} {{end}}' web)" "n1 n2 "
$R network disconnect n2 web; quero "network disconnect" "$($R exec cli timeout 1 wget -qO- web 2>/dev/null || echo nao)" nao
quero "rede de outro contêiner" "$($R run --rm --network container:web alpine wget -T 3 -qO- 127.0.0.1)" pagina
quero "duas redes na criação" "$($R run --rm --network n1 --network n2 alpine sh -c 'ls /sys/class/net | grep -c eth')" 2
printf 'FROM alpine\nEXPOSE 80 81/udp\n' > cx-dkr/Dockerfile; $R build -t exposta cx-dkr >/dev/null 2>&1
$R run -d -P --name todas exposta sh -c "$SITE" >/dev/null; quero "-P" "$($R port todas | wc -l) $(pega $($R port todas 80 | sed 's/0.0.0.0/127.0.0.1/'))" "2 pagina"
quero "porta baixa sem root" "$($R run -d -u 1000 --cap-drop ALL --name baixa alpine nc -lk -p 80 -e true >/dev/null; sleep 0.5; $R inspect -f '{{.State.Running}}' baixa)" true
quero "network ls com filtro" "$($R network ls -q --filter label=k=v; $R network ls --format '{{.Name}}/{{.Driver}}' --filter name=n2)" "$(printf 'n1\nn2/bridge')"
tem "network inspect" "$($R network inspect n1)" '"Name": "web"'
$R rm -f web cli todas baixa >/dev/null; quero "network prune" "$($R network prune -f | sort | xargs)" "n1 n2"
# compose
cat > cx-dkr/compose.yaml <<'Y'
name: dkr
services:
  base: {image: alpine, command: "sleep 60", init: true, shm_size: 3m, cap_drop: [ALL], read_only: true, ulimits: {nofile: 77}, stop_grace_period: 1s}
  junto: {image: alpine, command: "sleep 60", network_mode: "service:base", pid: "service:base", sysctls: {}, stop_grace_period: 1s}
Y
S=$($R compose -f cx-dkr/compose.yaml up -d 2>&1); quero "compose sem avisos" "$? $(echo "$S" | grep -c aviso)" "0 0"
quero "compose aplica" "$($R compose -f cx-dkr/compose.yaml exec -T base sh -c 'ulimit -n; touch /a 2>/dev/null || echo travado; grep CapEff /proc/self/status' | awk '{print $NF}' | xargs)" "77 travado 0000000000000000"
quero "compose divide" "$($R compose -f cx-dkr/compose.yaml exec -T junto ps | grep -c 'sleep 60' | awk '{print ($1>1)}') $($R inspect -f '{{.HostConfig.NetworkMode}}' dkr-junto-1)" "1 container:$($R inspect -f '{{.Id}}' dkr-base-1)"
quero "compose não recria à toa" "$($R compose -f cx-dkr/compose.yaml up -d 2>&1 | grep -c 'já está no ar')" 2
$R compose -f cx-dkr/compose.yaml down >/dev/null 2>&1; quero "compose down" "$($R ps -aq | wc -l)" 0
# quem sai deixa o endereço para o próximo, que atende na hora (com um vizinho, a rede não esquece o antigo)
$R network create troca >/dev/null; $R run -d --name vizinho --network troca alpine sleep 60 >/dev/null; for n in 1 2 3; do $R run -d --rm --name troca$n --network troca -p 127.0.0.1:1809$n:80 alpine timeout 3 nc -lk -p 80 -e printf 'HTTP/1.0 200 OK\r\n\r\n%s' "$n" >/dev/null; sleep 0.3
[ $n = 1 ] && IPT=$($R exec troca1 hostname -i); quero "endereço reaproveitado $n" "$($R exec troca$n hostname -i) $(curl -sm 2 http://127.0.0.1:1809$n)" "$IPT $n"; while $R ps -q --filter name=troca$n | grep -q .; do sleep 0.1; done; done; $R rm -f vizinho >/dev/null
rm -rf $C cx-dkr; echo "FALHAS: $falhas"
