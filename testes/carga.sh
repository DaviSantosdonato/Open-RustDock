# Muitos contêineres de uma vez: tempo, memória e sobras. Roda sozinho: bash carga.sh [quantos] [motor]
N=${1:-100}; C=casa-cg; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=${2:-/var/tmp/ow-dock/src/target/debug/rustdock}; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-cg; cp -a semente $C; mkdir cx-cg; falhas=0; T=$PWD/cx-cg; GRUPOS=$(find /sys/fs/cgroup -name '*rustdock*' -type d 2>/dev/null | grep -vx /sys/fs/cgroup/rustdock | wc -l); CABOS=$(ip -o link | grep -c rdv) # os de outro motor no mesmo WSL
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
mede(){ local t=$1 a=$(date +%s%N); shift; "$@"; echo "      $t: $(( ($(date +%s%N)-a)/1000000 )) ms"; }
varios(){ seq 1 $N | xargs -P 16 -I% sh -c "$1" 2>>$T/erros; }
export R; limpa(){ kill $W 2>/dev/null; $R rm -f $($R ps -aq) >/dev/null 2>&1; $R network prune -f >/dev/null 2>&1; }; trap limpa EXIT
$R serve --socket $T/s >$T/serve 2>&1 & W=$!; sleep 1; api(){ curl -s --unix-socket $T/s "http://d$1"; }
livre(){ awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo; }; antes=$(livre)
$R network create carga >/dev/null
mede "ligar 1" sh -c '$R run -d --name um --network carga alpine sleep 600 >/dev/null'
mede "ligar $N, 16 por vez" varios '$R run -d --name c% --network carga alpine sleep 600 >/dev/null'
quero "todos no ar" "$($R ps -q | wc -l)" $((N+1)); quero "endereços sem repetir" "$($R ps -q | xargs $R inspect -f '{{.NetworkSettings.Networks.carga.IPAddress}}' | sort | uniq -d | wc -l)" 0
echo "      memória por contêiner: $(( (antes-$(livre))*1024/(N+1) )) KB; quem cuida: $(ps -eo rss,args | awk '/[_]_supervise/{s+=$1;n++} END{print n+0" processos, "int(s/(n?n:1))" KB cada"}')"
mede "ligar mais 1" sh -c '$R run -d --name mais --network carga alpine sleep 600 >/dev/null'
mede "ps" sh -c '$R ps >/dev/null'
mede "lista pela API" api /containers/json -o /dev/null >$T/l; tail -1 $T/l | grep ' ms'
quero "vizinho do outro lado" "$($R exec c1 ping -c 1 -W 1 c$N >/dev/null 2>&1 && echo sim)" sim
mede "exec em $N" varios '$R exec c% true'
mede "200 pedidos à API" sh -c "seq 200 | xargs -P 16 -I% curl -s -o /dev/null --unix-socket $T/s http://d/containers/c1/json"
mede "stats de todos" sh -c '$R stats --no-stream >/dev/null'
mede "desligar $N" varios '$R stop -t 0 c% >/dev/null'
mede "remover $N" varios '$R rm c% >/dev/null'
quero "sobraram só dois" "$($R ps -aq | wc -l)" 2
quero "sem erros" "$(sort $T/erros | uniq -c | head -5)" ""
quero "motor vivo e enxuto" "$(kill -0 $W && awk '/VmRSS/{print ($2<60000)}' /proc/$W/status)" 1; echo "      motor: $(awk '/VmRSS/{print $2}' /proc/$W/status) KB, $(ls /proc/$W/fd | wc -l) arquivos abertos"
limpa; trap - EXIT; sleep 0.5; quero "sem sobras" "$(($(ip -o link | grep -c rdv) - CABOS)) $(($(find /sys/fs/cgroup -name '*rustdock*' -type d 2>/dev/null | grep -vx /sys/fs/cgroup/rustdock | wc -l) - GRUPOS))" "0 0"
rm -rf $C cx-cg; echo "FALHAS: $falhas"
