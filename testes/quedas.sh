# Disco cheio, programas mortos no meio e arquivos estragados. Roda sozinho.
C=casa-qd; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
umount $C 2>/dev/null; rm -rf $C cx-qd; cp -a semente $C; mkdir cx-qd; T=$PWD/cx-qd; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
limpa(){ kill $W 2>/dev/null; $R rm -f $($R ps -aq) >/dev/null 2>&1; $R network prune -f >/dev/null 2>&1; }; trap limpa EXIT
# Os Linux do WSL dividem a rede: o que já estava aqui é de outro motor.
CABOS=$(ip -o link | grep -c rdv); sobras(){ echo "$(($(ip -o link | grep -c rdv) - CABOS)) $(pgrep -fc 'sleep 77[7]')"; }
# o atendente cai, os contêineres não
$R serve --socket $T/s >/dev/null 2>&1 & W=$!; sleep 1; for i in 1 2 3; do $R run -d --name v$i -p 127.0.0.1:1888$i:80 alpine sh -c "while :; do echo -e 'HTTP/1.0 200 OK\n\nvivo' | nc -l -p 80; done" >/dev/null; done
kill -9 $W; wait $W 2>/dev/null; sleep 0.3; quero "sem o atendente, seguem no ar" "$($R ps -q | wc -l) $(curl -sm 3 http://127.0.0.1:18882)" "3 vivo"
$R serve --socket $T/s >/dev/null 2>&1 & W=$!; sleep 1; quero "o novo atendente acha todos" "$(curl -s --unix-socket $T/s http://d/containers/json | grep -o '"State":"running"' | wc -l)" 3
curl -s -X POST --unix-socket $T/s 'http://d/containers/v1/stop?t=0'; quero "e manda neles" "$($R ps -q | wc -l)" 2
# comandos mortos em qualquer instante
for i in $(seq 1 40); do $R run -d --name m$i --network bridge alpine sleep 777 >/dev/null 2>&1 & p=$!; sleep 0.0$((i%10)); kill -9 $p 2>/dev/null; wait $p 2>/dev/null; done; sleep 1.5
quero "a lista abre" "$($R ps -a >/dev/null 2>&1; echo $?)" 0; meio=$($R ps -a --filter status=created -q | wc -l); echo "      $($R ps -q | wc -l) no ar, $meio só criados"
quero "os só criados ligam" "$($R ps -a --filter status=created -q | xargs -r $R start 2>&1 | grep -c erro)" 0
$R rm -f $($R ps -aq) >/dev/null; sleep 0.3; quero "nada solto" "$(sobras)" "0 0"
# supervisores mortos em massa
for i in $(seq 1 12); do $R run -d --name s$i --restart always alpine sleep 777 >/dev/null; done; pkill -9 -f __supervise; sleep 0.7; quero "percebe os doze" "$($R ps -q | wc -l) $(pgrep -fc 'sleep 77[7]')" "0 0"
quero "e religa os doze" "$($R start $($R ps -aq) 2>&1 | grep -c erro) $($R ps -q | wc -l)" "0 12"; $R rm -f $($R ps -aq) >/dev/null; quero "sem cabo esquecido" "$(sobras)" "0 0"
# importação morta no meio
$R save -o $T/a.tar alpine; export RUSTDOCK_HOME=$T/nova; for i in $(seq 1 25); do timeout -s KILL 0.$(printf %02d $((i*2))) $R load -i $T/a.tar >/dev/null 2>&1; $R images >/dev/null 2>&1 || echo "FALHA images $i"; done
$R load -i $T/a.tar >/dev/null; quero "importa depois de 25 quedas" "$($R run --rm alpine cat /etc/alpine-release | wc -l)" 1
# um cadastro estragado não derruba os outros
$R create --name bom alpine true >/dev/null; $R create --name ruim alpine true >/dev/null; I=$($R inspect -f '{{.Id}}' ruim); echo '{' > $RUSTDOCK_HOME/containers/$I/config.json
quero "os outros seguem" "$($R start -a bom >/dev/null 2>&1; echo $?)" 0; tem "e o estragado aparece" "$($R ps -a 2>&1)" "${I:0:12} está estragado"; quero "e pode ser removido" "$($R rm -f ${I:0:12} >/dev/null 2>&1; ls $RUSTDOCK_HOME/containers | grep -c $I)" 0
$R rm bom >/dev/null 2>&1
# disco cheio
export RUSTDOCK_HOME=$T/cheio; mkdir $RUSTDOCK_HOME; mount -t tmpfs -o size=$(( $(du -sm semente | cut -f1) + 25 ))m x $RUSTDOCK_HOME; cp -a semente/. $RUSTDOCK_HOME/
$R run -d --name vizinho alpine sleep 777 >/dev/null; $R run --name guloso alpine sh -c 'dd if=/dev/zero of=/x bs=1M' >/dev/null 2>&1; quero "enche e o vizinho segue" "$($R exec vizinho echo oi)" oi
dd if=/dev/zero of=$RUSTDOCK_HOME/resto bs=4k 2>/dev/null; S=$($R run --rm alpine true 2>&1); quero "erro claro, sem quebrar" "$? $(echo "$S" | grep -ciE 'space|espaço') $(echo "$S" | grep -c panicked)" "1 1 0"
quero "dá para parar e apagar com o disco cheio" "$($R stop -t 0 vizinho >/dev/null 2>&1; echo $?) $($R rm guloso >/dev/null 2>&1; echo $?)" "0 0"
rm $RUSTDOCK_HOME/resto; quero "volta ao normal" "$($R ps -aq | wc -l) $($R start vizinho >/dev/null 2>&1; $R exec vizinho echo oi)" "1 oi"; $R rm -f vizinho >/dev/null
umount $RUSTDOCK_HOME; export RUSTDOCK_HOME=/var/tmp/ow-dock/$C; limpa; trap - EXIT; quero "sem sobras" "$(sobras)" "0 0"; rm -rf $C cx-qd; echo "FALHAS: $falhas"
