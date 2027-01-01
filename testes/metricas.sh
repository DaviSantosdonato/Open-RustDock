# As medidas do Prometheus, no socket e na rede
C=casa-me; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-me; cp -a semente $C; mkdir cx-me; T=$PWD/cx-me; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
$R serve --socket $T/s --metrics 127.0.0.1:19323 >$T/fora 2>&1 & W=$!; trap 'kill $W; $R rm -f $($R ps -aq) >/dev/null 2>&1' EXIT; sleep 1; M="curl -sm 5 http://127.0.0.1:19323/metrics"
$R run -d --name gasta -m 64m alpine sh -c 'while :; do :; done' >/dev/null; $R create --name parado alpine true >/dev/null; $R run --name saiu alpine sh -c 'exit 7'; sleep 1; $M > $T/m
v(){ awk -v m="$1" -v n="name=\"$2\"" 'index($0,m"{")==1 && index($0,n){print $NF; exit}' $T/m; }
quero "estados" "$(grep -E '^rustdock_containers\{' $T/m | awk '{print $2}' | xargs)" "1 1 0 0 1"
quero "CPU anda" "$(v container_cpu_usage_seconds_total gasta | awk '{print ($1>0.5)}')" 1; quero "limite de memória" "$(v container_spec_memory_limit_bytes gasta)" 67108864
quero "memória e rede" "$(v container_memory_working_set_bytes gasta | awk '{print ($1>10000)}') $(grep -c 'container_network_receive_bytes_total{.*interface="eth0"' $T/m)" "1 1"
quero "código de saída" "$(v rustdock_container_exit_code saiu)" 7; quero "parado não tem CPU" "$(v container_cpu_usage_seconds_total parado)" ""
quero "cada nome explicado uma vez" "$(grep '^# TYPE' $T/m | sort | uniq -d | wc -l) $(awk '/^#/{print $3;next}{sub(/[{ ].*/,"");print}' $T/m | uniq | sort | uniq -d | wc -l)" "0 0"
curl -s --unix-socket $T/s http://d/metrics > $T/m; quero "também no socket" "$(v rustdock_container_up gasta)" 1
quero "só as medidas" "$(for p in /containers/json /v1.47/info /metricsx; do curl -s -o /dev/null -w '%{http_code} ' http://127.0.0.1:19323$p; done; curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:19323/metrics)" "404 404 404 404"
for i in $(seq 8); do (exec 3<>/dev/tcp/127.0.0.1/19323; sleep 6) & done; sleep 0.5; $R ps >/dev/null; quero "conexões presas não param o motor" "$(curl -sm 2 --unix-socket $T/s http://d/_ping)" OK; sleep 5.5; quero "e as medidas voltam" "$($M | grep -c '^rustdock_info')" 1
quero "endereço ruim" "$(RUSTDOCK_METRICS=x timeout 5 $R serve --socket $T/s2 2>&1 | grep -c 'não é um endereço')" 1
if [ -n "$PROMTOOL" ]; then $M | $PROMTOOL check metrics; quero "promtool" $? 0; fi
kill $W; $R rm -f $($R ps -aq) >/dev/null; trap - EXIT; rm -rf $C cx-me; echo "FALHAS: $falhas"
