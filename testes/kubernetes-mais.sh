# O resto do Kubernetes: o que o aplicativo pede, portas do computador, CronJob, cópia de arquivos e esvaziar o nó.
# Usa o `kubectl` oficial, como o kubernetes.sh, com outra porta e outras faixas.
C=casa-km; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
KE="/mnt/c/Program Files/Docker/Docker/resources/bin/kubectl.exe"; [ -x "$KE" ] || { echo "falta o kubectl oficial"; exit 1; }
rm -rf $C cx-km; cp -a semente $C; mkdir -p cx-km/s; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
k(){ timeout ${T:-40} "$KE" --server=https://127.0.0.1:7444 --token="$CHAVE" --insecure-skip-tls-verify "$@" < ${E:-/dev/null} 2>&1 | tr -d '\r'; }
ate(){ for _ in $(seq ${V:-60}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
liga(){ $R serve --socket cx-km/s/x >cx-km/serve.txt 2>&1 < /dev/null & W=$!; sleep 1; }
liga; tem "liga" "$($R kube on --porta 7444 --rede 10.247.0.0/16 --servicos 10.99.0.0/16 < /dev/null)" "https://127.0.0.1:7444"
CHAVE=$($R kube config | sed -n 's/ *token: //p')
# O Windows leva um instante para enxergar uma porta nova do WSL.
ate "o nó" 'k get nodes | grep -c " Ready "' 1
pede(){ echo "$1" | $R __desktop-api 2>&1; }

cat > cx-km/tudo.yaml <<'Y'
apiVersion: batch/v1
kind: CronJob
metadata: {name: minuto}
spec: {schedule: "* * * * *", jobTemplate: {spec: {template: {spec: {restartPolicy: Never, containers: [{name: c, image: alpine, command: [echo, disparou]}]}}}}}
---
apiVersion: v1
kind: ConfigMap
metadata: {name: ajustes}
data: {a: um}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web}
spec:
  replicas: 1
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      terminationGracePeriodSeconds: 0
      containers:
      - name: web
        image: alpine
        command: [sh, -c, "while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\noi\\n' | nc -l -p 8080 >/dev/null; done"]
        volumeMounts: [{name: junto, mountPath: /junto}]
      volumes: [{name: junto, projected: {sources: [{configMap: {name: ajustes}}, {downwardAPI: {items: [{path: nome, fieldRef: {fieldPath: metadata.name}}]}}]}}]
---
apiVersion: v1
kind: Service
metadata: {name: web}
spec: {type: LoadBalancer, selector: {app: web}, ports: [{port: 18444, targetPort: 8080}]}
---
apiVersion: v1
kind: Pod
metadata: {name: porta}
spec: {terminationGracePeriodSeconds: 0, containers: [{name: p, image: alpine, ports: [{containerPort: 8080, hostPort: 18445}], command: [sh, -c, "while true; do printf 'HTTP/1.0 200 OK\\r\\n\\r\\nporta\\n' | nc -l -p 8080 >/dev/null; done"]}]}
---
apiVersion: v1
kind: Pod
metadata: {name: fala}
spec: {terminationGracePeriodSeconds: 0, containers: [{name: f, image: alpine, command: [sh, -c, "while true; do echo falando; sleep 1; done"]}]}
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: banco}
spec:
  serviceName: banco
  selector: {matchLabels: {app: banco}}
  template:
    metadata: {labels: {app: banco}}
    spec: {terminationGracePeriodSeconds: 0, containers: [{name: b, image: alpine, command: [sleep, "9999"], volumeMounts: [{name: dados, mountPath: /d}]}]}
  volumeClaimTemplates: [{metadata: {name: dados}, spec: {accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Gi}}}}]
Y
# O que a tela pede.
tem "aplicar pela tela" "$(pede "{\"action\":\"kube_apply\",\"file\":\"$PWD/cx-km/tudo.yaml\"}")" "7 objetos aplicados"
tem "pronto" "$(k rollout status deploy/web --timeout=35s; k rollout status sts/banco --timeout=35s)" "successfully"
S=$(pede '{"action":"snapshot"}'); tem "a tela vê ligado" "$S" '"state":"on"'; tem "e os pods" "$S" '"name":"banco-0"'; tem "e o contêiner marcado" "$S" '"kube":true'
tem "aumentar as cópias" "$(pede '{"action":"kube_scale","kind":"Deployment","ns":"default","name":"web","replicas":2}')" "com 2 cópias"; ate "são duas" 'k get deploy web -o "jsonpath={.status.readyReplicas}"' 2
N=$(k get pod -l app=web -o name | sort | head -1); tem "trocar os pods" "$(pede '{"action":"kube_restart","kind":"Deployment","ns":"default","name":"web"}')" '"ok":true'
tem "trocou" "$(k rollout status deploy/web --timeout=35s)" "successfully"; ate "são outros" 'k get pod -l app=web -o name | grep -c "$N"' 0

# O volume de um banco não sai por engano.
V1=$($R volume ls -q | head -1); tem "volume do cluster protegido" "$(pede "{\"action\":\"remove_volume\",\"name\":\"$V1\"}")" "Kubernetes (default/dados-banco-0)"
$R volume prune -a -f < /dev/null >/dev/null 2>&1; quero "nem na limpeza" "$($R volume ls -q | wc -l)" 1

ate "LoadBalancer" 'curl -s -m3 http://127.0.0.1:18444' oi; ate "hostPort" 'curl -s -m3 http://127.0.0.1:18445' porta
ate "só os novos" 'k get pod -l app=web -o name | wc -l' 2; P=$(k get pod -l app=web -o 'jsonpath={.items[0].metadata.name}')
quero "volume com várias origens" "$(k exec $P -- sh -c 'cat /junto/a; echo; cat /junto/nome')" "um
$P"
echo copiado > cx-km/vai; k cp cx-km/vai banco-0:/d/veio >/dev/null; quero "copia para o pod" "$(k exec banco-0 -- cat /d/veio)" copiado
k cp banco-0:/d/veio cx-km/volta >/dev/null; quero "e de volta" "$(cat cx-km/volta)" copiado
tem "attach" "$(T=4 k attach fala)" falando
k drain open-rustdock --ignore-daemonsets --delete-emptydir-data --force --timeout=30s > cx-km/drena; tem "esvaziar o nó" "$(cat cx-km/drena)" "drained"
k uncordon open-rustdock >/dev/null; tem "e voltar" "$(k rollout status deploy/web --timeout=35s)" "successfully"
V=300; ate "CronJob dispara no minuto" 'k get jobs | grep -c "^minuto-.*Complete"  | sed "s/[1-9][0-9]*/sim/"' sim
# O drain leva os pods dos Jobs que já tinham disparado: vale um que ainda tem pod.
ate "e o que ele escreveu" 'k logs $(k get pods -o name | grep pod/minuto- | tail -1)' disparou
tem "remover pela tela" "$(pede '{"action":"kube_delete","kind":"CronJob","ns":"default","name":"minuto"}')" '"ok":true'
tem "desligar pela tela" "$(pede '{"action":"kube_off"}')" '"ok":true'; tem "a tela vê desligado" "$(pede '{"action":"snapshot"}')" '"kube":{"error":"","state":"off"'
$R kube reset --sim < /dev/null >/dev/null; quero "do zero, sem volume" "$($R volume ls -q | wc -l)" 0
[ "$falhas" = 0 ] || cat cx-km/serve.txt; kill $W; wait $W 2>/dev/null
echo "falhas: $falhas"; rm -rf $C cx-km
