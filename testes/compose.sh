# Compose com contêineres de verdade (precisa de testes/imagens-registro.sh antes, que guarda a alpine).
# Cada rodada usa uma pasta nova em /var/tmp/ow-dock/compose.* e não apaga nenhuma.
T=$(mktemp -d /var/tmp/ow-dock/compose.XXXXXX) || exit 1
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=$T/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock
cp -a /var/tmp/ow-dock/semente "$T/casa"; mkdir -p "$T/Loja/site"; cd "$T/Loja" || exit 1; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
D="$R compose"; id(){ $D ps -aq "$1"; }

printf 'FROM alpine\nRUN echo pagina > /pagina\nCMD ["sh","-c","while true; do nc -l -p 80 < /pagina; done"]\n' > site/Dockerfile
printf 'SAUDACAO=oi\nPORTA=18080\n' > .env; echo segredo > senha.txt
cat > compose.yaml <<'FIM'
x-comum: &comum {image: alpine, stop_grace_period: 1s}
services:
  banco:
    <<: *comum
    command: sh -c 'sleep 1; touch /pronto; echo banco no ar; exec sleep 600'
    healthcheck: {test: test -f /pronto, interval: 1s, start_period: 20s}
    volumes: [dados:/dados, /anonimo]
    networks: [fundo]
  migra:
    <<: *comum
    command: [sh, -c, "echo migrado >> /dados/migra"]
    volumes: [dados:/dados]
    depends_on: {banco: {condition: service_healthy}}
    networks: [fundo]
  site:
    build: ./site
    stop_grace_period: 1s
    ports: ["127.0.0.1:${PORTA}:80"]
    environment: {SAUDACAO: "${SAUDACAO} $${x}", NUMERO: 1}
    volumes: [./pasta:/pasta]
    secrets: [senha]
    extra_hosts: [fora=1.2.3.4]
    depends_on: {migra: {condition: service_completed_successfully}}
    networks: {fundo: {aliases: [vitrine]}, frente: }
  extra: {<<: *comum, command: sleep 600, profiles: [mais]}
volumes: {dados: }
networks: {fundo: , frente: }
secrets: {senha: {file: senha.txt}}
FIM
$D config -q; quero "arquivo certo" "$?" 0
tem "config troca as variáveis" "$($D config)" "127.0.0.1:18080:80"
S=$($D up -d 2>&1); quero "up" "$?" 0; tem "conta o que fez" "$S" "loja-site-1 criado"
[ "$falhas" = 0 ] || echo "$S"
quero "nomes" "$($D ps | awk 'NR>1{print $1}' | xargs)" "loja-banco-1 loja-site-1"
tem "saúde no ps" "$($D ps banco)" "saudável"
quero "migração rodou" "$($D exec -T banco cat /dados/migra)" migrado
# O servidor atende uma conexão por vez e leva um instante para voltar.
for i in 1 2 3; do S=$(timeout 3 nc 127.0.0.1 18080 </dev/null | head -1); [ -n "$S" ] && break; sleep 0.3; done; quero "porta" "$S" pagina
quero "variáveis, segredo e hosts" "$($D exec -T site sh -c 'echo "$SAUDACAO|$NUMERO"; cat /run/secrets/senha; grep -c "1.2.3.4.*fora" /etc/hosts' | tr '\n' ' ')" 'oi ${x}|1 segredo 1 '
quero "acha pelo serviço, contêiner e apelido" "$($D exec -T banco sh -c 'for n in site loja-site-1 vitrine; do ping -c1 -W2 $n >/dev/null && printf "$n "; done')" "site loja-site-1 vitrine "
quero "duas redes" "$($D exec -T site ls /sys/class/net | xargs)" "eth0 eth1 lo"
quero "pasta criada" "$(ls -d pasta)" pasta
tem "logs com nome" "$($D logs)" "banco-1 | banco no ar"

A=$(id banco); B=$(id site); $D exec -T banco sh -c 'echo guardei > /anonimo/f'
$D up -d >/dev/null 2>&1; quero "sem mudança não recria" "$(id banco) $(id site)" "$A $B"
sed -i 's/NUMERO: 1/NUMERO: 2/' compose.yaml; $D up -d >/dev/null 2>&1; quero "só o que mudou" "$(id banco)" "$A"; [ "$(id site)" != "$B" ]; quero "o site é outro" "$?" 0
echo 'RUN echo nova > /pagina' >> site/Dockerfile; $D up -d --build >/dev/null 2>&1; quero "build de novo" "$($D exec -T site cat /pagina)" nova
$D up -d --force-recreate banco >/dev/null 2>&1; [ "$(id banco)" != "$A" ]; quero "forçado" "$?" 0; quero "e guarda o volume sem nome" "$($D exec -T banco cat /anonimo/f)" guardei

$D --profile mais up -d --scale extra=3 extra >/dev/null 2>&1; quero "três cópias" "$($D ps -q extra | wc -l)" 3
$D --profile mais up -d extra >/dev/null 2>&1; quero "volta para uma" "$($D ps extra | awk 'NR>1{print $1}')" loja-extra-1
quero "run" "$($D run --rm -T banco sh -c 'cat /dados/migra | tail -1; ping -c1 site >/dev/null && echo rede' 2>/dev/null | xargs)" "migrado rede"
$D run --rm -T banco sh -c 'exit 7' >/dev/null 2>&1; quero "código do run" "$?" 7
$D stop -t 0 >/dev/null 2>&1; quero "stop" "$($D ps -q | wc -l)" 0; $D start >/dev/null 2>&1; quero "start" "$($D ps -q banco site | wc -l)" 2
$D restart -t 0 site >/dev/null 2>&1; quero "restart" "$($D ps -q site | wc -l)" 1
tem "ls" "$($R compose ls)" "$T/Loja/compose.yaml"

cd "$T" || exit 1; $R compose -p loja down -t 0 >/dev/null 2>&1; quero "down sem o arquivo" "$?" 0
quero "saíram contêineres e redes" "$($R ps -aq | wc -l) $($R network ls -q | grep -c loja)" "0 0"
quero "os dados ficam" "$($R volume ls -q | grep -c loja_dados)" 1
$R compose -p loja down -v >/dev/null 2>&1; quero "com -v saem" "$($R volume ls -q | grep -c loja_dados)" 0
cd "$T/Loja" || exit 1

cat > falha.yaml <<'FIM'
name: falha
services:
  a: {image: alpine, command: sleep 60, healthcheck: {test: "false", interval: 1s, retries: 2}, stop_grace_period: 0s}
  b: {image: alpine, command: sleep 60, depends_on: {a: {condition: service_healthy}}}
FIM
S=$($D -f falha.yaml up -d 2>&1); quero "não sobe se quem ele espera falha" "$?" 1; tem "e diz o motivo" "$S" "a verificação de saúde falhou"
quero "b nem existe" "$($D -f falha.yaml ps -aq | wc -l)" 1
$D -f falha.yaml down >/dev/null 2>&1

cat > frente.yaml <<'FIM'
services:
  a: {image: alpine, command: 'sh -c "echo um; sleep 600"', stop_grace_period: 1s, domainname: x}
  b: {image: alpine, command: echo dois}
FIM
$D -p frente -f frente.yaml up >"$T/s" 2>"$T/e" & P=$!
for i in $(seq 50); do grep -q um "$T/s" && grep -q dois "$T/s" && break; sleep 0.2; done
kill -TERM $P; wait $P; quero "interromper para tudo" "$? $($D -p frente ps -q | wc -l)" "130 0"
tem "registros na tela" "$(cat "$T/s")" "a-1 | um"; tem "avisa o que não funciona" "$(cat "$T/e")" "domainname ainda não funciona"
sed -i '/^  b:/d' frente.yaml; tem "órfão" "$($D -p frente -f frente.yaml up -d --remove-orphans 2>&1)" "frente-b-1 removido"
$D -p frente down -t 0 >/dev/null 2>&1

api(){ echo "$1" | $R __desktop-api | tail -1; }
tem "aplicativo: sobe pelo arquivo" "$(api "{\"action\":\"compose_up\",\"file\":\"$T/Loja/frente.yaml\"}")" 'Projeto loja no ar\nAviso: '
tem "aplicativo: vê o projeto" "$(api '{"action":"snapshot"}')" '"project":"loja"'
tem "aplicativo: atualiza sem o arquivo" "$(api '{"action":"compose_up","project":"loja"}')" '"ok":true'
for a in stop start restart down; do tem "aplicativo: $a" "$(api "{\"action\":\"compose_$a\",\"project\":\"loja\"}")" '"ok":true'; done
tem "aplicativo: projeto que não existe" "$(api '{"action":"compose_stop","project":"nada"}')" "não tem contêineres"
quero "não sobra nada" "$($R ps -aq | wc -l) $($R volume ls -q | wc -l)" "0 0"
echo "FALHAS: $falhas (pasta desta rodada: $T)"
