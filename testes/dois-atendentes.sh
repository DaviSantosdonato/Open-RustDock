# Dois atendentes na mesma pasta de dados, cada um em um socket: só um cuida do
# cluster, do Hub e do time, e o outro assume se ele cair.
cd /var/tmp/ow-dock || exit 1; export RUSTDOCK_KEY_DIR=$PWD/cofres RUSTDOCK_HOME=$PWD/casa-da; R=$PWD/src/target/debug/rustdock; falhas=0
rm -rf /var/tmp/ow-dock/casa-da /var/tmp/ow-dock/cx-da; mkdir -p cx-da; cp -a semente casa-da
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
ate(){ for _ in $(seq 120); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
liga(){ $R serve --socket cx-da/$1 >cx-da/$1.txt 2>&1 < /dev/null & }
limpa(){ $R kube off >/dev/null 2>&1; $R hub off >/dev/null 2>&1; kill $A $B $C 2>/dev/null; }; trap limpa EXIT
dono(){ ss -ltnp | grep '127.0.0.1:7451 ' | grep -o 'pid=[0-9]*' | cut -d= -f2; }
liga a; A=$!; liga b; B=$!; sleep 1.5
for n in 1 2 3 4; do quero "liga $n" "$($R kube on --porta 7451 --rede 10.252.0.0/16 --servicos 10.93.0.0/16 2>&1 < /dev/null | head -1)" "Kubernetes ligado em https://127.0.0.1:7451"; [ $n = 4 ] || quero "desliga $n" "$($R kube off 2>&1 | grep -c desligado)" 1; done
quero "o Hub também liga" "$($R hub on --porta 5093 2>&1 | grep -c 'localhost:5093')" 1
ate "o nó fica pronto" '$R kube get nodes 2>/dev/null | grep -c " Ready "' 1
D=$(dono); [ "$D" = $A ] && O=$B || O=$A; kill -9 $D; wait $D 2>/dev/null
ate "um cai, o outro assume" dono $O; ate "com o mesmo cluster" '$R kube get nodes 2>/dev/null | grep -c " Ready "' 1
ate "e com o Hub" 'curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:5093/v2/' 200
liga c; C=$!; sleep 1; quero "quem chega depois não atrapalha" "$(dono) $($R kube status | head -1)" "$O Kubernetes: ligado"
echo "FALHAS: $falhas"
