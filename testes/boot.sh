# Religar quando o computador liga. O desligamento é imitado: matamos quem cuida de cada contêiner e tiramos a marca desta partida (precisa de testes/imagens-registro.sh antes)
C=casa-boot; export RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-boot; cp -a semente $C; mkdir cx-boot; falhas=0; ANTES=$(find /sys/fs/cgroup/rustdock -mindepth 1 -type d 2>/dev/null | wc -l); N="--network none"
MARCA=/run/rustdock-$(printf %s "$RUSTDOCK_HOME" | sha256sum | cut -c1-12).boot; rm -f $MARCA
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
ligados(){ $R ps --format '{{.Names}}' | sort | xargs; }
liga(){ $R serve --socket cx-boot/s > cx-boot/log 2>&1 & SRV=$!; sleep ${1:-1.5}; }
desliga(){ kill $SRV; wait $SRV 2>/dev/null; for i in $($R ps -q --no-trunc); do pkill -9 -f "__supervise $i"; done; sleep 0.5; rm -f $MARCA; }
quem(){ $R run -d $N --name $1 "${@:2}" >/dev/null; }
liga 0.5; quero "a marca desta partida" "$(ls $MARCA)" "$MARCA"
quem sempre --restart always alpine sleep 300; quem sempre-parado --restart always alpine sleep 300
quem menos --restart unless-stopped alpine sleep 300; quem menos-parado --restart unless-stopped alpine sleep 300
quem falha --restart on-failure alpine sleep 300; quem acabou --restart on-failure alpine true
quem nunca alpine sleep 300; quem some --rm alpine sleep 300; quem junto --restart always --pid container:sempre alpine sleep 300
$R create $N --name criado --restart always alpine sleep 300 >/dev/null; $R stop -t 0 sempre-parado menos-parado >/dev/null
desliga; quero "tudo desligou" "$(ligados)" ""
liga; quero "voltaram os certos" "$(ligados)" "falha junto menos sempre sempre-parado"
quero "o --rm sumiu" "$($R ps -aq -f name=^some\$ | wc -l)" 0; quero "o servidor contou" "$(grep -c '^religado: ' cx-boot/log)" 5
$R stop -t 0 sempre >/dev/null; kill $SRV; wait $SRV 2>/dev/null; quero "sem o serviço, continuam" "$(ligados)" "falha junto menos sempre-parado"
liga 0.7; quero "na mesma partida não religa" "$(ligados)" "falha junto menos sempre-parado"
kill $SRV; wait $SRV 2>/dev/null; for i in $($R ps -aq); do $R rm -f $i >/dev/null; done; quero "nada sobra" "$(find /sys/fs/cgroup/rustdock -mindepth 1 -type d | wc -l)" "$ANTES"; rm -rf $C cx-boot $MARCA; echo "FALHAS: $falhas"
