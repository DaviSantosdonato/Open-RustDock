# Vários servidores em um cluster só. Cada "servidor" é uma rede separada
# dentro deste Linux, com motor e dados próprios; o gerente fica na rede de
# fora, porque o `kubectl` oficial precisa chegar nele.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
KE="/mnt/c/Program Files/Docker/Docker/resources/bin/kubectl.exe"; [ -x "$KE" ] || { echo "falta o kubectl oficial"; exit 1; }
rm -rf casa-sv0 casa-sv1 casa-sv2 cx-sv; mkdir -p cx-sv/s0 cx-sv/s1 cx-sv/s2; for i in 0 1 2; do cp -a semente casa-sv$i; done; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
ate(){ for _ in $(seq ${V:-80}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
k(){ timeout ${T:-40} "$KE" --server=https://127.0.0.1:7448 --token="$CHAVE" --insecure-skip-tls-verify "$@" < ${E:-/dev/null} 2>&1 | tr -d '\r'; }
aplica(){ cat > cx-sv/a.yaml; E=cx-sv/a.yaml k apply -f -; }
# Um comando no servidor N.
em(){ local n=$1; shift; if [ $n = 0 ]; then RUSTDOCK_HOME=$PWD/casa-sv0 "$@"; else RUSTDOCK_HOME=$PWD/casa-sv$n nsenter --net=/run/netns/ow-sv$n "$@"; fi; }
fora(){ for i in 1 2; do ip netns del ow-sv$i 2>/dev/null; done; ip link del ow-sv 2>/dev/null; }
limpa(){ for i in 2 1 0; do em $i $R kube off >/dev/null 2>&1; done; pkill -f "^$R serve --socket cx-sv/"; fora; }; trap limpa EXIT; fora
ip link add ow-sv type bridge; ip addr add 10.77.0.1/24 dev ow-sv; ip link set ow-sv up
for i in 1 2; do ip netns add ow-sv$i; ip link add ow-svc$i master ow-sv type veth peer name eth0 netns ow-sv$i; ip link set ow-svc$i up; ip -n ow-sv$i addr add 10.77.0.1$i/24 dev eth0; ip -n ow-sv$i link set eth0 up; ip -n ow-sv$i link set lo up; ip -n ow-sv$i route add default via 10.77.0.1; done
for i in 0 1 2; do em $i $R serve --socket cx-sv/s$i/x >cx-sv/serve$i.txt 2>&1 < /dev/null & eval W$i=$!; done; sleep 1

tem "liga" "$(em 0 $R kube on --porta 7448 --rede 10.251.0.0/16 --servicos 10.103.0.0/16 --porta-http 18680 --porta-https 18643 < /dev/null)" "https://127.0.0.1:7448"
[ $falhas = 0 ] || exit 1; CHAVE=$(em 0 $R kube config | sed -n 's/ *token: //p')
ate "o nó" 'k get nodes | grep -c " Ready "' 1; tem "um objeto antes de dividir" "$(k create configmap antes --from-literal=a=1)" created
convite(){ em 0 $R kube invite --endereco 10.77.0.1 < /dev/null | sed -n 's/^ *rustdock kube join //p'; }
C1=$(convite); tem "o convite" "$C1" "10.77.0.1:6444 "; ate "o que havia continua" 'k get cm antes -o "jsonpath={.data.a}"' 1
# Um código de outro gerente, ou inventado, não entra.
tem "gerente errado" "$(em 1 $R kube join ${C1%.*}.$(printf 'a%.0s' $(seq 64)) --nome loja-1 2>&1)" "não é o gerente deste convite"
tem "código inventado" "$(em 1 $R kube join 10.77.0.1:6444 $(printf 'b%.0s' $(seq 32)).${C1##*.} --nome loja-1 2>&1)" "não vale mais"
tem "nome ruim" "$(em 1 $R kube join $C1 --nome 'Loja 1' 2>&1)" "letras minúsculas"
tem "entra o primeiro" "$(em 1 $R kube join $C1 --nome loja-1 2>&1 < /dev/null)" "como loja-1 no cluster de 10.77.0.1:6444"
tem "o código só serve uma vez" "$(em 2 $R kube join $C1 --nome loja-2 2>&1)" "não vale mais"
C2=$(convite); tem "nome repetido" "$(em 2 $R kube join $C2 --nome loja-1 2>&1)" "já há um servidor chamado"
tem "entra o segundo" "$(em 2 $R kube join $C2 --nome loja-2 2>&1 < /dev/null)" "como loja-2"
ate "os três prontos" 'k get nodes | grep -c " Ready "' 3; [ $falhas = 0 ] || { tail -n 5 cx-sv/serve*.txt; exit 1; }
tem "quem manda" "$(k get nodes | grep open-rustdock)" "control-plane"
tem "de longe, só o gerente" "$(em 1 $R kube get pods 2>&1)" "use os comandos de lá"

k create configmap pagina --from-literal=index.html=oi >/dev/null; k create secret generic cofre --from-literal=senha=abacaxi-77 >/dev/null; k create secret generic alheio --from-literal=x=melancia-88 >/dev/null
aplica >/dev/null <<'Y'
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 6
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      terminationGracePeriodSeconds: 0
      volumes: [{name: p, configMap: {name: pagina}}]
      containers:
      - name: c
        image: alpine
        imagePullPolicy: IfNotPresent
        env: [{name: ONDE, valueFrom: {fieldRef: {fieldPath: spec.nodeName}}}, {name: SENHA, valueFrom: {secretKeyRef: {name: cofre, key: senha}}}]
        volumeMounts: [{name: p, mountPath: /p}]
        ports: [{containerPort: 8080}]
        command: [sh, -c, 'echo nasci em $ONDE; exec nc -lk -p 8080 -e sh -c "read x; echo -e \"HTTP/1.0 200 OK\r\n\r\n$ONDE $(cat /p/index.html)\""']
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {type: NodePort, selector: {app: web}, ports: [{port: 80, targetPort: 8080, nodePort: 30877}]}
---
apiVersion: apps/v1
kind: DaemonSet
metadata: {name: vigia}
spec:
  selector: {matchLabels: {app: vigia}}
  template:
    metadata: {labels: {app: vigia}}
    spec:
      terminationGracePeriodSeconds: 0
      containers: [{name: c, image: alpine, imagePullPolicy: IfNotPresent, command: [sleep, "9999"]}]
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: banco}
spec:
  serviceName: banco
  replicas: 2
  selector: {matchLabels: {app: banco}}
  template:
    metadata: {labels: {app: banco}}
    spec:
      terminationGracePeriodSeconds: 0
      nodeSelector: {kubernetes.io/hostname: loja-1}
      containers: [{name: c, image: alpine, imagePullPolicy: IfNotPresent, command: [sh, -c, "exec nc -lk -p 5432 -e cat /d/x"], volumeMounts: [{name: d, mountPath: /d}]}]
  volumeClaimTemplates: [{metadata: {name: d}, spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Mi}}}}]
---
apiVersion: v1
kind: Service
metadata: {name: banco}
spec: {clusterIP: None, selector: {app: banco}, ports: [{port: 5432}]}
Y
tem "os seis sobem" "$(k rollout status deploy/web --timeout=35s)" "successfully"
quero "dois em cada servidor" "$(k get pod -l app=web -o 'jsonpath={range .items[*]}{.spec.nodeName}{"\n"}{end}' | sort | uniq -c | tr -s ' \n' ' ')" " 2 loja-1 2 loja-2 2 open-rustdock "
tem "um vigia em cada" "$(k rollout status ds/vigia --timeout=35s; k get ds vigia --no-headers | tr -s ' ')" "vigia 3 3 3"
tem "o banco sobe" "$(k rollout status sts/banco --timeout=35s)" "complete"
em 1 $R ps --format '{{.Names}}' > cx-sv/ps1; quero "rodam mesmo lá" "$(grep -c 'k8s_c_web-' cx-sv/ps1)" 2

vigia(){ k get pod -l app=vigia --field-selector spec.nodeName=$1 -o 'jsonpath={.items[0].metadata.name}'; }; V0=$(vigia open-rustdock); V1=$(vigia loja-1); V2=$(vigia loja-2)
ip_de(){ k get pod $1 -o 'jsonpath={.status.podIP}'; }; I0=$(ip_de $V0); I1=$(ip_de $V1); I2=$(ip_de $V2)
quero "um pedaço da faixa para cada" "${I0%.*} ${I1%.*} ${I2%.*}" "10.251.0 10.251.1 10.251.2"
p(){ k exec $1 -- ping -c1 -W2 $2 | grep -c ' 0% packet loss'; }
quero "de um para o outro" "$(p $V0 $I1)$(p $V1 $I0)$(p $V1 $I2)$(p $V2 $I1)" 1111
quero "pacote grande" "$(k exec $V1 -- ping -c1 -W2 -s 1390 $I2 | grep -c ' 0% packet loss')$(k exec $V1 -- ping -c1 -W2 -s 6000 $I0 | grep -c ' 0% packet loss')" 11
(k exec $V2 -- sh -c 'nc -l -p 7000 -e sh -c "echo \$NCAT_REMOTE_ADDR; netstat -tn | grep :7000"' > cx-sv/quem &); sleep 1.5; k exec $V1 -- sh -c "nc -w2 $I2 7000 < /dev/null" > cx-sv/veio
tem "chega com o próprio endereço" "$(cat cx-sv/veio)" "$I1"
for v in $V0 $V1 $V2; do quero "Service pelo nome, de $(k get pod $v -o 'jsonpath={.spec.nodeName}')" "$(k exec $v -- sh -c 'for i in 1 2 3 4 5 6; do wget -qO- http://web; done' | sort -u | tr '\n' ' ')" "loja-1 oi loja-2 oi open-rustdock oi "; done
for n in 1 11 12; do tem "porta do servidor 10.77.0.$n" "$(for i in 1 2 3 4 5 6; do curl -s -m3 http://10.77.0.$n:30877; done | sort -u | tr '\n' ' ')" "loja-1 oi loja-2 oi open-rustdock oi"; done

W1P=$(k get pod -l app=web --field-selector spec.nodeName=loja-1 -o 'jsonpath={.items[0].metadata.name}')
quero "logs de longe" "$(k logs $W1P)" "nasci em loja-1"
quero "exec e Secret" "$(k exec $W1P -- printenv SENHA)" abacaxi-77
echo ida > cx-sv/vai; k cp cx-sv/vai $V2:/tmp/x >/dev/null; quero "cópia para longe" "$(k exec $V2 -- cat /tmp/x)" ida
(T=6 k port-forward $W1P 18699:8080 >/dev/null &); sleep 2; quero "port-forward" "$(/mnt/c/Windows/System32/curl.exe -s -m3 http://127.0.0.1:18699)" "loja-1 oi"
k create configmap pagina --from-literal=index.html=novo --dry-run=client -o yaml > cx-sv/cm; E=cx-sv/cm k apply -f - >/dev/null; ate "ConfigMap muda lá" 'k exec '$W1P' -- cat /p/index.html' novo
# Cada um só sabe o que precisa.
quero "segredo que não é dele" "$(strings casa-sv1/kube/mirror.json | grep -c '"alheio"')" 0; quero "nenhum em texto puro" "$(grep -rc "abacaxi-77\|$(echo -n abacaxi-77 | base64)" casa-sv1/kube/mirror.json)" 0
ate "consumo dos três" 'k top nodes --no-headers | grep -vc "<unknown>"' 3
tem "consumo de um pod de longe" "$(k top pod $W1P --no-headers)" "$W1P"
quero "a chave do pod vale no gerente" "$(k exec $V1 -- sh -c 'wget -qO- --no-check-certificate --header "Authorization: Bearer $(cat /var/run/secrets/kubernetes.io/serviceaccount/token)" https://kubernetes.default.svc/version' | grep -c gitVersion)" 1

# A conversa entre servidores não passa aberta pela rede.
timeout 8 python3 -c '
import socket,time
fim=time.time()+4
s=socket.socket(socket.AF_PACKET,socket.SOCK_RAW,socket.ntohs(3)); s.bind(("ow-sv",0)); s.settimeout(0.5); n=a=0
while time.time()<fim:
    try: d=s.recv(65535)
    except OSError: continue
    n+=b"\x19\x2d" in d[34:38]; a+=b"jabuticaba" in d
print("tunel" if n else "nada", a)' > cx-sv/escuta & sleep 1; k exec $V1 -- ping -c2 -i 0.3 -p 6a6162757469636162610a -s 64 $I2 >/dev/null; k exec $V1 -- sh -c "echo jabuticaba | nc -w1 $I0 9" >/dev/null; wait $!
quero "ninguém lê no caminho" "$(cat cx-sv/escuta)" "tunel 0"

# Regras de rede valem também para quem vem de outro servidor.
D1=$(ip_de $W1P); pega(){ k exec $1 -- sh -c "wget -T2 -qO- http://$D1:8080 || echo fechado" | head -1; }
aplica >/dev/null <<'Y'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: fecha}
spec: {podSelector: {matchLabels: {app: web}}, policyTypes: [Ingress], ingress: [{from: [{podSelector: {matchLabels: {passe: sim}}}]}]}
Y
ate "a regra fecha para longe" "pega $V2 | grep -c fechado\$" 1; k label pod $V2 passe=sim >/dev/null; ate "e abre para quem pode" "pega $V2" "loja-1 oi"
ate "pelo Service também" "k exec $V0 -- sh -c 'wget -T2 -qO- http://web 2>/dev/null || echo fechado' | tail -1" fechado
k delete netpol fecha >/dev/null

# Onde cada um pode ficar.
k cordon loja-2 >/dev/null; k scale deploy/web --replicas=9 >/dev/null; k rollout status deploy/web --timeout=35s >/dev/null; quero "servidor fechado não recebe mais" "$(k get pod -l app=web --field-selector spec.nodeName=loja-2 --no-headers | wc -l)" 2
k uncordon loja-2 >/dev/null; k scale deploy/web --replicas=3 >/dev/null
k run preso --image=alpine --image-pull-policy=IfNotPresent --overrides='{"spec":{"terminationGracePeriodSeconds":1,"nodeSelector":{"disco":"ssd"}}}' -- sleep 99 >/dev/null; ate "sem lugar, espera e diz por quê" 'k describe pod preso | grep -c "didn.t match Pod.s node affinity/selector" | sed "s/[1-9]/sim/"' sim
k label node loja-2 disco=ssd >/dev/null; ate "ganha o lugar quando aparece" 'k get pod preso -o "jsonpath={.spec.nodeName} {.status.phase}"' "loja-2 Running"
k drain loja-2 --ignore-daemonsets --force --delete-emptydir-data --timeout=30s > cx-sv/drena; tem "esvaziar um servidor" "$(cat cx-sv/drena)" drained; tem "os programas seguem nos outros" "$(k rollout status deploy/web --timeout=35s)" successfully; k uncordon loja-2 >/dev/null

# Os dados ficam onde nasceram.
k exec banco-0 -- sh -c 'echo guardado > /d/x'; k delete pod banco-0 >/dev/null; ate "o banco volta" 'k get pod banco-0 -o "jsonpath={.status.phase}"' Running; quero "com os dados" "$(k exec banco-0 -- cat /d/x)" guardado
quero "volume lá, não aqui" "$(em 1 $R volume ls -q | wc -l) $(em 0 $R volume ls -q | wc -l)" "2 0"
k delete sts banco >/dev/null; k delete pvc --all >/dev/null; ate "apagar o pedido apaga o volume de lá" 'em 1 $R volume ls -q | wc -l' 0

# Quem está do lado de fora, e um servidor que mente.
quero "sem chave não entra" "$(curl -sk -m3 -o /dev/null -w '%{http_code}' https://10.77.0.1:6444/node/feed) $(curl -sk -m3 -o /dev/null -w '%{http_code}' -X POST https://10.77.0.1:6444/node/report -d '{}')" "401 401"
quero "a API não aparece na rede" "$(curl -sk -m2 -o /dev/null -w '%{http_code}' https://10.77.0.1:7448/version)" 000
K1=$(sed -n 's/.*"key": "\(.*\)".*/\1/p' casa-sv1/kube/config.json); U2=$(k get pod $V2 -o 'jsonpath={.metadata.uid}')
curl -sk -m3 -H "Authorization: Bearer $K1" https://10.77.0.1:6444/node/report -d "{\"session\":1,\"pods\":[{\"ns\":\"default\",\"name\":\"$V2\",\"uid\":\"$U2\",\"status\":{\"phase\":\"Failed\",\"podIP\":\"10.251.1.9\"}}]}" >/dev/null
quero "não fala pelo pod de outro" "$(k get pod $V2 -o 'jsonpath={.status.phase} {.status.podIP}')" "Running $I2"
quero "nem usa a API com a chave dele" "$(curl -sk -m3 -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $K1" https://127.0.0.1:7448/api/v1/secrets)" 401

# Sair e ser retirado.
tem "sair" "$(em 1 $R kube leave 2>&1 < /dev/null)" "saiu do cluster"; ate "o gerente esquece" 'k get nodes --no-headers | wc -l' 2; quero "nada fica rodando" "$(em 1 $R ps -aq | wc -l)" 0
tem "tudo no lugar sem ele" "$(k rollout status deploy/web --timeout=35s)" successfully
tem "o gerente não sai" "$(k delete node open-rustdock)" "é o gerente"
tem "retirar pelo gerente" "$(em 0 $R kube delete node loja-2)" apagado; ate "o retirado para tudo" 'em 2 $R ps -aq | wc -l' 0; ate "e sabe que saiu" 'em 2 $R kube status | head -1' "Kubernetes: desligado"
ate "o que era dele muda de casa" 'k get pod -l app=web -o "jsonpath={range .items[*]}{.spec.nodeName}{.status.phase} {end}"' "open-rustdockRunning open-rustdockRunning open-rustdockRunning "
echo "FALHAS: $falhas"
