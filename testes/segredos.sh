# Segredos: no disco só fechados, no contêiner só na memória. Procura os valores em toda a pasta de dados.
export RUSTDOCK_HOME=/var/tmp/ow-dock/casa-segredos RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/chaves-segredos; C=$RUSTDOCK_HOME; K=$RUSTDOCK_KEY_DIR; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
T=/var/tmp/ow-dock/tmp-segredos; falhas=0; export DOCKER_CONFIG=/var/tmp/ow-dock/docker-cli; D=$DOCKER_CONFIG/docker
rm -rf /var/tmp/ow-dock/casa-segredos /var/tmp/ow-dock/chaves-segredos /var/tmp/ow-dock/tmp-segredos; mkdir -p $T
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
# O valor puro, em base64 e em hexadecimal.
acha(){ grep -rlaF -e "$1" -e "$(printf %s "$1" | base64)" -e "$(printf %s "$1" | od -An -tx1 | tr -d ' \n')" $C 2>/dev/null | head -3; }
[ -d semente ] && cp -a semente $C
V=valor-MUITO-secreto-1; V2=valor-trocado-22
printf %s "$V" | $R secret create senha > $T/id; quero "cria" "$(wc -c < $T/id)" 33
printf %s "$V" > $C/isca; tem "a busca acha" "$(acha $V)" isca; rm $C/isca; quero "ninguém acha no disco" "$(acha $V)" ""
tem "nome repetido" "$(echo x | $R secret create senha 2>&1)" "já existe"; tem "nome ruim" "$(echo x | $R secret create ../x 2>&1)" "inválido"; tem "vazio" "$($R secret create vazio /dev/null 2>&1)" "1 byte"
head -c 600000 /dev/zero > $T/g; tem "grande demais" "$($R secret create grande $T/g 2>&1)" "500 KB"
tem "lista" "$($R secret ls)" "senha"; S=$($R secret inspect senha); tem "detalhes" "$S" '"Name": "senha"'; quero "sem o valor" "$(echo "$S" | grep -c -e cofre -e "$V")" 0
quero "lê no contêiner" "$($R run --rm --secret senha alpine cat /run/secrets/senha)" "$V"
quero "é memória e só leitura" "$($R run --rm --secret senha alpine sh -c 'grep -c "/run/secrets/senha tmpfs ro" /proc/mounts; echo x > /run/secrets/senha' 2>/dev/null)" 1
quero "dono e permissão" "$($R run --rm -u 1000 --secret source=senha,target=/app/s,uid=1000,gid=50,mode=0400 alpine sh -c 'stat -c "%u %g %a" /app/s; cat /app/s')" "1000 50 400
$V"
quero "outro usuário não lê" "$($R run --rm -u 1001 --secret senha,uid=1000,mode=0400 alpine cat /run/secrets/senha 2>/dev/null)" ""
quero "só o arquivo, sem a mesa" "$($R run --rm --secret senha alpine sh -c 'grep -c tmpfs.*segredos /proc/mounts; ls /run/secrets')" "0
senha"
quero "raiz só de leitura" "$($R run --rm --read-only --secret senha alpine cat /run/secrets/senha)" "$V"
tem "não existe" "$($R run --rm --secret nada alpine true 2>&1)" "não existe: nada"; tem "destino repetido" "$($R run --rm --secret senha --secret senha alpine true 2>&1)" "mais de uma vez"
$R run -d --name s1 --secret senha alpine sleep 300 >/dev/null; quero "nada no disco com ele ligado" "$(acha $V)" ""
quero "exec lê" "$($R exec s1 cat /run/secrets/senha)" "$V"; quero "o inspect não mostra" "$($R inspect s1 | grep -c "$V")" 0
$R commit s1 foto >/dev/null 2>&1; quero "a imagem não leva" "$($R run --rm foto cat /run/secrets/senha)" ""; $R export s1 -o $T/e.tar; quero "nem o export" "$(grep -c "$V" $T/e.tar)" 0
tem "em uso não sai" "$($R secret rm senha 2>&1)" "em uso por: s1"
tem "troca avisa" "$(printf %s "$V2" | $R secret create --trocar senha 2>&1)" "reinicie: s1"; quero "ainda o velho" "$($R exec s1 cat /run/secrets/senha)" "$V"
$R restart -t 0 s1 >/dev/null; quero "depois o novo" "$($R exec s1 cat /run/secrets/senha)" "$V2"
# compose
mkdir -p $T/p; cat > $T/p/compose.yaml <<'Y'
services:
  a: {image: alpine, command: sleep 300, secrets: [db, {source: db, target: /x/y, mode: 0400}]}
secrets: {db: {external: true, name: senha}}
Y
$R compose -f $T/p/compose.yaml up -d >/dev/null 2>&1; quero "compose" "$($R compose -f $T/p/compose.yaml exec -T a cat /run/secrets/db /x/y)" "$V2$V2"; $R compose -f $T/p/compose.yaml down -t 0 >/dev/null 2>&1
sed -i 's/senha}/nenhum}/' $T/p/compose.yaml; tem "compose sem o segredo" "$($R compose -f $T/p/compose.yaml up -d 2>&1)" "não existe: nenhum"; $R compose -f $T/p/compose.yaml down -t 0 >/dev/null 2>&1
# pela API, e as equipes
P=23795; $R team on --porta $P >/dev/null 2>&1; for u in "ana operador --equipe azul" "beto operador --equipe verde" "leo leitor --equipe azul"; do set -- $u; $R team add $1 --papel $2 $3 $4 --pasta $T >/dev/null 2>&1; done
api(){ curl -s -w ' %{http_code}' --cacert $T/rustdock-$1/ca.pem --cert $T/rustdock-$1/cert.pem --key $T/rustdock-$1/key.pem -X "$2" "https://localhost:$P$3" "${@:4}"; }
tem "ana cria" "$(api ana POST /secrets/create -d '{"Name":"da-ana","Data":"YXp1bC0xMjM0NTY="}')" " 201"; tem "ana vê" "$(api ana GET /secrets)" "da-ana"
S=$(api ana GET /secrets/da-ana); quero "sem o valor na API" "$(echo "$S" | grep -ciE 'azul-123456|YXp1bC0xMjM0NTY|cofre1')" 0
quero "ana não vê o do computador" "$(api ana GET /secrets | grep -c '"senha"')" 0; quero "beto não vê o da ana" "$(api beto GET /secrets | grep -c da-ana)" 0; tem "nem apaga" "$(api beto DELETE /secrets/da-ana)" " 404"; tem "nem repete o nome" "$(api beto POST /secrets/create -d '{"Name":"da-ana","Data":"eA=="}')" "fora da sua equipe"
tem "leitor não cria" "$(api leo POST /secrets/create -d '{"Name":"x","Data":"eA=="}')" " 403"; tem "leitor vê o nome" "$(api leo GET /secrets)" "da-ana"; tem "sem base64" "$(api ana POST /secrets/create -d '{"Name":"x","Data":"*"}')" " 400"
tem "ana apaga" "$(api ana DELETE /secrets/da-ana)" " 204"
# contas dos registros e login da empresa
echo '{"auths":{"antigo.com":{"auth":"'$(printf 'eu:conta-antiga-9' | base64)'","username":"eu"}}}' > $C/config.json; $R logout outro.com >/dev/null 2>&1; quero "conta antiga vai para o cofre" "$(acha 'eu:conta-antiga-9')" ""; tem "e continua lá" "$(cat $C/config.json)" '"sealed": "cofre1:'
# kubernetes
$R kube on --porta 7449 --rede 10.248.0.0/16 --servicos 10.96.0.0/16 >/dev/null 2>&1; cat > $T/k.yaml <<'Y'
apiVersion: v1
kind: Secret
metadata: {name: s, annotations: {copia: kube-escondido-77}}
stringData: {senha: kube-escondido-77}
---
apiVersion: v1
kind: Pod
metadata: {name: p}
spec:
  containers: [{name: c, image: alpine, command: [sleep, "300"], volumeMounts: [{name: v, mountPath: /s}]}]
  volumes: [{name: v, secret: {secretName: s}}]
Y
$R kube apply -f $T/k.yaml >/dev/null 2>&1; for i in $(seq 1 60); do k=$($R ps -q --filter label=io.kubernetes.container.name=c 2>/dev/null | head -1); [ -n "$k" ] && break; sleep 0.5; done
quero "pod lê" "$($R exec "$k" cat /s/senha 2>&1)" "kube-escondido-77"; sleep 3; quero "nem o cluster deixa no disco" "$(acha kube-escondido-77)" ""
$R kube off >/dev/null 2>&1; $R kube on >/dev/null 2>&1; for i in $(seq 1 60); do k=$($R ps -q --filter label=io.kubernetes.container.name=c 2>/dev/null | head -1); [ -n "$k" ] && break; sleep 0.5; done
quero "depois de religar" "$($R exec "$k" cat /s/senha 2>&1)" "kube-escondido-77"; $R kube off >/dev/null 2>&1
# a chave
quero "a chave é só do dono" "$(stat -c %a $K $K/*.chave | tr '\n' ' ')" "700 600 "
tem "muda de lugar" "$($R secret key $T/cofre)" "$T/cofre/"; quero "não ficou a velha" "$(ls $K)" ""; quero "ainda abre" "$($R run --rm --secret senha alpine cat /run/secrets/senha)" "$V2"
mv $T/cofre $T/longe; tem "sem a chave não abre" "$($R run --rm --secret senha alpine cat /run/secrets/senha 2>&1)" "Traga esse arquivo de volta"; tem "nem cria outra" "$(echo x | $R secret create novo 2>&1)" "Traga esse arquivo"; mv $T/longe $T/cofre
f=$(ls $C/segredos/*.json | head -1); cp $f $T/b; python3 - "$f" <<'F'
import json,sys
d=json.load(open(sys.argv[1])); s=d["sealed"]; d["sealed"]=s[:30]+("A" if s[30]!="A" else "B")+s[31:]; json.dump(d,open(sys.argv[1],"w"))
F
tem "mexido não abre" "$($R run --rm --secret senha alpine cat /run/secrets/senha 2>&1)" "não abre"; cp $T/b $f
$R rm -f s1 >/dev/null 2>&1; quero "remove" "$($R secret rm senha)" "senha"; quero "sumiu" "$($R secret ls -q)" ""
$R team off >/dev/null; for p in $(grep -hoE '"engine": *[0-9]+' $C/team/state.json $C/kube/state.json 2>/dev/null | grep -oE '[0-9]+'); do kill "$p" 2>/dev/null; done; sleep 1; $R ps -aq | xargs -r $R rm -f >/dev/null 2>&1
rm -rf /var/tmp/ow-dock/casa-segredos /var/tmp/ow-dock/chaves-segredos /var/tmp/ow-dock/tmp-segredos; echo "FALHAS: $falhas"
