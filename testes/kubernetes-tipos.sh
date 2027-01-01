# Tipos novos (CRD) e escala automática.
# Usa o `kubectl` oficial, com porta e faixas só dele.
C=casa-kt; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
KE="/mnt/c/Program Files/Docker/Docker/resources/bin/kubectl.exe"; [ -x "$KE" ] || { echo "falta o kubectl oficial"; exit 1; }
rm -rf $C cx-kt; cp -a semente $C; mkdir -p cx-kt/s; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
k(){ timeout ${T:-40} "$KE" --server=https://127.0.0.1:7447 --token="$CHAVE" --insecure-skip-tls-verify "$@" < ${E:-/dev/null} 2>&1 | tr -d '\r'; }
ate(){ for _ in $(seq ${V:-60}); do [ "$(eval "$2")" = "$3" ] && { echo "ok    $1 (${SECONDS}s)"; return; }; sleep 0.25; done; falhas=$((falhas+1)); echo "FALHA $1: ficou em [$(eval "$2")], queria [$3]"; }
aplica(){ cat > cx-kt/a.yaml; E=cx-kt/a.yaml k apply -f -; }
liga(){ $R serve --socket cx-kt/s/x >cx-kt/serve.txt 2>&1 < /dev/null & W=$!; sleep 1; }
liga; tem "liga" "$($R kube on --porta 7447 --rede 10.250.0.0/16 --servicos 10.102.0.0/16 --porta-http 18680 --porta-https 18643 < /dev/null)" "https://127.0.0.1:7447"
CHAVE=$($R kube config | sed -n 's/ *token: //p')
ate "o nó" 'k get nodes | grep -c " Ready "' 1

cat > cx-kt/crd.yaml <<'Y'
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: copias.loja.com}
spec:
  group: loja.com
  scope: Namespaced
  names: {plural: copias, kind: Copia, shortNames: [cp], categories: [all]}
  versions:
  - name: v1beta1
    served: true
    storage: false
    schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}
  - name: v1
    served: true
    storage: true
    subresources: {status: {}, scale: {specReplicasPath: .spec.vezes, statusReplicasPath: .status.vezes}}
    additionalPrinterColumns:
    - {name: Onde, type: string, jsonPath: .spec.onde}
    - {name: Pronta, type: string, jsonPath: '.status.conditions[?(@.type=="Ready")].status'}
    - {name: Idade, type: date, jsonPath: .metadata.creationTimestamp}
    schema:
      openAPIV3Schema:
        type: object
        required: [spec]
        properties:
          spec:
            type: object
            required: [onde]
            properties:
              onde: {type: string, pattern: '^[a-z]+$', description: Para onde vai a copia}
              vezes: {type: integer, minimum: 1, maximum: 5, default: 2}
              lista: {type: array, items: {type: string}}
          status: {type: object, x-kubernetes-preserve-unknown-fields: true}
Y
copia(){ printf 'apiVersion: loja.com/%s\nkind: Copia\nmetadata: {name: %s}\nspec: {onde: %s%s}\n' "${4:-v1}" "$1" "$2" "$3"; }
echo "== CRD"
tem "ensina um tipo" "$(E=cx-kt/crd.yaml k apply -f -)" "created"
tem "aceito" "$(k wait --for=condition=Established crd/copias.loja.com --timeout=10s)" "condition met"
tem "o kubectl explica" "$(k explain copia.spec.onde)" "Para onde vai a copia"
tem "cria" "$(copia um nuvem ', lista: [a, b]' | aplica)" "copia.loja.com/um created"
quero "completa o que falta" "$(k get cp um -o 'jsonpath={.spec.vezes}')" 2
tem "nega o texto errado" "$(copia dois NUVEM | aplica)" "should match"
tem "nega número fora" "$(copia dois casa ', vezes: 9' | aplica)" "less than or equal to 5"
tem "nega campo que não existe" "$(copia dois casa ', vezez: 1' | aplica)" 'unknown field "spec.vezez"'
tem "nega sem o obrigatório" "$(echo '{"apiVersion":"loja.com/v1","kind":"Copia","metadata":{"name":"x"},"spec":{}}' | aplica)" "spec.onde: Required value"
tem "muda" "$(copia um disco ', lista: [c]' | aplica)" configured
quero "e a lista é trocada" "$(k get copia um -o 'jsonpath={.spec.onde} {.spec.lista}')" 'disco ["c"]'
tem "aplicar igual não muda" "$(copia um disco ', lista: [c]' | aplica)" unchanged
k patch copia um --subresource=status --type=merge -p '{"status":{"vezes":2,"conditions":[{"type":"Ready","status":"True"}]},"spec":{"onde":"outro"}}' >/dev/null
quero "o estado é à parte" "$(k get copia um -o 'jsonpath={.spec.onde} {.status.vezes}')" "disco 2"
k patch copia um --type=merge -p '{"status":{"vezes":7}}' >/dev/null; quero "e só muda pelo caminho dele" "$(k get copia um -o 'jsonpath={.status.vezes}')" 2
quero "colunas" "$(k get copias | tr -s ' ' | cut -d' ' -f1-3 | tr '\n' ';')" "NAME ONDE PRONTA;um disco True;"
tem "está no get all" "$(k get all)" "copia.loja.com/um"
k scale copia um --replicas=4 >/dev/null; quero "scale" "$(k get copia um -o 'jsonpath={.spec.vezes}')" 4
tem "scale também é conferido" "$(k scale copia um --replicas=40)" "less than or equal to 5"
quero "a outra versão mostra o mesmo" "$(k get copias.v1beta1.loja.com um -o 'jsonpath={.apiVersion} {.spec.onde}')" "loja.com/v1beta1 disco"
k get copias -w -o name > cx-kt/olha.txt & sleep 1; copia dois casa | aplica >/dev/null; k delete copia dois >/dev/null; sleep 0.5
quero "acompanha" "$(grep -c dois cx-kt/olha.txt)" 2
# Um tipo com nome de outro que já existe não se mistura com ele.
aplica <<'Y' >/dev/null
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: services.nuvem.com}
spec: {group: nuvem.com, scope: Namespaced, names: {plural: services, kind: Service}, versions: [{name: v1, served: true, storage: true, schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}}]}
Y
echo '{"apiVersion":"nuvem.com/v1","kind":"Service","metadata":{"name":"kubernetes"},"spec":{"x":1}}' | aplica >/dev/null
k delete services.nuvem.com kubernetes >/dev/null
quero "o Service de verdade ficou" "$(k get svc kubernetes -o 'jsonpath={.spec.ports[0].port}') $(k get services.nuvem.com -o name | wc -l)" "443 0"
tem "grupo do Kubernetes não se toma" "$(sed 's/loja\.com/apps/g; s/name: copias\.apps/name: copias.apps/' cx-kt/crd.yaml | aplica)" "Invalid value"
# Quem é de um objeto novo sai com ele; quem tem trava espera.
U=$(k get copia um -o 'jsonpath={.metadata.uid}')
echo "{\"apiVersion\":\"v1\",\"kind\":\"ConfigMap\",\"metadata\":{\"name\":\"filho\",\"ownerReferences\":[{\"apiVersion\":\"loja.com/v1\",\"kind\":\"Copia\",\"name\":\"um\",\"uid\":\"$U\"}]}}" | aplica >/dev/null
sleep 1.5; quero "o filho fica com o pai" "$(k get cm filho -o name)" "configmap/filho"
k patch copia um --type=merge -p '{"metadata":{"finalizers":["loja.com/trava"]}}' >/dev/null; k delete copia um --wait=false >/dev/null
quero "a trava segura" "$(k get copia um -o name)" "copia.loja.com/um"
k patch copia um --type=merge -p '{"metadata":{"finalizers":null}}' >/dev/null; ate "solta, sai" 'k get copia -o name | wc -l' 0; ate "e leva o filho" 'k get cm filho -o name --ignore-not-found | wc -l' 0
# Pelo nosso comando, com o tipo e o objeto no mesmo arquivo.
{ sed 's/copias/fotos/g; s/Copia/Foto/g; s/\[cp\]/[ft]/' cx-kt/crd.yaml; echo ---; copia f1 album | sed 's/Copia/Foto/'; } > cx-kt/foto.yaml
tem "rustdock kube apply" "$($R kube apply -f cx-kt/foto.yaml 2>&1 < /dev/null | tr '\n' ' ')" "fotos.loja.com/f1 criado"
tem "rustdock kube get" "$($R kube get ft 2>&1 < /dev/null)" album
k create ns some >/dev/null; copia x casa | sed 's/name: x/name: x, namespace: some/' | aplica >/dev/null; k delete ns some --timeout=15s >/dev/null; quero "o namespace leva os dele" "$(k get copias -A -o name | wc -l)" 0
copia fica casa | aplica >/dev/null

echo "== Escala automática"
aplica <<'Y' >/dev/null
apiVersion: apps/v1
kind: Deployment
metadata: {name: forno}
spec:
  selector: {matchLabels: {app: forno}}
  template:
    metadata: {labels: {app: forno}}
    spec: {terminationGracePeriodSeconds: 0, containers: [{name: c, image: alpine, resources: {requests: {cpu: 100m}, limits: {cpu: 300m}}, command: [sh, -c, "while true; do [ -f /tmp/q ] || sleep 0.2; done"]}]}
---
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata: {name: forno}
spec: {scaleTargetRef: {apiVersion: apps/v1, kind: Deployment, name: forno}, minReplicas: 1, maxReplicas: 3, metrics: [{type: Resource, resource: {name: cpu, target: {type: Utilization, averageUtilization: 50}}}], behavior: {scaleDown: {stabilizationWindowSeconds: 0}}}
Y
V=80 ate "mede" 'k get hpa forno -o "jsonpath={.status.conditions[?(@.type==\"ScalingActive\")].status}"' True
quero "parado, um só" "$(k get deploy forno -o 'jsonpath={.spec.replicas}')" 1
POD=$(k get pods -l app=forno -o name | head -1); k exec $POD -- touch /tmp/q >/dev/null
V=120 ate "com trabalho, sobe até o limite" 'k get deploy forno -o "jsonpath={.spec.replicas}"' 3
tem "e conta por quê" "$(k get events | grep SuccessfulRescale)" "above target"
tem "colunas" "$(k get hpa forno | tr -s ' ')" "Deployment/forno cpu: "
k exec $POD -- rm /tmp/q >/dev/null; V=160 ate "sem trabalho, desce" 'k get deploy forno -o "jsonpath={.spec.replicas}"' 1
quero "kubectl autoscale" "$(k autoscale deploy forno --name=outro --min=2 --max=4 --cpu=80% | grep -c autoscaled)" 1; k delete hpa forno >/dev/null
V=80 ate "respeita o mínimo" 'k get deploy forno -o "jsonpath={.spec.replicas}"' 2
tem "medida que não temos é recusada" "$(k get hpa outro -o json | sed 's/"type": "Resource"/"type": "External"/; s/"name": "outro"/"name": "x"/' | aplica)" "CPU e memória"

echo "== Religar"
kill -9 $W; wait $W 2>/dev/null; liga; ate "voltou" 'k get nodes | grep -c " Ready "' 1
ate "os tipos e os objetos continuam" 'k get copia fica -o "jsonpath={.spec.onde}"' casa
k delete crd copias.loja.com --timeout=15s >/dev/null; tem "apagar o tipo" "$(k get copias)" "the server could not find"
k get crd -o name | grep -q copias && echo "FALHA a definição ficou" && falhas=$((falhas+1))
$R kube off >/dev/null 2>&1; kill $W 2>/dev/null; wait $W 2>/dev/null
echo "== $falhas falhas em ${SECONDS}s"; [ $falhas = 0 ]
