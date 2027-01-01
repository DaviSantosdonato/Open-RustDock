# Vários gerentes: quem manda cai, perde o cabo, volta ou vai embora, e o
# cluster continua. Cada servidor é uma rede separada dentro deste Linux, com
# motor e dados próprios. PARTE=1 são as quedas; PARTE=3, quedas em série; PARTE=2, o cabo
# e as saídas, que desmontam o cluster e por isso ficam no fim.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf casa-sg0 casa-sg1 casa-sg2 casa-sg3 cx-sg; for i in 0 1 2 3; do cp -a semente casa-sg$i; mkdir -p cx-sg/s$i; done; falhas=0; PARTE=${PARTE:-123}
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
ate(){ for _ in $(seq ${V:-80}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
em(){ local n=$1; shift; RUSTDOCK_HOME=$PWD/casa-sg$n nsenter --net=/run/netns/ow-sg$n "$@"; }
k(){ local n=$1; shift; em $n timeout 25 $R kube "$@" 2>&1 < /dev/null; }
fora(){ for i in 0 1 2 3; do ip netns del ow-sg$i 2>/dev/null; done; ip link del ow-sg 2>/dev/null; }
limpa(){ for i in 3 2 1 0; do em $i timeout 20 $R kube off >/dev/null 2>&1 & done; wait $!; sleep 3; kill $W0 $W1 $W2 $W3 2>/dev/null; fora; }; trap limpa EXIT; fora
liga(){ em $1 $R serve --socket cx-sg/s$1/x >>cx-sg/serve$1.txt 2>&1 < /dev/null & eval W$1=$!; }
mata(){ eval "kill -9 \$W$1; wait \$W$1" 2>/dev/null; }
ip link add ow-sg type bridge; ip addr add 10.79.0.1/24 dev ow-sg; ip link set ow-sg up
for i in 0 1 2 3; do ip netns add ow-sg$i; ip link add ow-sgc$i master ow-sg type veth peer name eth0 netns ow-sg$i; ip link set ow-sgc$i up; ip -n ow-sg$i addr add 10.79.0.1$i/24 dev eth0; ip -n ow-sg$i link set eth0 up; ip -n ow-sg$i link set lo up; ip -n ow-sg$i route add default via 10.79.0.1; liga $i; done; sleep 1
entra(){ local n=$1 de=$2; shift 2; em $n $(k $de invite "$@" | sed -n "s|^ *rustdock |$R |p") --nome loja-$n 2>&1 < /dev/null; }
# Quem manda, pelo que o servidor $1 sabe: o número dele.
manda(){ k $1 status | sed -n 's/.*(10.79.0.1\([0-3]\):6444): no comando/\1/p'; }
outro(){ for i in 0 1 2; do [ $i != "$1" ] && { echo $i; return; }; done; }
prontos(){ k $1 status | grep -c "pronto para assumir\|no comando"; }

tem "liga" "$(k 0 on)" "https://127.0.0.1:6443"
cat > cx-sg/a.yaml <<'Y'
apiVersion: v1
kind: Secret
metadata: {name: senha}
stringData: {valor: girafa-amarela}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 4
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      terminationGracePeriodSeconds: 0
      containers: [{name: c, image: alpine, imagePullPolicy: IfNotPresent, env: [{name: ONDE, valueFrom: {fieldRef: {fieldPath: spec.nodeName}}}], command: [sh, -c, 'exec nc -lk -p 8080 -e sh -c "read x; echo -e \"HTTP/1.0 200 OK\r\n\r\n$ONDE\""']}]
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {type: NodePort, selector: {app: web}, ports: [{port: 80, targetPort: 8080, nodePort: 30879}]}
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: site}
spec: {rules: [{host: site.teste, http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: web, port: {number: 80}}}}]}}]}
Y
tem "guarda algo antes" "$(k 0 apply -f cx-sg/a.yaml)" "secrets/senha criado"
tem "vira o primeiro de vários, com um convite" "$(entra 1 0 --gerente --endereco 10.79.0.10)" "um dos gerentes"
tem "com dois, o segundo é só cópia" "$(sleep 2; k 0 status)" "cópia, sem voto"
tem "o terceiro entra" "$(entra 2 0 --gerente --endereco 10.79.0.10)" "um dos gerentes"
ate "os três votam" 'prontos 0' 3
tem "o quarto é um servidor comum, e entra por quem não manda" "$(entra 3 1 --endereco 10.79.0.11)" "como loja-3"
ate "os quatro prontos" 'k 2 get nodes | grep -c " Ready "' 4
# De novo, agora que há onde espalhar.
k 1 delete deploy web >/dev/null; ate "sai tudo" 'k 1 get pods | grep -c web' 0; k 2 apply -f cx-sg/a.yaml >/dev/null; ate "tudo no ar" 'k 1 get pods | grep -c "1/1 *Running"' 4
quero "o de antes continua guardado" "$(k 2 get secret senha | grep -c senha)" 1
ate "o kubectl de cada um fala com o mesmo cluster" "for i in 0 1 2; do k \$i get deploy web | tail -1 | tr -s ' ' | cut -d' ' -f1,2; done | sort | uniq -c | tr -s ' '" " 3 web 4/4"
tem "o servidor comum manda usar um gerente" "$(k 3 get pods)" "use os comandos de lá"
web_em(){ em $1 $R ps --format '{{.ID}} {{.Names}}' | grep 'k8s_c_web-' | cut -d' ' -f1 | sort | tr '\n' ' '; }
visita(){ for i in 1 2 3 4; do curl -s -m3 http://10.79.0.1$1:30879 | tr -d '\0'; echo; done | grep . | sort -u | wc -l; }
ate "todos atendem" 'visita 3' 4
quero "a entrada dos sites fica em cada gerente" "$(for i in 0 1 2; do curl -s -m3 -o /dev/null -w '%{http_code} ' -H 'Host: site.teste' http://10.79.0.1$i/; done)" "200 200 200 "
POD=$(em 3 $R ps --format '{{.ID}} {{.Names}}' | grep 'k8s_c_web-' | head -1 | cut -d' ' -f1)
api(){ em 3 $R exec $POD sh -c 'echo | timeout 3 nc -w2 kubernetes.default 443 >/dev/null && echo sim' 2>&1 | tail -1; }
quero "um pod alcança a API" "$(api)" sim
quero "nenhum segredo à mostra no disco" "$(grep -rl girafa-amarela casa-sg0/kube casa-sg1/kube casa-sg2/kube 2>/dev/null | wc -l)" 0
CA=casa-sg0/kube/ca.crt; porta(){ curl -s -m5 -o /dev/null -w '%{http_code}' --cacert $CA --connect-to open-rustdock:6444:10.79.0.1$1:6444 "${@:2}"; }
quero "estranho não entra na votação" "$(for i in 0 1 2; do porta $i -H 'X-Gerente: 2' -d '{}' https://open-rustdock:6444/council/talk; echo -n ' '; done | tr -d '\n' | grep -c 200)" 0
M=$(manda 0); CH=$(sed -n 's/.*"key": *"\([0-9a-f]*\)".*/\1/p' casa-sg3/kube/config.json)
quero "nem quem é só servidor" "$(porta $M -H "Authorization: Bearer $CH" -H 'X-Gerente: 3' -d '{}' https://open-rustdock:6444/council/talk)" 404

if [[ $PARTE = *1* ]]; then
# Quem manda cai no meio de uma fila de gravações.
M=$(manda 0); O=$(outro $M); ANTES=$(for i in 0 1 2 3; do web_em $i; done)
(for n in $(seq 1 400); do echo -e "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: g$n}\ndata: {n: \"$n\"}" | em $O timeout 25 $R kube apply -f - 2>&1 | grep -q criado && echo g$n; [ -e cx-sg/chega ] && break; done > cx-sg/certos.txt) & F=$!
sleep 3; mata $M; C=$(date +%s%N)
I=$SECONDS; until [ -n "$(manda $O)" ] || [ $((SECONDS-I)) -gt 40 ]; do sleep 0.1; done; T=$((($(date +%s%N)-C)/1000000)); echo "      outro assumiu em ${T} ms"
quero "outro assume em menos de 15 segundos" "$([ $T -lt 15000 ] && echo sim)" sim
quero "e não é o que caiu" "$([ "$(manda $O)" != $M ] && echo sim)" sim
sleep 4; touch cx-sg/chega; wait $F
k $O get cm | grep '^g' | cut -d' ' -f1 | sort > cx-sg/la.txt; sort cx-sg/certos.txt > cx-sg/certos2.txt
quero "gravou antes e depois da queda" "$([ $(wc -l < cx-sg/certos.txt) -gt 15 ] && echo sim)" sim; echo "      $(wc -l < cx-sg/certos.txt) gravações confirmadas"
quero "nada do que foi confirmado se perdeu" "$(comm -23 cx-sg/certos2.txt cx-sg/la.txt | tr '\n' ' ')" ""
quero "nenhum programa recomeçou" "$(for i in 0 1 2 3; do web_em $i; done)" "$ANTES"
ate "os pods alcançam a API no novo lugar" api sim
ate "os sites seguem nos outros" "curl -s -m3 -o /dev/null -w '%{http_code}' -H 'Host: site.teste' http://10.79.0.1$O/" 200
quero "o que havia antes dos gerentes continua lá" "$(k $O apply -f cx-sg/a.yaml | grep -c 'sem mudança\|mudado')" 4
# Ele volta, e volta obedecendo.
liga $M; ate "o que caiu volta ligado" "k $M status | head -1" "Kubernetes: ligado"
V=120 ate "e pronto para assumir" "prontos $O" 3; quero "sem tomar o lugar" "$([ "$(manda $M)" != $M ] && echo sim)" sim
quero "com tudo o que perdeu" "$(k $M get cm | grep -c '^g')" "$(wc -l < cx-sg/la.txt)"
V=120 ate "e os quatro servidores" "k $O get nodes | grep -c ' Ready '" 4; quero "sem recomeçar nada" "$(for i in 0 1 2 3; do web_em $i; done)" "$ANTES"

# Sem a maioria, ninguém manda: melhor parar de gravar do que ter dois clusters.
M=$(manda 0); A=$(outro $M); B=$(for i in 0 1 2; do [ $i != $M ] && [ $i != $A ] && echo $i; done); mata $A; mata $B; sleep 4
tem "sem a maioria, diz o motivo" "$(k $M get pods)" "sem a maioria dos gerentes"
tem "e não grava" "$(echo -e 'apiVersion: v1\nkind: ConfigMap\nmetadata: {name: perdido}' | em $M timeout 25 $R kube apply -f - 2>&1)" "sem a maioria"
quero "mas o que roda continua" "$(for i in 0 1 2 3; do web_em $i; done)" "$ANTES"
ate "e atende" "curl -s -m2 http://10.79.0.13:30879 | tr -d '\0' | grep -c ." 1
liga $A; liga $B; V=120 ate "voltam e o cluster também" "prontos $M" 3; quero "sem o que foi recusado" "$(k $M get cm | grep -c perdido)" 0
fi

if [[ $PARTE = *3* ]]; then
# Quatro quedas seguidas de quem manda, com três filas de gravação.
V=120 ate "todos prontos" 'prontos 0' 3; ANTES=$(web_em 3)
fila(){ for n in $(seq 1 2000); do [ -e cx-sg/chega3 ] && break; echo -e "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: f$1-$n}" | em $1 timeout 15 $R kube apply -f - 2>&1 | grep -q criado && echo f$1-$n; done > cx-sg/fila$1.txt; }
fila 0 & F0=$!; fila 1 & F1=$!; fila 2 & F2=$!
for v in 1 2 3 4; do sleep 2; M=$(for i in 0 1 2; do manda $i; done | head -1); mata $M; O=$(outro $M); I=$SECONDS; until N=$(manda $O); [ -n "$N" ] && [ "$N" != "$M" ]; do sleep 0.2; [ $((SECONDS-I)) -gt 30 ] && break; done; quero "queda $v: outro assumiu" "$([ $((SECONDS-I)) -lt 15 ] && echo sim)" sim; liga $M; V=160 ate "queda $v: o que caiu voltou" "prontos $O" 3; done
touch cx-sg/chega3; wait $F0 $F1 $F2; cat cx-sg/fila[012].txt | sort > cx-sg/f.txt; echo "      $(wc -l < cx-sg/f.txt) gravações confirmadas"
for i in 0 1 2; do quero "nada se perdeu, visto do $i" "$(k $i get cm | grep '^f' | cut -d' ' -f1 | sort | comm -23 cx-sg/f.txt - | wc -l)" 0; done
quero "foram muitas" "$([ $(wc -l < cx-sg/f.txt) -gt 60 ] && echo sim)" sim; quero "e os programas nem perceberam" "$(web_em 3)" "$ANTES"
fi

if [[ $PARTE = *2* ]]; then
# Puxam o cabo de quem manda: ele para de mandar sozinho, e os outros seguem.
V=120 ate "todos prontos" 'prontos 0' 3; M=$(manda 0); O=$(outro $M)
ip link set ow-sgc$M down; C=$SECONDS; sleep 4
quero "isolado, ele não manda mais" "$(k $M status | grep -c 'no comando')" 0
V=120 ate "os outros escolhem outro" "manda $O | grep -c ." 1; N=$(manda $O)
tem "e aceitam mudanças" "$(echo -e 'apiVersion: v1\nkind: ConfigMap\nmetadata: {name: depois}' | em $O $R kube apply -f - 2>&1)" "criado"
tem "o isolado recusa" "$(echo -e 'apiVersion: v1\nkind: ConfigMap\nmetadata: {name: errado}' | em $M timeout 25 $R kube apply -f - 2>&1)" "sem a maioria"
ip link set ow-sgc$M up; V=160 ate "com o cabo de volta, ele obedece" "prontos $O" 3
quero "todos contam a mesma história" "$(for i in 0 1 2; do k $i get cm | grep -c '^depois'; k $i get cm | grep -c '^errado'; done | tr '\n' ' ')" "1 0 1 0 1 0 "
V=160 ate "e os quatro servidores" "k $O get nodes | grep -c ' Ready '" 4

# Quem manda vai embora por vontade própria.
M=$(manda 0); O=$(outro $M); B=$(for i in 0 1 2; do [ $i != $M ] && [ $i != $O ] && echo $i; done)
tem "quem manda pode sair" "$(em $M timeout 100 $R kube leave 2>&1 < /dev/null)" "saiu do cluster"
quero "sem levar nada do cluster" "$(ls casa-sg$M/kube | grep -c 'gerentes\|ca.key\|ca.crt')" 0
ate "sobram dois: um manda e o outro é cópia" "k $O status | grep -c 'no comando\|cópia, sem voto'" 2
V=160 ate "os programas dele recomeçam nos outros" "k $O get pods | grep -c '1/1 *Running'" 4
quero "e a lista fica com três" "$(k $O get nodes | grep -c Ready)" 3
M=$(manda $O); Q=$([ $M = $O ] && echo $B || echo $O); mata $Q; sleep 4; tem "a cópia pode cair sem parar o outro" "$(echo -e 'apiVersion: v1\nkind: ConfigMap\nmetadata: {name: so}' | em $M $R kube apply -f - 2>&1)" "criado"
liga $Q; V=120 ate "a cópia volta" "k $M status | grep -c 'cópia, sem voto'" 1
tem "não apaga tudo com outro gerente lá" "$(k $M reset --sim)" "há outros gerentes"
tem "a cópia sai" "$(em $Q timeout 100 $R kube leave 2>&1 < /dev/null)" "saiu do cluster"
tem "o último não sai" "$(k $M leave)" "único gerente"
em $M timeout 100 $R kube reset --sim >/dev/null 2>&1 < /dev/null; ate "mas pode começar de novo" "k $M get nodes | grep -c ' Ready '" 1; quero "vazio" "$(k $M get deploy | grep -c web)" 0
fi
echo "FALHAS: $falhas"
