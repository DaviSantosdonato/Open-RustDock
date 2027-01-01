# Compose: include, watch, segredos escritos no projeto, ganchos e os comandos do dia a dia.
# Roda depois de testes/ciclo.sh e testes/imagens-registro.sh. Pasta nova a cada rodada, em /var/tmp/ow-dock/mais.*
T=$(mktemp -d /var/tmp/ow-dock/mais.XXXXXX) || exit 1
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=$T/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock
cp -a /var/tmp/ow-dock/semente "$T/casa"; mkdir -p "$T/app/banco" "$T/app/src/tmp"; cd "$T/app" || exit 1; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
c(){ $R compose "$@" < /dev/null; }
# Espera até 12 s um comando responder o que se quer.
logo(){ nome=$1 certo=$2; shift 2; for i in $(seq 60); do veio=$("$@" 2>/dev/null | tr '\n' ' '); [ "$veio" = "$certo " ] && break; sleep 0.2; done; quero "$nome" "$veio" "$certo "; }

echo 'NOTA=de-fora' > .env; printf 'NOTA=do-banco\nSO_LA=valor\n' > banco/.env; echo dado > banco/dado.txt
cat > banco/compose.yaml <<'FIM'
services:
  banco: {image: alpine, command: sleep 600, stop_grace_period: 0s, environment: {NOTA: "${NOTA}", SO_LA: "${SO_LA}"}, volumes: [./dado.txt:/dado.txt, guarda:/guarda, /solto]}
volumes: {guarda: }
FIM
cat > compose.yaml <<'FIM'
include: [banco/compose.yaml]
services:
  web:
    build: {context: ., dockerfile_inline: "FROM alpine\nCOPY receita /receita\n"}
    command: sh -c 'echo comecei; exec sleep 600'
    stop_grace_period: 0s
    links: [banco:bd]
    cpu_quota: 50000
    logging: {driver: json-file, options: {max-size: 2k, max-file: "3"}}
    post_start: [{command: sh -c 'echo gancho > /gancho; echo falei'}]
    pre_stop: [{command: sh -c 'echo tchau >> /guarda/fim'}]
    volumes_from: [banco]
    secrets: [chave, {source: chave, target: /outra, mode: 0400, uid: "7"}]
    configs: [{source: ajuste, target: /etc/ajuste}]
    develop:
      watch:
        - {action: sync, path: src, target: /app, ignore: [tmp/], initial_sync: true}
        - {action: sync+restart, path: ajuste.conf, target: /etc/ajuste.conf}
        - {action: rebuild, path: receita}
  fim: {image: alpine, command: sh -c 'sleep 2; exit 5', profiles: [prova]}
secrets: {chave: {environment: CHAVE}}
configs: {ajuste: {content: "cor: ${NOTA}\n"}}
FIM
echo um > src/a; echo x > src/tmp/lixo; echo v1 > receita; echo c1 > ajuste.conf; export CHAVE=abre
c config -q; quero "arquivo certo e sem avisos" "$? $(c config -q 2>&1 | wc -l)" "0 0"
tem "config em JSON" "$(c config --format json)" '"banco": {'
S=$(c create 2>&1); quero "create" "$?" 0; quero "não liga" "$(c ps -q | wc -l) $(c ps -aq | wc -l)" "0 2"
S=$(c up -d 2>&1); quero "up" "$?" 0; tem "mostra o que o gancho disse" "$S" "falei"
quero "include: .env de fora vale mais, e o de lá completa" "$(c exec -T banco sh -c 'echo $NOTA $SO_LA; cat /dado.txt' | xargs)" "de-fora valor dado"
quero "segredo de variável" "$(c exec -T web cat /run/secrets/chave)" abre
quero "dono e permissão" "$(c exec -T web stat -c '%u %a' /outra)" "7 400"
quero "configuração escrita no arquivo" "$(c exec -T web cat /etc/ajuste)" "cor: de-fora"
quero "gancho de início" "$(c exec -T web cat /gancho)" gancho
quero "volumes do outro e apelido do link" "$(c exec -T web sh -c 'test -d /solto && test -f /dado.txt && ping -c1 -W2 bd >/dev/null && echo tudo')" tudo
quero "cpu_quota" "$(c exec -T web cat /sys/fs/cgroup/cpu.max 2>/dev/null | cut -d' ' -f1)" 50000
A=$(c ps -q web); c up -d >/dev/null 2>&1; quero "de novo não recria" "$(c ps -q web)" "$A"
c exec -T web sh -c 'i=0; while [ $i -lt 400 ]; do echo "linha $i de um programa falador"; i=$((i+1)); done > /proc/1/fd/1'; sleep 0.5
P=$RUSTDOCK_HOME/containers/$A; quero "registro com limite" "$(ls "$P" | grep -c 'log')" 3; tem "e o fim está lá" "$(c logs -n 1 web)" "linha 399"

tem "ps em JSON" "$(c ps --format json web)" '"Service":"web"'; quero "ps --services" "$(c ps --services | xargs)" "banco web"
quero "images" "$(c images -q | wc -l)" 2; quero "volumes" "$(c volumes -q | grep -cx app_guarda)" 1
tem "top" "$(c top web)" "sleep 600"; tem "stats" "$(c stats --no-stream web)" "app-web-1"
echo ida > ida; c cp ida web:/ida; quero "cp para dentro" "$(c exec -T web cat /ida)" ida; c cp web:/ida volta; quero "cp para fora" "$(cat volta)" ida
c pause banco >/dev/null; tem "pause" "$(c ps banco)" "pausado"; c unpause banco >/dev/null; quero "unpause" "$(c exec -T banco echo solto)" solto
c scale web=2 >/dev/null 2>&1; quero "scale" "$(c ps -q web | wc -l)" 2; c scale web=1 >/dev/null 2>&1; quero "volta para um" "$(c ps -q web)" "$A"
quero "run com opções" "$(c run --rm -T --no-deps -w /tmp -u 7 -v "$T/app:/fora" --entrypoint sh web -c 'pwd; id -u; cat /fora/ida' 2>/dev/null | xargs)" "/tmp 7 ida"
c --profile prova up --exit-code-from fim fim >/dev/null 2>&1; quero "código de um serviço" "$? $(c ps -q fim | wc -l)" "5 0"
c kill banco >/dev/null; sleep 0.3; quero "kill" "$(c ps -q banco | wc -l)" 0; c rm -f banco fim >/dev/null 2>&1; quero "rm" "$(c ps -aq | wc -l)" 1; c up -d >/dev/null 2>&1

$R compose watch >"$T/olho" 2>&1 < /dev/null & O=$!
dentro(){ c exec -T web cat "$1"; }
logo "watch: leva tudo no começo" um dentro /app/a
quero "watch: respeita o ignore" "$(c exec -T web ls /app | xargs)" a
for i in $(seq 40); do grep -q "de olho" "$T/olho" && break; sleep 0.2; done
echo dois > src/a; mkdir -p src/n; echo novo > src/n/b; logo "watch: arquivo mudado" dois dentro /app/a; logo "watch: arquivo novo" novo dentro /app/n/b
rm src/n/b; logo "watch: arquivo apagado" 0 sh -c "$R compose exec -T web ls /app/n < /dev/null | wc -l"
echo c2 > ajuste.conf; logo "watch: copia e reinicia" c2 dentro /etc/ajuste.conf; quero "o contêiner é o mesmo" "$(c ps -q web)" "$A"
echo v2 > receita; logo "watch: constrói de novo" v2 dentro /receita; [ "$(c ps -q web)" != "$A" ]; quero "e troca o contêiner" "$?" 0
kill -TERM $O; wait $O; quero "watch: sai e deixa rodando" "$? $(c ps -q | wc -l)" "0 2"; [ "$falhas" = 0 ] || cat "$T/olho"

c stop web >/dev/null 2>&1; tem "gancho antes de parar" "$(c exec -T banco cat /guarda/fim)" tchau

$R compose up --watch >"$T/tela" 2>&1 < /dev/null & O=$!
for i in $(seq 40); do grep -q "de olho" "$T/tela" && break; sleep 0.2; done
echo v3 > receita; logo "up --watch: constrói de novo" v3 dentro /receita; for i in $(seq 20); do [ "$(grep -c '| comecei' "$T/tela")" -ge 2 ] && break; sleep 0.2; done
tem "e segue os registros do novo" "$(grep -c '| comecei' "$T/tela")" 2; kill -TERM $O; wait $O; quero "interromper para tudo" "$? $(c ps -q | wc -l)" "130 0"

if [ -x /var/tmp/ow-dock/docker-cli/docker ]; then
  export DOCKER_CONFIG=$T/cfg; mkdir -p "$T/cfg/cli-plugins"; ln -s /var/tmp/ow-dock/docker-cli/plugins/docker-* "$T/cfg/cli-plugins/"
  $R serve --socket "$T/s" >/dev/null 2>&1 < /dev/null & W=$!; sleep 1
  d(){ /var/tmp/ow-dock/docker-cli/docker -H "unix://$T/s" compose "$@" < /dev/null; }; la(){ d exec -T web cat "$1"; }
  S=$(d up -d --build 2>&1); quero "Docker oficial: up" "$?" 0; [ "$falhas" = 0 ] || echo "$S" | tail -5
  quero "Docker oficial: segredo e include" "$(la /run/secrets/chave) $(d exec -T banco sh -c 'echo $SO_LA')" "abre valor"
  # O plugin direto, para o sinal chegar nele.
  DOCKER_HOST="unix://$T/s" "$T/cfg/cli-plugins/docker-compose" watch --no-up >"$T/olho2" 2>&1 < /dev/null & O=$!
  for i in $(seq 40); do grep -qi "watch enabled" "$T/olho2" && break; sleep 0.2; done; sleep 1
  echo tres > src/a; logo "Docker oficial: watch copia" tres la /app/a
  echo c3 > ajuste.conf; logo "Docker oficial: watch reinicia" c3 la /etc/ajuste.conf
  kill -TERM $O; wait $O 2>/dev/null; [ "$falhas" = 0 ] || tail -15 "$T/olho2"; d down -v -t 0 >/dev/null 2>&1; kill $W
fi

printf 'include: [longe.yaml]\nservices: {a: {image: alpine}}\n' > erro.yaml; tem "include que não existe" "$(c -f erro.yaml config 2>&1)" "longe.yaml"
printf 'include: ["https://x/y.yaml"]\nservices: {a: {image: alpine}}\n' > erro.yaml; tem "include de fora" "$(c -f erro.yaml config 2>&1)" "deste computador"
c down -v >/dev/null 2>&1; quero "não sobra nada" "$($R ps -aq | wc -l) $($R volume ls -q | wc -l) $($R network ls -q | grep -c app)" "0 0 0"
echo "FALHAS: $falhas (pasta desta rodada: $T)"
