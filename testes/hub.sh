# O Hub próprio: ligar, guardar, baixar de volta, limpar, porta ocupada e religar.
C=casa-hub; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
rm -rf $C; falhas=0; P=5066; U=http://127.0.0.1:$P
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
codigo(){ curl -s -m 10 -o /dev/null -w '%{http_code}' "$@"; }
[ -d semente ] && cp -a semente $C
$R image inspect alpine:latest >/dev/null 2>&1 || $R pull alpine:latest >/dev/null 2>&1

tem "começa desligado" "$($R hub status)" "desligado"
tem "desligado recusa" "$($R hub push alpine:latest 2>&1)" "desligado"
tem "liga" "$($R hub on --porta $P 2>&1)" "localhost:$P"
quero "atende" "$(codigo $U/v2/)" 200
antes=$(du -sk $C | cut -f1)
tem "guarda" "$($R hub push alpine:latest loja/web:1 2>&1)" "localhost:$P/loja/web:1"
depois=$(du -sk $C | cut -f1)
quero "não ocupa espaço a mais" "$([ $((depois-antes)) -lt 400 ] && echo sim || echo "$((depois-antes)) KB")" sim
tem "lista" "$($R hub ls)" "loja/web"
tem "catálogo" "$(curl -s $U/v2/_catalog)" '"loja/web"'
tem "versões" "$(curl -s $U/v2/loja/web/tags/list)" '"1"'

# apaga do motor e traz do Hub
$R rmi alpine:latest >/dev/null
tem "baixa de volta e roda" "$($R run --rm localhost:$P/loja/web:1 cat /etc/os-release 2>&1)" "Alpine"
$R tag localhost:$P/loja/web:1 localhost:$P/loja/web:2
tem "envia com o push comum" "$($R push localhost:$P/loja/web:2 2>&1)" "imagem enviada"
quero "duas versões" "$($R hub ls | grep -c loja/web)" 2

# por um pedaço do arquivo, e o que não existe
D=$(curl -s $U/v2/loja/web/manifests/1 | tr -d ' \n' | grep -oE '"config":\{[^}]*' | grep -oE 'sha256:[0-9a-f]{64}')
quero "pedaço" "$(curl -s -r 0-0 $U/v2/loja/web/blobs/$D)" "{"
quero "versão que não existe" "$(codigo $U/v2/loja/web/manifests/nada)" 404
tem "caminho torto não sai da pasta" "$(curl -s --path-as-is $U/v2/../../config.json; curl -s --path-as-is $U/v2/loja/../../config.json/blobs/sha256:../../config.json)" '"errors"'
tem "página de fora não entra" "$(codigo -H 'Origin: http://site.exemplo' $U/v2/_catalog)" 403
tem "outro nome de máquina não entra" "$(codigo -H 'Host: site.exemplo' $U/v2/_catalog)" 403
quero "só este computador" "$(ss -ltnH "sport = :$P" | awk '{print $4}' | sort -u)" "127.0.0.1:$P"

# conteúdo que não bate com o resumo
L=$(curl -s -D - -o /dev/null -X POST $U/v2/loja/web/blobs/uploads/ | tr -d '\r' | awk 'tolower($1)=="location:"{print $2}'); case $L in http*) ;; *) L=$U$L;; esac
case $L in *\?*) S='&';; *) S='?';; esac
quero "conteúdo trocado é recusado" "$(printf falso | codigo -X PUT --data-binary @- "$L${S}digest=$D")" 400

# muita gente ao mesmo tempo
for i in $(seq 1 12); do $R tag localhost:$P/loja/web:1 localhost:$P/loja/n$i:1; done
for i in $(seq 1 12); do $R push localhost:$P/loja/n$i:1 >/dev/null 2>&1 & done; wait
quero "doze envios juntos" "$($R hub ls | grep -c 'loja/n')" 12

# cai e volta sozinho
pid=$(grep -oE '"engine":[0-9]+' $C/hub/state.json | cut -d: -f2)
[ -n "$pid" ] && kill -9 "$pid"; sleep 1
$R ps >/dev/null; tem "religa depois de cair" "$($R hub on 2>&1; $R hub status)" "ligado em localhost:$P"
quero "nada se perdeu" "$(curl -s $U/v2/loja/web/tags/list | grep -oE '"[12]"' | wc -l)" 2

# porta ocupada
python3 -c "import socket,time;s=socket.socket();s.bind(('127.0.0.1',5067));s.listen();time.sleep(25)" & ocupa=$!; sleep 0.5
tem "porta ocupada avisa" "$($R hub on --porta 5067 2>&1)" "5067"; kill $ocupa 2>/dev/null; wait $ocupa 2>/dev/null
tem "volta para a porta boa" "$($R hub on --porta $P 2>&1)" "localhost:$P"

# um segundo motor, com outra pasta de dados, não toma o lugar do primeiro
tem "outra pasta de dados avisa" "$(RUSTDOCK_HOME=/var/tmp/ow-dock/$C-2 $R hub on --porta 5068 2>&1)" "outra pasta de dados"; rm -rf /var/tmp/ow-dock/$C-2
quero "o primeiro segue no ar" "$(codigo $U/v2/)" 200

tem "apaga uma" "$($R hub rm loja/web:2 2>&1)" "apagada"
quero "a outra fica" "$(codigo $U/v2/loja/web/manifests/1)" 200
quero "a apagada sai" "$(codigo $U/v2/loja/web/manifests/2)" 404
$R hub rm loja/web $(for i in $(seq 1 12); do echo loja/n$i; done) >/dev/null
quero "vazio" "$($R hub ls | grep -c loja)" 0
quero "sem arquivo sobrando" "$(ls $C/hub/blobs/sha256 2>/dev/null | wc -l)" 0
tem "o motor continua com a dele" "$($R run --rm localhost:$P/loja/web:1 echo aqui 2>&1)" "aqui"
tem "desliga" "$($R hub off)" "desligado"
quero "parou de atender" "$(codigo $U/v2/)" 000
pid=$(grep -oE '"engine":[0-9]+' $C/hub/state.json | cut -d: -f2); [ -n "$pid" ] && kill "$pid" 2>/dev/null
rm -rf $C; echo "FALHAS: $falhas"
