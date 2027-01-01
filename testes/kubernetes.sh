# O Kubernetes do Open RustDock com o `kubectl` oficial (o que vem no Docker Desktop, chamado daqui de dentro do WSL):
# cargas, Services, DNS, volumes, terminal, registros, portas, permissões e desligar sem deixar nada para trás.
# Usa outra porta e outras faixas que o aplicativo.
C=casa-kt; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
KE="/mnt/c/Program Files/Docker/Docker/resources/bin/kubectl.exe"; [ -x "$KE" ] || { echo "falta o kubectl oficial"; exit 1; }
rm -rf $C cx-kt; cp -a semente $C; mkdir -p cx-kt/s; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
k(){ timeout ${T:-40} "$KE" --server=https://127.0.0.1:7443 --token="$CHAVE" --insecure-skip-tls-verify "$@" < ${E:-/dev/null} 2>&1 | tr -d '\r'; }
ate(){ for _ in $(seq ${V:-60}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
liga(){ $R serve --socket cx-kt/s/x >cx-kt/serve.txt 2>&1 < /dev/null & W=$!; sleep 1; }
liga; tem "liga" "$($R kube on --porta 7443 --rede 10.246.0.0/16 --servicos 10.98.0.0/16 < /dev/null)" "https://127.0.0.1:7443"
CHAVE=$($R kube config | sed -n 's/ *token: //p')
quero "sem a chave não entra" "$(curl -sk -o /dev/null -w '%{http_code}' https://127.0.0.1:7443/api/v1/pods)" 401
quero "o certificado confere" "$($R kube config | sed -n 's/.*authority-data: //p' | base64 -d > cx-kt/ca; curl -s --cacert cx-kt/ca -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $CHAVE" https://127.0.0.1:7443/version)" 200
# O Windows leva um instante para enxergar uma porta nova do WSL.
ate "o nó" 'k get nodes | grep -c " Ready "' 1

cat > cx-kt/tudo.yaml <<'Y'
apiVersion: v1
kind: ConfigMap
metadata: {name: ajustes}
data: {COR: azul, pagina: ola}
---
apiVersion: v1
kind: Secret
metadata: {name: senha}
data: {valor: YWJjMTIz}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 2
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      terminationGracePeriodSeconds: 1
      initContainers: [{name: prepara, image: alpine, command: [sh, -c, "echo pronto > /dados/x"], volumeMounts: [{name: d, mountPath: /dados}]}]
      containers:
      - name: web
        image: alpine
        command: [sh, -c, "echo subiu $COR; while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\n%s\\n' $(hostname) | nc -l -p 8080 >/dev/null; done"]
        env:
        - {name: COR, valueFrom: {configMapKeyRef: {name: ajustes, key: COR}}}
        - {name: SENHA, valueFrom: {secretKeyRef: {name: senha, key: valor}}}
        - {name: IP, valueFrom: {fieldRef: {fieldPath: status.podIP}}}
        ports: [{name: http, containerPort: 8080}]
        volumeMounts: [{name: d, mountPath: /dados}, {name: c, mountPath: /cfg}]
        readinessProbe: {exec: {command: [cat, /dados/x]}, periodSeconds: 1}
      volumes: [{name: d, emptyDir: {}}, {name: c, configMap: {name: ajustes}}]
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {type: NodePort, selector: {app: web}, ports: [{port: 80, targetPort: http, nodePort: 30581}]}
---
apiVersion: v1
kind: Service
metadata: {name: banco}
spec: {clusterIP: None, selector: {app: banco}, ports: [{port: 5432}]}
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
    spec: {terminationGracePeriodSeconds: 0, containers: [{name: b, image: alpine, command: [sleep, "9999"], volumeMounts: [{name: dados, mountPath: /d}]}]}
  volumeClaimTemplates: [{metadata: {name: dados}, spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Gi}}}}]
---
apiVersion: apps/v1
kind: DaemonSet
metadata: {name: vigia}
spec: {selector: {matchLabels: {app: vigia}}, template: {metadata: {labels: {app: vigia}}, spec: {terminationGracePeriodSeconds: 0, containers: [{name: v, image: alpine, command: [sleep, "9999"]}]}}}
---
apiVersion: v1
kind: Pod
metadata: {name: doente}
spec: {terminationGracePeriodSeconds: 0, containers: [{name: d, image: alpine, command: [sleep, "9999"], livenessProbe: {exec: {command: ["false"]}, periodSeconds: 1, failureThreshold: 1}}]}
---
apiVersion: v1
kind: Pod
metadata: {name: cai}
spec: {containers: [{name: c, image: alpine, command: [sh, -c, "exit 3"]}]}
Y
E=cx-kt/tudo.yaml; tem "aplica tudo" "$(k apply -f -)" "statefulset.apps/banco created"; quero "aplicar de novo não muda nada" "$(k apply -f - | grep -v unchanged)" ""; tem "sem diferença" "[$(k diff -f -)]" "[]"; E=
tem "Deployment pronto" "$(k rollout status deploy/web --timeout=35s)" "successfully rolled out"
tem "StatefulSet pronto" "$(k rollout status sts/banco --timeout=35s)" "2 new pods"
tem "DaemonSet pronto" "$(k rollout status ds/vigia --timeout=35s)" "successfully rolled out"
P=$(k get pod -l app=web -o 'jsonpath={.items[0].metadata.name}')
quero "registro" "$(k logs $P -c web)" "subiu azul"
quero "variáveis e arquivo" "$(k exec $P -c web -- sh -c 'echo $SENHA $(cat /cfg/pagina) $([ $IP = $(hostname -i) ] && echo ip)')" "abc123 ola ip"
echo entrada > cx-kt/e; E=cx-kt/e; quero "entrada do terminal" "$(k exec -i $P -c web -- cat)" entrada; E=
tem "código de saída" "$(k exec $P -c web -- sh -c 'exit 7')" "exit code 7"
quero "Service divide entre os dois" "$(k exec $P -c web -- sh -c 'for i in 1 2 3 4; do wget -qO- -T3 http://web.default; done' | sort -u | wc -l)" 2
tem "nome completo e nome de fora" "$(k exec $P -c web -- sh -c 'nslookup web.default.svc.cluster.local; nslookup example.com')" "example.com"
quero "nome de cada pod do StatefulSet" "$(k exec $P -c web -- sh -c 'nslookup banco-1.banco.default.svc.cluster.local | tail -n +3 | grep -c "Address: 10.246"')" 1
tem "NodePort neste computador" "$(curl -s -m5 http://127.0.0.1:30581)" "web-"
("$KE" --server=https://127.0.0.1:7443 --token="$CHAVE" --insecure-skip-tls-verify port-forward svc/web 17443:80 >/dev/null 2>&1 < /dev/null & echo $! > cx-kt/pf); sleep 2
tem "port-forward" "$(for i in 1 2 3; do /mnt/c/Windows/System32/curl.exe -s -m4 http://127.0.0.1:17443; done)" "web-"; kill "$(cat cx-kt/pf)"
tem "métricas" "$(k top pods)" "$P"; tem "descreve" "$(k describe pod $P)" "Started container web"

# Permissões: um programa dentro do pod só faz o que o papel dele deixa.
k create sa robo >/dev/null; k create role ler --verb=get,list --resource=pods >/dev/null; k create rolebinding ler --role=ler --serviceaccount=default:robo >/dev/null
quero "a conta pode ler" "$(CHAVE=$(k create token robo) k auth can-i list pods)" yes; quero "e não pode apagar" "$(CHAVE=$(k create token robo) k auth can-i delete pods)" no
tem "de dentro do pod, sem papel" "$(k exec $P -c web -- sh -c 'wget -O- -T4 --no-check-certificate --header "Authorization: Bearer $(cat /var/run/secrets/kubernetes.io/serviceaccount/token)" https://kubernetes.default.svc/api/v1/pods')" "403"

# Quem passa mal volta; quem cai sempre espera cada vez mais.
ate "liveness reinicia" 'k get pod doente -o "jsonpath={.status.containerStatuses[0].restartCount}" | grep -c "[1-9]"' 1
ate "CrashLoopBackOff" 'k get pod cai | grep -c CrashLoopBackOff' 1
k run semimagem --image=nao-existe.invalid/x >/dev/null; ate "imagem que não existe" 'k get pod semimagem | grep -cE "ImagePullBackOff|ErrImagePull"' 1

# Trocar a versão e voltar atrás.
k set env deploy/web COR=verde >/dev/null; tem "versão nova" "$(k rollout status deploy/web --timeout=35s)" "successfully"
quero "a nova vale" "$(k exec deploy/web -c web -- sh -c 'echo $COR')" verde
k rollout undo deploy/web >/dev/null; tem "volta" "$(k rollout status deploy/web --timeout=35s)" "successfully"; quero "a antiga vale" "$(k exec deploy/web -c web -- sh -c 'echo $COR')" azul
k create job conta --image=alpine -- echo feito >/dev/null; tem "Job" "$(k wait --for=condition=complete job/conta --timeout=20s; k logs job/conta)" feito
tem "campo errado é apontado" "$(printf 'apiVersion: v1\nkind: Pod\nmetadata: {name: e}\nspec: {containers: [{name: a, imagem: b}]}\n' > cx-kt/e; E=cx-kt/e k apply -f -)" 'spec.containers[0].imagem'
tem "explain" "$(k explain pod.spec.containers)" "livenessProbe"

# O volume fica quando o pod morre e quando o cluster desliga. O motor pode reiniciar com os pods ligados.
k exec banco-0 -- sh -c 'echo guardado > /d/x' >/dev/null; N=$(k get pod banco-1 -o 'jsonpath={.status.containerStatuses[0].containerID}')
kill $W; wait $W 2>/dev/null; liga; ate "o motor reinicia" '$R kube status | grep -c ligado' 1
quero "e os pods são os mesmos" "$(k get pod banco-1 -o 'jsonpath={.status.containerStatuses[0].containerID}')" "$N"
k delete pod banco-0 >/dev/null; ate "o pod volta com o mesmo nome" 'k get pod banco-0 -o "jsonpath={.status.phase}"' Running; quero "e com os dados" "$(k exec banco-0 -- cat /d/x)" guardado
$R kube off < /dev/null >/dev/null; quero "desligado não sobra contêiner" "$($R ps -aq | wc -l)" 0; quero "nem rede" "$($R network ls | grep -c kube)" 0
$R kube on < /dev/null >/dev/null; ate "ligado de novo, tudo volta" 'k get pod banco-0 -o "jsonpath={.status.containerStatuses[0].ready}"' true; quero "com os dados" "$(k exec banco-0 -- cat /d/x)" guardado

# Com o motor parado também desliga de verdade.
kill $W; wait $W 2>/dev/null; quero "sem o motor os pods continuam" "$([ $($R ps -q | wc -l) -gt 4 ] && echo sim)" sim
$R kube off < /dev/null >/dev/null; quero "e desligar sem ele não deixa nada" "$($R ps -aq | wc -l) $($R network ls | grep -c kube)" "0 0"
$R kube on < /dev/null >/dev/null; liga; ate "volta quando o motor abre" 'k get pod banco-0 -o "jsonpath={.status.containerStatuses[0].ready}"' true; quero "ainda com os dados" "$(k exec banco-0 -- cat /d/x)" guardado

# Sem o kubectl também dá.
tem "rustdock kube get" "$($R kube get deploy < /dev/null)" web; quero "rustdock kube apply" "$($R kube apply -f cx-kt/tudo.yaml 2>&1 < /dev/null | grep -v 'sem mudança')" ""
k rollout status deploy/web --timeout=35s >/dev/null; tem "rustdock kube logs" "$($R kube logs $(k get pod -l app=web -o 'jsonpath={.items[0].metadata.name}') -c web < /dev/null)" "subiu"
k create ns outra >/dev/null; k create deployment n -n outra --image=alpine -- sleep 99 >/dev/null; k delete ns outra --timeout=35s >/dev/null; tem "apagar o namespace leva tudo" "$(k get deploy -n outra)" "No resources"
$R kube reset --sim < /dev/null >/dev/null; quero "começar do zero" "$(k get deploy,sts,pvc -A 2>&1 | grep -c web) $($R volume ls -q | wc -l)" "0 0"
$R kube off < /dev/null >/dev/null; [ "$falhas" = 0 ] || cat cx-kt/serve.txt; kill $W; wait $W 2>/dev/null
echo "falhas: $falhas"; rm -rf $C cx-kt
