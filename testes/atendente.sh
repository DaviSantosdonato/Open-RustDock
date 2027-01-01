# Quem atende em /run/rustdock.sock com o aplicativo aberto, fechado e atualizado (precisa de testes/imagens-registro.sh antes; não roda se já houver alguém atendendo)
C=casa-at; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; cd /var/tmp/ow-dock || exit 1; S=/run/rustdock.sock
curl -s --unix-socket $S http://x/_ping >/dev/null && { echo "já há alguém atendendo aqui"; exit 1; }
rm -rf $C; cp -a semente $C; mkdir $C/bin; R=$PWD/$C/bin/rustdock; cp src/target/debug/rustdock $R; falhas=0; rm -f $S $S.vez
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
atende(){ curl -s -m 2 --unix-socket $S http://x/_ping || echo nada; }
dentro(){ P=$($R inspect -f '{{.State.Pid}}' c); curl -s -m 3 --unix-socket /proc/$P/root/run/docker.sock http://x/_ping || curl -s -m 3 --unix-socket /proc/$P/root/var/run/docker.sock http://x/_ping || echo nada; }
abre(){ mkfifo $C/$1; $R serve --while-stdin < $C/$1 >/dev/null 2>&1 & eval "$1=$!"; case $1 in a) exec 7>$C/a;; b) exec 8>$C/b;; esac; }
$R run -d --name c -v /var/run/docker.sock:/var/run/docker.sock --network none alpine sleep 300 >/dev/null 2>&1; quero "sem ninguém, o contêiner chama um atendente" "$? $(dentro)" "0 OK"
D=$(pgrep -f 'serve --while-needed'); I=$(stat -c %i $S); quero "só um, e só o dono usa" "$(echo $D | wc -w) $(stat -c %a $S)" "1 600"
quero "outro igual não entra" "$($R serve --while-needed >/dev/null 2>&1; echo $?)" 1
abre a; sleep 1; quero "o aplicativo abre e espera" "$(kill -0 $a && echo vivo) $(atende) $(dentro)" "vivo OK OK"
exec 7>&-; sleep 1; quero "o aplicativo fecha e nada muda" "$(kill -0 $a 2>/dev/null && echo vivo) $(dentro) $(stat -c %i $S)" " OK $I"
$R exec c true; cp $R $C/novo && $R __engine-replace < $C/novo; sleep 3.5; quero "o motor é trocado: mesmo processo e mesmo socket" "$(pgrep -f 'serve --while-needed') $(readlink /proc/$D/exe) $(dentro) $(stat -c %i $S)" "$D $R OK $I"
$R rm -f c >/dev/null; sleep 9; quero "ninguém precisa: vai embora" "$(kill -0 $D 2>/dev/null && echo vivo) $(atende)" " nada"
abre b; sleep 1; quero "com o aplicativo aberto, ele atende" "$(atende)" OK
$R run -d --name c -v /var/run/docker.sock:/var/run/docker.sock --network none alpine sleep 300 >/dev/null 8>&-; I=$(stat -c %i $S)
exec 8>&-; sleep 8; quero "o aplicativo fecha com um contêiner usando: continua" "$(kill -0 $b && echo vivo) $(dentro) $(stat -c %i $S)" "vivo OK $I"
kill -9 $b; sleep 0.3; $R restart -t 0 c >/dev/null; quero "o atendente morre: ligar o contêiner chama outro" "$(dentro)" OK
timeout 3 $R serve > $C/log 2>&1 & sleep 1; quero "o serviço espera a vez" "$(grep -c 'assume quando ele sair' $C/log) $(dentro)" "1 OK"; wait $!
$R rm -f c >/dev/null; sleep 9; quero "não sobra ninguém" "$(atende) $(pgrep -fc "$C/bin/rustdock|serve --while")" "nada 0"
rm -rf $C; rm -f $S $S.vez $S.aplicativo; echo "FALHAS: $falhas"
