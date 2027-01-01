# O login da empresa, com uma empresa de mentira (empresa.py): OIDC, LDAP e tentativas de entrar sem direito.
C=casa-empresa; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-empresa; R=/var/tmp/ow-dock/src/target/debug/rustdock; M=/var/tmp/ow-dock/src/testes/empresa.py; cd /var/tmp/ow-dock || exit 1
T=/var/tmp/ow-dock/chaves-empresa; falhas=0; P=23780; L=23789
rm -rf /var/tmp/ow-dock/casa-empresa /var/tmp/ow-dock/chaves-empresa; mkdir -p $T
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
export DOCKER_CONFIG=/var/tmp/ow-dock/docker-cli; D=$DOCKER_CONFIG/docker
d(){ local quem=$1; shift; DOCKER_HOST=tcp://localhost:$P DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=$T/$quem timeout 40 $D "$@" 2>&1; }
ldap(){ local pasta=$1 nome=$2 senha=$3; shift 3; printf '%s\n' "$senha" | timeout 30 $R team login localhost:$P --confere $cod --usuario "$nome" --senha-stdin --pasta $T/$pasta "$@" 2>&1; }
muda(){ curl -s -d "$1" http://localhost:$L/muda >/dev/null; }
oidc(){ timeout 30 $R team login localhost:$P --confere $cod --pasta $T/$1 </dev/null 2>&1; }
sem(){ curl -s -m 20 -w ' %{http_code}' --cacert $C/team/ca.pem "https://localhost:$P$1" "${@:2}" 2>&1; }
[ -d semente ] && cp -a semente $C
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=empresa -keyout $T/emp-ca.key -out $T/emp-ca.pem 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj /CN=localhost -keyout $T/emp.key -out $T/emp.csr 2>/dev/null
openssl x509 -req -in $T/emp.csr -CA $T/emp-ca.pem -CAkey $T/emp-ca.key -CAcreateserial -days 2 -extfile <(echo subjectAltName=DNS:localhost) -out $T/emp.pem 2>/dev/null

$R team on --porta $P >/dev/null 2>&1; $R team add rui --papel administrador --pasta $T >/dev/null 2>&1
quero "sem login da empresa, sem chave não passa" "$(sem /login | grep -c ca)" 0
tem "status desligado" "$($R team sso status)" "desligado"

# LDAP
python3 $M ldap 23636 $T/emp.pem $T/emp.key > $T/ldaps.log 2>&1 & um=$!; python3 $M ldap 23637 $T/emp.pem $T/emp.key starttls > $T/start.log 2>&1 & dois=$!; python3 $M oidc $L & tres=$!; sleep 1
liga(){ local end=$1; shift; echo "${SENHA:-s3}" | $R team sso ldap --endereco $end --base dc=x --conta cn=consulta --senha-stdin "$@" 2>&1; }
tem "autoridade desconhecida" "$(liga ldaps://localhost:23636 --grupo ti=operador)" "erro"
tem "senha de consulta errada" "$(SENHA=outra liga ldaps://localhost:23636 --ca $T/emp-ca.pem --grupo ti=operador)" "conta de consulta"
tem "papel que não existe" "$(liga ldaps://localhost:23636 --ca $T/emp-ca.pem --grupo ti=chefe)" "não existe o papel"
tem "endereço sem ldap" "$(liga http://localhost --grupo ti=operador)" "ldaps://"
quero "nada ficou guardado" "$($R team sso status)" "Login da empresa: desligado"
S=$(liga ldaps://localhost:23636 --ca $T/emp-ca.pem --grupo cn=ti,ou=grupos,dc=x=operador:loja --grupo vendas=leitor); tem "liga" "$S" "Login da empresa ligado"
cod=$(echo "$S" | grep -oE '[0-9a-f]{64}'); quero "mostra o código" "${#cod}" 64; sleep 1
quero "o segredo é só do dono" "$(stat -c %a $C/team/company.json)" 600
tem "a ana entra" "$(ldap ana ana senha-ana)" "ana entrou como operador, na equipe loja"
tem "a chave serve" "$(d ana run --rm alpine echo oi)" "oi"; quero "chave só do dono" "$(stat -c %a $T/ana/key.pem)" 600
tem "o beto entra pelo grupo que o lista" "$(ldap beto beto senha-beto)" "beto entrou como leitor"
tem "e é só leitor" "$(d beto run --rm alpine id)" "leitor"
tem "na lista" "$($R team ls)" "ana"
tem "senha errada" "$(ldap x ana errada)" "incorretos"; tem "senha vazia" "$(ldap x ana '')" "incorretos"
tem "não existe" "$(ldap x ninguem senha)" "incorretos"; tem "pedaço de filtro" "$(ldap x '*)(uid=ana' senha-ana)" "incorretos"; tem "dois iguais" "$(ldap x dois x1)" "incorretos"
tem "mesmo nome de quem é daqui" "$(ldap x rui senha-rui)" "nenhum grupo"
liga ldaps://localhost:23636 --ca $T/emp-ca.pem --grupo ti=operador:loja --grupo '*=leitor' >/dev/null
tem "nem com qualquer pessoa" "$(ldap x rui senha-rui)" "outra pessoa chamada rui"; tem "o rui daqui segue" "$(d rustdock-rui ps)" "CONTAINER"
tem "código errado" "$(printf 'senha-ana\n' | $R team login localhost:$P --confere ${cod//a/b} --usuario ana --senha-stdin --pasta $T/x 2>&1)" "não é o servidor certo"
tem "sem conferir, sem terminal" "$(printf 'x\n' | $R team login localhost:$P --usuario ana --senha-stdin --pasta $T/x 2>&1)" "confira o código"
quero "não deixou chave" "$(ls $T/x/key.pem 2>/dev/null)" ""
mudou=$(md5sum < $T/ana/cert.pem); cp -r $T/ana $T/ana-velha; tem "entrar de novo, sem conferir" "$(printf 'senha-ana\n' | $R team login localhost:$P --usuario ANA --senha-stdin --pasta $T/ana 2>&1)" "ana entrou"
nao "a chave é outra" "$(md5sum < $T/ana/cert.pem)" "$mudou"; tem "a velha caiu" "$(d ana-velha ps)" "não vale mais"; tem "a nova vale" "$(d ana ps)" "CONTAINER"
tem "papel vem da empresa" "$($R team role ana administrador 2>&1)" "grupos de lá"; tem "equipe também" "$($R team group ana escola 2>&1)" "grupos de lá"; tem "e a chave" "$($R team renew ana --pasta $T 2>&1)" "pela empresa"
$R team block ana >/dev/null; tem "bloqueada não entra" "$(d ana ps)" "não vale mais"; tem "nem pela empresa" "$(ldap ana ana senha-ana)" "bloqueado"; $R team unblock ana >/dev/null
for i in 1 2 3 4 5 6; do S=$(ldap x beto errada$i); done; tem "quem insiste espera" "$S" "tentativas demais"; tem "até com a senha certa" "$(ldap x beto senha-beto)" "tentativas demais"

# sem chave, só o login
for rota in "/_ping" "/containers/json" "/v1.43/info" "/login/../containers/json" "/loginx"; do tem "sem chave: $rota" "$(sem $rota --path-as-is)" " 404"; done
tem "criar sem chave" "$(sem /containers/create -d '{"Image":"alpine"}')" " 404"
tem "pedido torto" "$(sem /login/password -d '{')" " 400"; tem "método de outro login" "$(sem /login/wait -d '{"id":"x"}')" " 404"
head -c 200000 /dev/zero | tr '\0' a > $T/grande; nao "pedido grande" "$(sem /login/password --data-binary @$T/grande)" " 200"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=ana -keyout $T/falsa.key -out $T/falsa.pem 2>/dev/null
quero "chave falsa continua fora" "$(curl -sk -m 5 --cert $T/falsa.pem --key $T/falsa.key https://localhost:$P/login | grep -c ca)" 0

# StartTLS, e uma senha que nunca vai aberta
tem "liga com StartTLS" "$(liga ldap://localhost:23637 --ca $T/emp-ca.pem --grupo ti=operador)" "ligado"
tem "a chave de outra empresa caiu" "$(d ana ps)" "não vale mais"
S=$(ldap ana ana senha-ana); tem "não troca de dono sozinha" "$S" "outra pessoa chamada ana"
$R team rm ana >/dev/null; tem "depois de apagada, entra" "$(ldap ana ana senha-ana)" "ana entrou como operador"
quero "senha aberta" "$(cat $T/start.log $T/ldaps.log | grep -c 'SEM CRIPTOGRAFIA')" 0
kill $um $dois; wait $um $dois 2>/dev/null; tem "empresa fora do ar" "$(ldap x ana senha-ana)" "não deu para entrar pela empresa agora"; tem "quem já entrou continua" "$(d ana ps)" "CONTAINER"

# OIDC
lo(){ echo segredo-app | $R team sso oidc --endereco $1 --cliente app --com-segredo --senha-stdin --grupo ti=operador:loja --grupo chefia=administrador 2>&1; }
tem "sem HTTPS" "$(lo http://empresa.com)" "https://"; muda '{"troca":{"emissor":"http://outro"}}'; tem "emissor trocado" "$(lo http://localhost:$L)" "endereço certo"
muda '{"troca":{},"pessoa":{"nome":"lia@empresa.com","sub":"77","groups":["ti"]}}'; tem "liga OIDC" "$(lo http://localhost:$L)" "ligado"
tem "trocar de login derruba os outros" "$(d ana ps)" "não vale mais"
S=$(oidc lia); tem "mostra o código da pessoa" "$S" "ABCD-EFGH"; tem "a lia entra" "$S" "lia entrou como operador, na equipe loja"; tem "a chave dela serve" "$(d lia ps)" "CONTAINER"
muda '{"pessoa":{"nome":"lia","sub":"78","groups":["chefia"]}}'; tem "outra conta com o mesmo nome" "$(oidc x)" "outra pessoa chamada lia"
muda '{"pessoa":{"nome":"gil","sub":"79","groups":["rh"]}}'; tem "sem grupo não entra" "$(oidc x)" "nenhum grupo"
muda '{"pessoa":{"nome":"gil","sub":"79","groups":["chefia"]},"troca":{"sub_eu":"1"}}'; tem "grupos de outra pessoa" "$(oidc x)" "nenhum grupo"
muda '{"pessoa":"negou","troca":{}}'; tem "recusou na página" "$(oidc x)" "não deu para entrar"
for t in '{"aud":"outro"}' '{"iss":"http://x"}' '{"exp":1}' '{"sub":""}'; do muda "{\"pessoa\":{\"nome\":\"gil\",\"sub\":\"79\",\"groups\":[\"chefia\"]},\"troca\":{\"token\":$t}}"; tem "resposta errada $t" "$(oidc x)" "não deu para entrar"; done
kill $tres; wait $tres 2>/dev/null

# a hora de acabar
python3 - $C/team/users.json <<'F'
import json,sys
u=json.load(open(sys.argv[1])); u["lia"]["ends"]=1; json.dump(u,open(sys.argv[1],"w"))
F
tem "acabou a hora" "$(d lia ps)" "não vale mais"
j=$($R team history -n 500 --json); tem "o histórico conta" "$j" "entrar pela empresa"; tem "com o motivo" "$j" "tentativas demais"
for s in senha-ana errada1 segredo-app s3\"; do nao "sem segredos" "$j" "$s"; done
tem "desliga" "$($R team sso off)" "desligado"; sleep 1; quero "sem chave não passa mais" "$(sem /login | grep -c ca)" 0
$R team off >/dev/null; pid=$(grep -oE '"engine": *[0-9]+' $C/team/state.json | grep -oE '[0-9]+'); [ -n "$pid" ] && kill "$pid" 2>/dev/null
rm -rf /var/tmp/ow-dock/casa-empresa /var/tmp/ow-dock/chaves-empresa; echo "FALHAS: $falhas"
