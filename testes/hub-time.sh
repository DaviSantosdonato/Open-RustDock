# O Hub do time: pela rede, com senha, cada equipe com as suas imagens, e tentativas de burlar.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-hubtime; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
C=casa-hubtime; T=/var/tmp/ow-dock/chaves-hubtime; falhas=0; P=5071; N=5471
rm -rf /var/tmp/ow-dock/casa-hubtime /var/tmp/ow-dock/chaves-hubtime /var/tmp/ow-dock/casa-hubtime-2; mkdir -p $T
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
[ -d semente ] && cp -a semente $C
$R image inspect alpine:latest >/dev/null 2>&1 || $R pull alpine:latest >/dev/null 2>&1

# abrir
tem "liga só aqui" "$($R hub on --porta $P 2>&1)" "só para este computador"
quero "a porta do time fica fechada" "$(ss -ltnH "sport = :$N" | wc -l)" 0
tem "abre para o time" "$($R hub on --rede --porta-rede $N 2>&1)" "com senha"
A=$($R hub status | awk '/Time:/{print $2}' | tr -d ,); COD=$($R hub status | awk '/Código:/{print $2}'); U=https://$A
tem "diz o endereço" "$A" ":$N"
quero "o código tem 64 letras" "${#COD}" 64
tem "a daqui continua só daqui" "$(ss -ltnH "sport = :$P" | awk '{print $4}')" "127.0.0.1:$P"
for p in leo:leitor:loja ana:operador:loja beto:operador:caixa livre:operador: adm:administrador:; do
  IFS=: read -r n papel eq <<< "$p"; $R team add $n --papel $papel --equipe "$eq" --pasta $T >/dev/null
  declare "S_$n=$($R team password $n | awk '/^Senha de/{print $NF}')"
done
CA=$T/rustdock-ana/ca.pem
p(){ local quem=$1 senha; senha=S_$quem; shift; curl -s -m 20 --cacert $CA -u "$quem:${!senha}" "$@"; }
cod(){ p "$@" -o /dev/null -w '%{http_code}'; }

# quem entra
quero "sem senha" "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA $U/v2/)" 401
tem "diz como entrar" "$(curl -s -D - -o /dev/null --cacert $CA $U/v2/)" "Basic"
quero "senha errada" "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA -u ana:errada $U/v2/)" 401
quero "senha de outro" "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA -u "ana:$S_beto" $U/v2/)" 401
quero "com a senha" "$(cod ana $U/v2/)" 200
quero "sem criptografia não" "$(curl -s -m 5 http://$A/v2/ | wc -c)" 0
quero "certificado confere" "$(curl -s -m 5 -o /dev/null -w '%{http_code}' $U/v2/)" 000
nao "a senha não fica no disco" "$(grep -rl "$S_ana" $C 2>/dev/null)" "casa"
quero "nem no histórico" "$(grep -c "$S_ana" $C/team/history.jsonl)" 0
quero "página de fora" "$(cod ana -H 'Origin: http://site.exemplo' $U/v2/_catalog)" 403
quero "a senha do Hub não abre o motor" "$($R team on --porta 23771 >/dev/null; curl -sk -m 5 -u "adm:$S_adm" https://localhost:23771/info | grep -c Containers; $R team off >/dev/null)" 0

# outro computador, com o rustdock: outra pasta de dados e nenhum motor no ar
O="env RUSTDOCK_HOME=/var/tmp/ow-dock/casa-hubtime-2 $R"
tem "pede para conferir o código" "$(echo "$S_ana" | $O login $A -u ana --password-stdin 2>&1)" "--confere $COD"
tem "código errado não passa" "$(echo "$S_ana" | $O login $A -u ana --password-stdin --confere 00aa 2>&1)" "não é o servidor certo"
tem "senha errada não entra" "$(echo nada | $O login $A -u ana --password-stdin --confere $COD 2>&1)" "recusados"
tem "entra" "$(echo "$S_ana" | $O login $A -u ana --password-stdin --confere $COD 2>&1)" "Login feito"
tem "entrar de novo não pede o código" "$(echo "$S_ana" | $O login $A -u ana --password-stdin 2>&1)" "Login feito"
$R hub push alpine:latest base:1 >/dev/null 2>&1
tem "baixa uma de todos" "$($O pull $A/base:1 2>&1)" "imagem baixada"
$O tag $A/base:1 $A/loja/web:1
tem "envia para a equipe" "$($O push $A/loja/web:1 2>&1)" "imagem enviada"
$O tag $A/base:1 $A/caixa/web:1; $O tag $A/base:1 $A/base:2
tem "não envia para outra equipe" "$($O push $A/caixa/web:1 2>&1)" "erro"
tem "não troca a de todos" "$($O push $A/base:2 2>&1)" "erro"
nao "nada disso entrou" "$($R hub ls)" "caixa/web"

# com o docker oficial, e a imagem rodando no motor daqui pelo endereço da rede
D=/var/tmp/ow-dock/docker-cli/docker; export DOCKER_CONFIG=$T/cfg; mkdir -p $T/cfg
d(){ DOCKER_HOST=unix://${SOCK:-/var/run/rustdock.sock} timeout 60 $D "$@" 2>&1; }
SOCK=$(ss -lxH | awk '{print $5}' | grep -m1 -E 'rustdock.*sock$')
tem "docker login" "$(echo "$S_ana" | d login $A -u ana --password-stdin)" "Login Succeeded"
tem "docker pull" "$(d pull $A/loja/web:1)" "Digest: sha256"
quero "docker run" "$(d run --rm $A/loja/web:1 echo oi | tail -1)" oi
d tag $A/loja/web:1 $A/loja/web:2 >/dev/null
tem "docker push" "$(d push $A/loja/web:2)" "digest: sha256"
tem "docker push para outra equipe" "$(d tag $A/loja/web:1 $A/caixa/web:3; d push $A/caixa/web:3)" "negou o acesso"

# separação
tem "a equipe vê a sua" "$(p leo $U/v2/_catalog)" "loja/web"
nao "a outra não vê" "$(p beto $U/v2/_catalog)" "loja"
tem "a de todos todos veem" "$(p beto $U/v2/_catalog)" "base"
tem "o administrador vê tudo" "$(p adm $U/v2/_catalog)" "loja/web"
quero "leitor baixa" "$(cod leo $U/v2/loja/web/manifests/1)" 200
quero "leitor não envia" "$(cod leo -X POST $U/v2/loja/web/blobs/uploads/)" 403
quero "leitor não apaga" "$(cod leo -X DELETE $U/v2/loja/web/manifests/1)" 403
quero "outra equipe não baixa" "$(cod beto $U/v2/loja/web/manifests/1)" 403
quero "a resposta não conta se existe" "$(p beto $U/v2/loja/web/manifests/1)" "$(p beto $U/v2/loja/web/manifests/nada)"
quero "outra equipe não apaga" "$(cod beto -X DELETE $U/v2/loja/web/manifests/1)" 403
quero "sem equipe não vê a da loja" "$(cod livre $U/v2/loja/web/tags/list)" 403
L=$(p ana $U/v2/loja/web/manifests/1 | tr -d ' \n' | grep -oE '"layers":\[\{[^}]*' | grep -oE 'sha256:[0-9a-f]{64}')
mkdir -p $T/so; echo "segredo da loja $RANDOM" > $T/so/a; printf 'FROM alpine:latest\nCOPY a /a\n' > $T/so/Dockerfile; $R build -t localhost:$P/loja/so:1 $T/so >/dev/null 2>&1; $R push localhost:$P/loja/so:1 >/dev/null 2>&1
M=$(p ana $U/v2/loja/so/manifests/1); X=$(echo "$M" | tr -d ' \n' | grep -oE 'sha256:[0-9a-f]{64}' | tail -1)
quero "a equipe baixa a camada" "$(cod ana $U/v2/loja/so/blobs/$X)" 200
quero "pelo digest, noutro nome, não" "$(cod beto $U/v2/caixa/x/blobs/$X)" 404
quero "nem pedindo emprestada" "$(cod beto -X POST "$U/v2/caixa/x/blobs/uploads/?mount=$X&from=loja/so")" 202
tem "nem citando no manifesto" "$(p beto -X PUT --data-binary "$M" $U/v2/caixa/x/manifests/1)" "MANIFEST_BLOB_UNKNOWN"
quero "camada do motor não aparece" "$(cod beto $U/v2/caixa/x/blobs/$L)" 404
tem "caminho torto" "$(p ana --path-as-is $U/v2/loja/../caixa/web/tags/list)" '"errors"'
tem "caminho torto escondido" "$(p ana --path-as-is $U/v2/loja/%2e%2e/caixa/web/tags/list)" '"errors"'
H=$($R hub ls | grep -c .); tem "envio trocado" "$(p ana -X POST --data-binary falso "$U/v2/loja/web/blobs/uploads/?digest=$X")" "DIGEST_INVALID"

# muitos ao mesmo tempo, com e sem senha
for i in $(seq 1 40); do cod ana $U/v2/loja/web/blobs/$L > $T/j$i & done; wait
quero "quarenta downloads juntos" "$(cat $T/j* | sed 's/200/x/g' | tr -d '\n' | wc -c)" 40
python3 - $N <<'PY' & presos=$!
import socket,ssl,sys,time
c=ssl.create_default_context();c.check_hostname=False;c.verify_mode=ssl.CERT_NONE
s=[]
for i in range(150):
    try: s.append(c.wrap_socket(socket.create_connection(('127.0.0.1',int(sys.argv[1])),5)))
    except OSError: pass
time.sleep(6)
PY
sleep 3; quero "conexões paradas não travam os outros" "$(cod ana $U/v2/)" 200; wait $presos

# tirar o acesso derruba até o download no meio
head -c 60000000 /dev/urandom > $T/so/a; $R build -t localhost:$P/loja/grande:1 $T/so >/dev/null 2>&1; $R push localhost:$P/loja/grande:1 >/dev/null 2>&1
G=$(p ana $U/v2/loja/grande/manifests/1 | tr -d ' \n' | grep -oE 'sha256:[0-9a-f]{64}' | tail -1)
cod leo --limit-rate 2M $U/v2/loja/grande/blobs/$G > /dev/null & baixa=$!; sleep 2; t=$SECONDS; $R team block leo >/dev/null; wait $baixa; r=$?
quero "bloqueado cai no meio" "$([ $r -ne 0 ] && [ $((SECONDS-t)) -le 5 ] && echo sim || echo "$r em $((SECONDS-t))s")" sim
quero "bloqueado não entra" "$(cod leo $U/v2/)" 401
$R team unblock leo >/dev/null; quero "desbloqueado entra" "$(cod leo $U/v2/)" 200
$R team group leo caixa >/dev/null; quero "mudou de equipe, mudou o que vê" "$(cod leo $U/v2/loja/web/manifests/1)" 403
V=$S_ana; S_ana=$($R team password ana | awk '/^Senha de/{print $NF}')
quero "a senha antiga para de valer" "$(curl -s -o /dev/null -w '%{http_code}' --cacert $CA -u "ana:$V" $U/v2/)" 401
quero "a nova vale" "$(cod ana $U/v2/)" 200
$R team password ana --tirar >/dev/null; quero "sem senha no cadastro, não entra" "$(cod ana $U/v2/; curl -s -o /dev/null -w '%{http_code}' --cacert $CA -u ana: $U/v2/)" 401401
$R team rm beto >/dev/null 2>&1; quero "removido não entra" "$(cod beto $U/v2/)" 401

h=$($R team history -n 400 2>&1 || $R team history)
tem "histórico: abriu" "$h" "abrir o Hub para o time"
tem "histórico: enviou" "$h" "loja/web:1"
tem "histórico: negado" "$h" "esta imagem é de outra equipe"

# fechar, porta ocupada e motor que cai
python3 -c "import socket,time;s=socket.socket();s.bind(('0.0.0.0',5472));s.listen();time.sleep(12)" & ocupa=$!; sleep 0.5
tem "porta ocupada avisa" "$($R hub on --porta-rede 5472 2>&1)" "5472"; kill $ocupa 2>/dev/null; wait $ocupa 2>/dev/null
sleep 2; quero "e continua como estava" "$(cod adm $U/v2/)" 200
pid=$(grep -oE '"engine":[0-9]+' $C/hub/state.json | cut -d: -f2); [ -n "$pid" ] && kill -9 "$pid"; sleep 1; $R hub on >/dev/null 2>&1
quero "volta aberto depois de cair" "$(cod adm $U/v2/)" 200
tem "fecha" "$($R hub on --local 2>&1)" "só para este computador"; sleep 1
quero "porta do time fechada" "$(ss -ltnH "sport = :$N" | wc -l)" 0
quero "aqui continua" "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:$P/v2/)" 200
$R hub off >/dev/null
echo "FALHAS: $falhas"
