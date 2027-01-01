# O que acontece com o cluster quando um dos servidores some. Cada um é uma
# rede separada dentro deste Linux, com motor e dados próprios.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf casa-sq0 casa-sq1 casa-sq2 cx-sq; for i in 0 1 2; do cp -a semente casa-sq$i; mkdir -p cx-sq/s$i; done; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
ate(){ for _ in $(seq ${V:-80}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
em(){ local n=$1; shift; RUSTDOCK_HOME=$PWD/casa-sq$n nsenter --net=/run/netns/ow-sq$n "$@"; }
k(){ em 0 $R kube "$@" 2>&1 < /dev/null; }
fora(){ for i in 0 1 2; do ip netns del ow-sq$i 2>/dev/null; done; ip link del ow-sq 2>/dev/null; }
limpa(){ for i in 2 1 0; do em $i $R kube off >/dev/null 2>&1; done; kill $W0 $W1 $W2 2>/dev/null; fora; }; trap limpa EXIT; fora
liga(){ em $1 $R serve --socket cx-sq/s$1/x >>cx-sq/serve$1.txt 2>&1 < /dev/null & eval W$1=$!; }
# O `nsenter` vira o próprio motor: o número é o dele.
mata(){ kill -9 $1; wait $1 2>/dev/null; }
ip link add ow-sq type bridge; ip addr add 10.78.0.1/24 dev ow-sq; ip link set ow-sq up
for i in 0 1 2; do ip netns add ow-sq$i; ip link add ow-sqc$i master ow-sq type veth peer name eth0 netns ow-sq$i; ip link set ow-sqc$i up; ip -n ow-sq$i addr add 10.78.0.1$i/24 dev eth0; ip -n ow-sq$i link set eth0 up; ip -n ow-sq$i link set lo up; ip -n ow-sq$i route add default via 10.78.0.1; liga $i; done; sleep 1
tem "liga" "$(k on)" "https://127.0.0.1:6443"
for i in 1 2; do tem "entra loja-$i" "$(em $i $(k invite | sed -n "s|^ *rustdock |$R |p") --nome loja-$i 2>&1 < /dev/null)" "como loja-$i"; done
ate "os três prontos" 'k get nodes | grep -c " Ready "' 3; [ $falhas = 0 ] || { tail -n 5 cx-sq/serve*.txt; exit 1; }
cat > cx-sq/a.yaml <<'Y'
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 3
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
spec: {type: NodePort, selector: {app: web}, ports: [{port: 80, targetPort: 8080, nodePort: 30878}]}
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: banco}
spec:
  serviceName: banco
  selector: {matchLabels: {app: banco}}
  template:
    metadata: {labels: {app: banco}}
    spec: {terminationGracePeriodSeconds: 0, nodeSelector: {kubernetes.io/hostname: loja-2}, containers: [{name: c, image: alpine, imagePullPolicy: IfNotPresent, command: [sleep, "9999"]}]}
Y
k apply -f cx-sq/a.yaml >/dev/null; ate "tudo no ar" 'k get pods | grep -c "1/1 *Running"' 4
visita(){ for i in 1 2 3 4 5 6; do curl -s -m3 http://10.78.0.1$1:30878; done | sort | uniq -c | tr -s ' \n' ' '; }
TODOS=" 2 loja-1 2 loja-2 2 open-rustdock "; ate "os três atendem" 'visita 1' "$TODOS"
web_em(){ em $1 $R ps --format '{{.ID}} {{.Names}}' | grep 'k8s_c_web-' | cut -d' ' -f1 | sort | tr '\n' ' '; }
A1=$(web_em 1); A2=$(web_em 2); P=$(k get pods | grep '^\(web\|banco\)' | cut -d' ' -f1 | sort | tr '\n' ' ')

# O gerente cai: os outros continuam atendendo e religam o que parar.
mata $W0; sleep 1
tem "sem o gerente, seguem atendendo" "$(visita 1)" "loja-2"; quero "sem recomeçar nada" "$(web_em 1)$(web_em 2)" "$A1$A2"
em 1 $R kill $A1 >/dev/null; ate "e religam o que cai" 'web_em 1 | wc -w' 1; A1N=$(web_em 1); quero "é outro contêiner" "$([ "$A1N" != "$A1" ] && echo sim)" sim
liga 0; ate "o gerente volta" 'k status | head -1' "Kubernetes: ligado"; V=120 ate "e reencontra todos" 'k get nodes | grep -c " Ready "' 3
ate "com os mesmos pods" "k get pods | grep '1/1 *Running' | cut -d' ' -f1 | sort | tr '\n' ' '" "$P"; quero "sem recomeçar nada lá" "$(web_em 1)$(web_em 2)" "$A1N$A2"
ate "sabe o que foi religado" 'k get pods | grep "^web" | tr -s " " | cut -d" " -f4 | sort | tr "\n" " "' "0 0 1 "
ate "a rede entre eles volta" 'visita 2' "$TODOS"

# O motor de um servidor reinicia: os pods dele nem percebem.
mata $W1; sleep 0.5; liga 1; ate "o servidor volta" 'em 1 $R kube status | head -1' "Kubernetes: ligado"; quero "com os mesmos contêineres" "$(web_em 1)" "$A1N"; ate "e a rede com ele" 'visita 2' "$TODOS"

# Um servidor some da rede, como se tivessem puxado o cabo.
ip link set ow-sqc2 down; C=$SECONDS
V=120 ate "percebe que sumiu" 'k get nodes | grep loja-2 | tr -s " " | cut -d" " -f2' NotReady
ate "ninguém mais é mandado para lá" 'visita 1' " 3 loja-1 3 open-rustdock "
V=240 ate "os programas recomeçam nos outros" 'k get pods | grep -c "^web.*1/1 *Running"' 3; quero "depois do prazo" "$([ $((SECONDS-C)) -ge 50 ] && echo sim)" sim
quero "o banco espera por ele" "$(k get pods | grep -c '^banco-0')" 1
quero "lá ainda rodam" "$(web_em 2)" "$A2"
ip link set ow-sqc2 up; V=120 ate "ele volta" 'k get nodes | grep -c " Ready "' 3; ate "sem cópias sobrando" 'web_em 2 | wc -w' 0; ate "e o banco segue nele" 'k get pods | grep -c "^banco-0 *1/1 *Running *0"' 1
echo "FALHAS: $falhas"
