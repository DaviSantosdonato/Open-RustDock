# O time: usuários, papéis, chaves e histórico, com tentativas de passar do papel.
C=casa-equipe; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-equipe; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
T=/var/tmp/ow-dock/chaves-equipe; falhas=0; P=23760
rm -rf /var/tmp/ow-dock/casa-equipe /var/tmp/ow-dock/chaves-equipe; mkdir -p $T
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
D=/var/tmp/ow-dock/docker-cli/docker; export DOCKER_CONFIG=$T/cfg; mkdir -p $T/cfg/cli-plugins; ln -s /var/tmp/ow-dock/docker-cli/plugins/docker-buildx $T/cfg/cli-plugins/
d(){ local quem=$1; shift; DOCKER_HOST=tcp://localhost:$P DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=$T/$quem timeout 40 $D "$@" 2>&1; }
pede(){ local quem=$1 metodo=$2 rota=$3; shift 3; curl -s -m 20 -w ' %{http_code}' -X "$metodo" --cacert $T/$quem/ca.pem --cert $T/$quem/cert.pem --key $T/$quem/key.pem "https://localhost:$P$rota" "$@"; }
# Põe a pasta que o comando criou em $T/NOME, que ainda não existe.
chave(){ local pasta; pasta=$(echo "$2" | grep -oE "$T/[^ ]+" | head -1); [ "$pasta" = "$T/$1" ] || mv -T "$pasta" "$T/$1"; }
[ -d semente ] && cp -a semente $C
$R image inspect alpine:latest >/dev/null 2>&1 || $R pull alpine:latest >/dev/null 2>&1

tem "começa desligado" "$($R team status)" "desligado"
tem "liga" "$($R team on --porta $P 2>&1)" "localhost:$P"
quero "só este computador" "$(ss -ltnH "sport = :$P" | awk '{print $4}' | sort -u)" "127.0.0.1:$P"
for p in leo:leitor ope:operador adm:administrador; do chave ${p%:*} "$($R team add ${p%:*} --papel ${p#*:} --pasta $T 2>&1)"; done
quero "a chave é só do dono" "$(stat -c %a $T/leo/key.pem)" 600
tem "nome repetido" "$($R team add leo --pasta $T 2>&1)" "leo"
tem "nome torto" "$($R team add ../x --pasta $T 2>&1)" "erro"

# sem chave, ou com a chave de outra autoridade
quero "sem chave" "$(curl -sk -m 5 https://localhost:$P/_ping | grep -c OK)" 0
quero "sem criptografia" "$(curl -s -m 5 http://localhost:$P/_ping | grep -c OK)" 0
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=adm -keyout $T/falsa.key -out $T/falsa.pem 2>/dev/null
quero "chave falsa" "$(curl -sk -m 5 --cert $T/falsa.pem --key $T/falsa.key https://localhost:$P/_ping | grep -c OK)" 0

# o dono prepara contêineres com poderes e um comum
$R run -d --name forte --privileged -e SENHA=segredo1 alpine sleep 600 >/dev/null 2>&1
$R run -d --name comum -e SENHA=segredo2 alpine sleep 600 >/dev/null 2>&1
$R create --name forte-pasta -v /etc:/e alpine true >/dev/null 2>&1
$R create --name forte-vol --privileged -v guardado:/g alpine true >/dev/null 2>&1

# leitor
tem "leitor lista" "$(d leo ps)" "comum"
tem "leitor vê a versão" "$(d leo version)" "Server"
v=$(d leo inspect comum); tem "leitor inspeciona" "$v" '"SENHA=***"'; nao "sem a senha" "$v" segredo2
for c in "stop comum" "rm -f comum" "exec comum id" "run --rm alpine id" "cp comum:/etc/passwd -" "export comum" "save alpine" "rmi alpine" "volume create x" "network create x" "pull alpine" "tag alpine z" "volume prune -f" "commit comum z" "rename comum z" "kill comum"; do
  tem "leitor não: $c" "$(d leo $c </dev/null | head -c 600 | tr -d '\0')" "leitor"
done

tem "leitor não: attach" "$(d leo attach comum </dev/null)" "403"

# operador
quero "operador roda" "$(d ope run --rm alpine echo oi)" oi
quero "entrada pelo cano" "$(echo ida-e-volta | d ope run -i --rm alpine cat)" ida-e-volta
quero "exec com entrada" "$(echo ida-e-volta | d ope exec -i comum cat)" ida-e-volta
quero "entrada grande" "$(head -c 20000000 /dev/zero | d ope exec -i comum wc -c)" 20000000
quero "código de saída" "$(d ope exec comum sh -c 'exit 7' >/dev/null; echo $?)" 7
tem "operador vê as variáveis do comum" "$(d ope inspect comum)" segredo2
nao "mas não as do forte" "$(d ope inspect forte)" segredo1
quero "volume" "$(d ope run --rm -v dados:/d alpine sh -c 'echo x>/d/a; cat /d/a')" x
so="só um administrador"
for o in "-v /:/h" "-v /etc:/h:ro" "-v /var/run/docker.sock:/s" "-v /pasta-nova-equipe:/h" "--mount type=bind,src=/,dst=/h" "--privileged" "--cap-add SYS_ADMIN" "--device /dev/null" "--security-opt seccomp=unconfined" "--net host" "--net container:forte" "--pid host" "--pid container:forte" "--ipc host" "--sysctl net.ipv4.ip_forward=1" "--label openworld.rustdock.kube=x" "--volumes-from forte-pasta" "--oom-score-adj -500" "-v guardado:/g"; do
  tem "operador não: $o" "$(d ope run --rm $o alpine id)" "$so"
done
quero "nem criou a pasta" "$(ls -d /pasta-nova-equipe 2>/dev/null)" ""
for c in "exec forte id" "exec --privileged comum id" "cp forte:/etc/passwd -" "export forte" "commit forte z" "rm -f forte" "rename forte z" "kill forte" "volume rm guardado"; do
  tem "operador não: $c" "$(d ope $c </dev/null | head -c 600 | tr -d '\0')" "administrador"
done
tem "operador não: attach forte" "$(d ope attach forte </dev/null)" "403"
tem "pode reiniciar o forte" "$(d ope restart -t 0 forte)" forte
# um exec criado pelo dono no forte
id=$(curl -s --unix-socket /run/rustdock.sock -H 'Content-Type: application/json' -d '{"Cmd":["id"],"AttachStdout":true}' http://x/containers/forte/exec | grep -oE '[0-9a-f]{64}')
quero "exec do dono existe" "${#id}" 64
tem "exec alheio" "$(pede ope POST /exec/$id/start -H 'Content-Type: application/json' -d '{}')" " 403"
# volume com opções que apontam para o computador
d ope volume create -o type=none -o o=bind -o device=/etc torto >/dev/null
nao "volume que aponta para fora" "$(d ope run --rm -v torto:/t alpine ls /t)" hostname
# caminhos escritos de outro jeito
for u in "/v1.43/containers/forte/exec" "//containers//forte//exec" "/containers/%66orte/exec" "/containers/forte/exec/" "/v1.43/v1.43/containers/forte/exec"; do
  r=$(pede ope POST "$u" --path-as-is -H 'Content-Type: application/json' -d '{"Cmd":["id"]}'); case "$r" in *" 403"|*" 404"|*" 400") echo "ok    rota torta $u";; *) falhas=$((falhas+1)); echo "FALHA rota torta $u: $r";; esac
done
tem "rota que não existe" "$(pede ope POST /swarm/init -d '{}')" " 403"
tem "leitor com outro método" "$(pede leo PATCH /containers/comum/json)" " 403"

# build
mkdir -p $T/b; printf 'FROM alpine\nRUN echo feito > /f\nCMD cat /f\n' > $T/b/Dockerfile
d ope build -t loja:1 $T/b >/dev/null; quero "build novo" "$(d ope run --rm loja:1)" feito
DOCKER_BUILDKIT=0 d ope build --no-cache -t loja:2 $T/b >/dev/null; quero "build antigo" "$(d ope run --rm loja:2)" feito
tem "leitor não constrói" "$(d leo build $T/b)" "leitor"
printf 'FROM alpine\nRUN --network=host id\n' > $T/b/Dockerfile
tem "build com a rede do computador" "$(d ope build --no-cache $T/b)" "administrador"
tem "e pelo jeito antigo" "$(DOCKER_BUILDKIT=0 d ope build --no-cache --network host $T/b)" "administrador"
echo "segredo-do-dono" > $T/fora; mkdir $T/b2; ln -s ../../../../../../..$T/fora $T/b2/Dockerfile
tar c -C $T/b2 Dockerfile > $T/b.tar
nao "Dockerfile que aponta para fora" "$(pede ope POST /build -H 'Content-Type: application/x-tar' --data-binary @$T/b.tar)" "segredo-do-dono"
nao "Dockerfile com .." "$(pede ope POST "/build?dockerfile=../../../../../../../..$T/fora" -H 'Content-Type: application/x-tar' --data-binary @$T/b.tar)" "segredo-do-dono"

# administrador
tem "administrador pode" "$(d adm run --rm --privileged -v /etc:/h alpine ls /h/hostname)" hostname

# mudanças valem na hora, até com a conversa aberta
DOCKER_HOST=tcp://localhost:$P DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=$T/ope timeout 30 $D exec comum sleep 25 >/dev/null 2>&1 & longo=$!
sleep 2; antes=$SECONDS; $R team block ope >/dev/null; wait $longo
quero "bloqueado cai na hora" "$([ $((SECONDS-antes)) -lt 6 ] && echo sim || echo $((SECONDS-antes))s)" sim
tem "bloqueado não entra" "$(d ope ps)" "não vale mais"
$R team unblock ope >/dev/null; tem "volta" "$(d ope ps)" comum
$R team role ope leitor >/dev/null; tem "virou leitor" "$(d ope stop comum)" leitor
$R team role ope operador >/dev/null
mv -T $T/ope $T/velha; chave ope "$($R team renew ope --pasta $T 2>&1)"
tem "chave antiga não vale" "$(d velha ps)" "não vale mais"; tem "a nova vale" "$(d ope ps)" comum
$R team rm leo >/dev/null; tem "apagado não entra" "$(d leo ps)" "não vale mais"

# gente junto
juntos=""; for i in $(seq 1 20); do d ope ps -q > $T/j$i & juntos="$juntos $!"; done; wait $juntos
quero "vinte juntos" "$(cat $T/j* | grep -cE '^[0-9a-f]{12}$')" "$((20*$($R ps -q | wc -l)))"

# histórico
h=$($R team history -n 500); j=$($R team history -n 500 --json)
tem "diz quem" "$h" "ope"; tem "diz o que foi negado" "$($R team history --negados -n 500)" "leo"
tem "o dono também" "$h" "este computador"; tem "conta o build" "$j" "loja:1"
nao "sem senhas" "$j" segredo
quero "cada linha é JSON" "$(echo "$j" | python3 -c 'import sys,json;[json.loads(l) for l in sys.stdin];print("sim")')" sim
quero "só o dono lê" "$(stat -c %a $C/team/history.jsonl)" 600

# cai e volta; porta ocupada
pid=$(grep -oE '"engine": *[0-9]+' $C/team/state.json | grep -oE '[0-9]+'); kill -9 "$pid"; sleep 1
quero "caiu mesmo" "$(ss -ltnH "sport = :$P" | wc -l)" 0
tem "religa depois de cair" "$($R team on 2>&1; $R team status)" "ligado na porta $P"
tem "as chaves continuam" "$(d ope ps -a)" comum
python3 -c "import socket,time;s=socket.socket();s.bind(('127.0.0.1',23761));s.listen();time.sleep(20)" & ocupa=$!; sleep 0.5
tem "porta ocupada avisa" "$($R team on --porta 23761 2>&1)" "23761"; kill $ocupa 2>/dev/null; wait $ocupa 2>/dev/null
tem "abre na rede" "$($R team on --porta $P --rede 2>&1)" "outros computadores"
ip=$(hostname -I | awk '{print $1}')
quero "pelo endereço da rede" "$(curl -s -m 10 --cacert $T/ope/ca.pem --cert $T/ope/cert.pem --key $T/ope/key.pem https://$ip:$P/_ping)" OK
tem "desliga" "$($R team off)" "desligado"
quero "parou de atender" "$(ss -ltnH "sport = :$P" | wc -l)" 0
$R rm -f forte comum forte-pasta forte-vol >/dev/null 2>&1
pid=$(grep -oE '"engine": *[0-9]+' $C/team/state.json | grep -oE '[0-9]+'); [ -n "$pid" ] && kill "$pid" 2>/dev/null
rm -rf /var/tmp/ow-dock/casa-equipe /var/tmp/ow-dock/chaves-equipe; echo "FALHAS: $falhas"
