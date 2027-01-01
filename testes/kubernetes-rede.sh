# Ingress e NetworkPolicy: quem chega onde, e quem tenta chegar sem poder.
# Usa o `kubectl` oficial, com porta e faixas só dele.
C=casa-kr; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
KE="/mnt/c/Program Files/Docker/Docker/resources/bin/kubectl.exe"; [ -x "$KE" ] || { echo "falta o kubectl oficial"; exit 1; }
rm -rf $C cx-kr; cp -a semente $C; mkdir -p cx-kr/s; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
k(){ timeout ${T:-40} "$KE" --server=https://127.0.0.1:7446 --token="$CHAVE" --insecure-skip-tls-verify "$@" < ${E:-/dev/null} 2>&1 | tr -d '\r'; }
ate(){ for _ in $(seq ${V:-60}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
aplica(){ cat > cx-kr/a.yaml; E=cx-kr/a.yaml k apply -f -; }
liga(){ $R serve --socket cx-kr/s/x >cx-kr/serve.txt 2>&1 < /dev/null & W=$!; sleep 1; }
liga; tem "liga" "$($R kube on --porta 7446 --rede 10.249.0.0/16 --servicos 10.97.0.0/16 --porta-http 18580 --porta-https 18543 < /dev/null)" "https://127.0.0.1:7446"
ip link add rk-ocupada type dummy && ip addr add 10.95.0.1/16 dev rk-ocupada && ip link set rk-ocupada up
tem "faixa de outra rede é recusada" "$($R kube on --servicos 10.95.0.0/16 2>&1 < /dev/null)" "já é usada por outra rede"; ip link del rk-ocupada
tem "portas repetidas são recusadas" "$($R kube on --porta-https 18580 2>&1 < /dev/null)" "três portas diferentes"
CHAVE=$($R kube config | sed -n 's/ *token: //p')
ate "o nó" 'k get nodes | grep -c " Ready "' 1

# Devolve o pedido que recebeu; com Upgrade, vira um eco.
cat > cx-kr/eco.sh <<'X'
n=0; u=
while IFS= read -r l; do l=$(printf %s "$l" | tr -d '\r'); [ -z "$l" ] && break; t="$t$l
"; case "$l" in [Cc]ontent-[Ll]ength:*) n=${l#*: };; [Uu]pgrade:*) u=1;; esac; done
[ -n "$u" ] && { printf 'HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: eco\r\n\r\n'; exec cat; }
[ "$n" -gt 0 ] && t="$t$(head -c "$n")"
printf 'HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nsou %s\n%s\n' "$NOME" "$t"
X
k create ns outra >/dev/null; k create configmap eco --from-literal=eco.sh="$(cat cx-kr/eco.sh)" >/dev/null; k -n outra create configmap eco --from-literal=eco.sh="$(cat cx-kr/eco.sh)" >/dev/null
pod(){ # namespace nome extra
cat <<Y
---
apiVersion: v1
kind: Pod
metadata: {name: $2, namespace: $1, labels: {app: $2}}
spec:
  terminationGracePeriodSeconds: 0
  volumes: [{name: e, configMap: {name: eco}}]
  containers:
  - {name: c, image: alpine, env: [{name: NOME, value: $2}], volumeMounts: [{name: e, mountPath: /e}], ports: [{name: web, containerPort: 8080$3}], command: [sh, -c, "nc -lk -p 9090 -e sh /e/eco.sh & exec nc -lk -p 8080 -e sh /e/eco.sh"]}
Y
}
svc(){ printf -- '---\napiVersion: v1\nkind: Service\nmetadata: {name: %s}\nspec: {type: %s, selector: {app: %s}, ports: [{name: http, port: 80, targetPort: web%s}]}\n' "$1" "$2" "$1" "$3"; }
{ pod default banco ", hostPort: 18545"; pod default site; pod default curioso; pod outra site; svc banco NodePort ", nodePort: 30181"; svc site ClusterIP; } | aplica >/dev/null
quero "prontos" "$(k wait --for=condition=Ready pod --all -A --timeout=35s | grep -c met)" 4

echo "== Ingress"
openssl req -x509 -newkey rsa:2048 -nodes -keyout cx-kr/k.pem -out cx-kr/c.pem -days 30 -subj /CN=segredo.teste -addext subjectAltName=DNS:segredo.teste 2>/dev/null
(cd cx-kr && E=/dev/null k create secret tls cadeado --cert="$(wslpath -w c.pem)" --key="$(wslpath -w k.pem)") | grep -v created
aplica <<'Y' | grep -v "created"
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: entrada}
spec:
  ingressClassName: rustdock
  tls: [{hosts: [segredo.teste], secretName: cadeado}]
  rules:
  - host: loja.teste
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: site, port: {name: http}}}}, {path: /banco, pathType: Prefix, backend: {service: {name: banco, port: {number: 80}}}}, {path: /banco/exato, pathType: Exact, backend: {service: {name: site, port: {number: 80}}}}]}
  - host: "*.loja.teste"
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: banco, port: {number: 80}}}}]}
  - host: segredo.teste
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: site, port: {number: 80}}}}]}
  - host: vazio.teste
    http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: nada, port: {number: 80}}}}]}
---
apiVersion: networking.k8s.io/v1
kind: IngressClass
metadata: {name: alheia}
spec: {controller: exemplo.com/outro}
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata: {name: alheio}
spec: {ingressClassName: alheia, rules: [{host: alheio.teste, http: {paths: [{path: /, pathType: Prefix, backend: {service: {name: site, port: {number: 80}}}}]}}]}
Y
vai(){ curl -s -m4 -H "Host: $1" "http://127.0.0.1:18580$2" "${@:3}"; }
quem(){ vai "$@" | sed -n 's/^sou //p'; }
cod(){ vai "$1" "$2" -o /dev/null -w '%{http_code}'; }
ate "o site" 'quem loja.teste /' site
quero "cada caminho" "$(quem loja.teste /banco) $(quem loja.teste /banco/x) $(quem loja.teste /bancos) $(quem loja.teste /banco/exato) $(quem LOJA.teste:18580 /banco?a=1)" "banco banco site site banco"
quero "curinga" "$(quem a.loja.teste /) $(cod a.b.loja.teste /)" "banco 404"
quero "sem dono, sem pod e de outro programa" "$(cod outro.teste /) $(cod vazio.teste /) $(cod alheio.teste /)" "404 503 404"
P=$(vai loja.teste /x -H "X-Forwarded-For: 6.6.6.6" -H "X-Real-IP: 6.6.6.6" -H "Connection: x-tira, host" -H "X-Tira: 1" -H "Forwarded: for=6.6.6.6")
quero "não dá para mentir quem é" "$(echo "$P" | grep -ci "6\.6\.6\|x-tira")" 0
tem "o pod sabe quem veio" "$P" "127.0.0.1"; tem "e por qual nome" "$P" "host: loja.teste"
quero "com corpo" "$(vai loja.teste / -d "$(head -c 20000 /dev/zero | tr '\0' z)" | tr -cd z | wc -c)" 20000
quero "WebSocket" "$(python3 - <<'P'
import socket
s=socket.create_connection(("127.0.0.1",18580),4); s.settimeout(4)
s.sendall(b"GET /w HTTP/1.1\r\nHost: loja.teste\r\nConnection: Upgrade\r\nUpgrade: eco\r\n\r\n")
d=b""
while b"\r\n\r\n" not in d: d+=s.recv(999)
s.sendall(b"ida"); a=s.recv(99); s.sendall(b"volta"); print(d.split()[1].decode(), a.decode()+s.recv(99).decode())
P
)" "101 idavolta"
seg(){ curl -s -m4 --resolve "$1:18543:127.0.0.1" "https://$1:18543/" --cacert "$2" | grep -i "^sou\|forwarded-proto" | tr '\n' ' '; }
tem "HTTPS com o certificado do Secret" "$(seg segredo.teste cx-kr/c.pem)" "sou site"
tem "e o pod sabe" "$(seg segredo.teste cx-kr/c.pem)" "https"
tem "HTTPS com o certificado do cluster" "$(seg loja.teste $C/kube/ca.crt)" "sou site"
quero "um certificado não vale pelo outro" "$(seg segredo.teste $C/kube/ca.crt)" ""
tem "colunas" "$(k get ingress entrada)" "localhost"; tem "e as portas" "$(k get ingress entrada)" "80, 443"
tem "a classe" "$(k get ingressclass)" "openworld.dev/rustdock-ingress"
tem "sem pathType" "$(echo '{"apiVersion":"networking.k8s.io/v1","kind":"Ingress","metadata":{"name":"r"},"spec":{"rules":[{"http":{"paths":[{"path":"/","backend":{"service":{"name":"a","port":{"number":1}}}}]}}]}}' | aplica)" "pathType must be specified"
tem "nome com porta" "$(echo '{"apiVersion":"networking.k8s.io/v1","kind":"Ingress","metadata":{"name":"r"},"spec":{"rules":[{"host":"a.b:80"}]}}' | aplica)" "Invalid value"
k delete pod site --now >/dev/null; quero "o pod saiu" "$(cod loja.teste /)" 503
pod default site | aplica >/dev/null; ate "e voltou" 'quem loja.teste /' site

echo "== NetworkPolicy"
ip(){ k -n "$1" get pod "$2" -o 'jsonpath={.status.podIP}'; }
B=$(ip default banco); SV=$(k get svc banco -o 'jsonpath={.spec.clusterIP}'); H=10.249.0.1
# 1 chegou, 0 não: pod, outra porta do pod, Service, nodePort, hostPort e Ingress.
olha(){ k -n "$1" exec "$2" -- sh -c "for u in $B:8080 $B:9090 $SV $H:30181 $H:18545; do wget -T1 -qO- http://\$u 2>/dev/null | grep -q '^sou banco' && printf 1 || printf 0; done; wget -T1 -qO- --header 'Host: a.loja.teste' http://$H:18580 2>/dev/null | grep -q '^sou banco' && printf 1 || printf 0"; }
quero "sem regra, tudo aberto" "$(olha default site) $(olha default curioso) $(olha outra site)" "111111 111111 111111"
aplica <<'Y' | grep -v created
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: so-o-site}
spec: {podSelector: {matchLabels: {app: banco}}, ingress: [{from: [{podSelector: {matchLabels: {app: site}}}], ports: [{port: web}]}]}
Y
ate "o site só na porta certa" 'olha default site' 101110
ate "o curioso não entra por lado nenhum" 'olha default curioso' 000000
quero "o mesmo nome em outro namespace não vale" "$(olha outra site)" 000000
quero "nem ping" "$(k exec curioso -- sh -c "ping -c1 -W1 $B >/dev/null && echo sim || echo nao")" nao
L=$(k exec banco -- sh -c "ip -6 addr show eth0 | sed -n 's/.*inet6 \(fe80[^/]*\).*/\1/p'" | grep fe80)
quero "nem por IPv6" "$(k exec curioso -- sh -c "ping6 -c1 -W1 -I eth0 ${L:-fe80::1} >/dev/null 2>&1 && echo sim || echo nao")" nao
quero "o computador continua chegando" "$(curl -s -m3 http://$B:8080 | sed -n 's/^sou //p') $(curl -s -m3 http://127.0.0.1:30181 | sed -n 's/^sou //p') $(curl -s -m3 http://127.0.0.1:18545 | sed -n 's/^sou //p')" "banco banco banco"
quero "o pod nele mesmo" "$(k exec banco -- sh -c "wget -T1 -qO- http://127.0.0.1:9090 | grep -c '^sou'")" 1
k label pod curioso app=site --overwrite >/dev/null; ate "ganhou a etiqueta, entrou" 'olha default curioso' 101110
k label pod curioso app=curioso --overwrite >/dev/null; ate "perdeu, saiu" 'olha default curioso' 000000
aplica <<'Y' | grep -v created
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: ingress-pode}
spec: {podSelector: {matchLabels: {app: banco}}, ingress: [{from: [{namespaceSelector: {matchLabels: {kubernetes.io/metadata.name: kube-system}}, podSelector: {matchLabels: {app.kubernetes.io/name: ingress}}}]}]}
Y
ate "liberado só o Ingress" 'olha default curioso' 000001
aplica <<'Y' | grep -v created
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: nao-sai}
spec: {podSelector: {matchLabels: {preso: "sim"}}, policyTypes: [Egress]}
Y
k label pod curioso preso=sim >/dev/null
S1=$(ip default site); sai(){ k exec curioso -- sh -c "wget -T1 -qO- http://$S1:8080 >/dev/null 2>&1 && printf 1 || printf 0; timeout 2 nslookup site.default.svc.cluster.local >/dev/null 2>&1 && printf 1 || printf 0; wget -T1 -qO- --header 'Host: loja.teste' http://$H:18580 2>/dev/null | grep -q sou && printf 1 || printf 0"; }
ate "preso não sai, nem pelo DNS, nem pelo Ingress" sai 000
aplica <<'Y' | grep -v configured
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: nao-sai}
spec:
  podSelector: {matchLabels: {preso: "sim"}}
  policyTypes: [Egress]
  egress: [{to: [{namespaceSelector: {}, podSelector: {matchLabels: {k8s-app: kube-dns}}}], ports: [{port: 53, protocol: UDP}]}, {to: [{ipBlock: {cidr: 10.249.0.0/16, except: [10.249.0.0/31]}}], ports: [{port: 8000, endPort: 8100}]}]
Y
ate "liberado DNS e uma faixa" sai 110
# O programa tenta no primeiro instante, antes de qualquer sincronia.
{ for i in 1 2 3; do printf -- '---\napiVersion: v1\nkind: Pod\nmetadata: {name: cedo%s, labels: {preso: "sim"}}\nspec: {restartPolicy: Never, containers: [{name: c, image: alpine, command: [sh, -c, "for i in 1 2 3 4 5 6 7 8; do nc -w1 %s 9090 </dev/null && echo VAZOU; sleep 0.05; done; echo fim"]}]}\n' $i $S1; done; } | aplica >/dev/null
ate "três nasceram presos" 'k get pods | grep -c "^cedo.*Completed"' 3; quero "e nada vazou" "$(for i in 1 2 3; do k logs cedo$i; done | sort | uniq -c | tr -s ' ')" " 3 fim"
tem "IPv6 é recusado, não ignorado" "$(echo '{"apiVersion":"networking.k8s.io/v1","kind":"NetworkPolicy","metadata":{"name":"r"},"spec":{"podSelector":{},"ingress":[{"from":[{"ipBlock":{"cidr":"fd00::/8"}}]}]}}' | aplica)" "IPv4"
tem "colunas" "$(k get netpol so-o-site)" "app=banco"
# O motor cai à força e volta com as regras.
kill -9 $W; wait $W 2>/dev/null; liga; ate "voltou" 'k get nodes | grep -c " Ready "' 1
k wait --for=condition=Ready pod banco site curioso --timeout=35s >/dev/null; B=$(ip default banco); S1=$(ip default site)
k label pod curioso preso- >/dev/null
ate "as regras continuam" 'olha default curioso' 000001; ate "e o site entra" 'olha default site' 101111
k delete netpol --all >/dev/null; ate "sem regras, tudo aberto de novo" 'olha default curioso' 111111
k delete ingress --all >/dev/null; ate "sem Ingress, a porta fecha" 'curl -s -m2 http://127.0.0.1:18580 -o /dev/null -w "%{http_code}"' 000
python3 -c "
import socket,time
s=socket.socket(); s.setsockopt(1,2,1); s.bind(('0.0.0.0',18580)); s.listen(); time.sleep(12)" & sleep 0.5
k create ingress tarde --rule='t.teste/=site:80' >/dev/null; ate "porta ocupada vira aviso" 'k get events | grep -c "porta 18580"' 1
V=80 ate "e abre quando desocupa" 'quem t.teste /' site
$R kube off >/dev/null 2>&1; kill $W 2>/dev/null; wait $W 2>/dev/null
echo "== $falhas falhas em ${SECONDS}s"; [ $falhas = 0 ]
