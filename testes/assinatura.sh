# Assinar imagens, conferir e exigir assinatura, com tentativas de burlar. O openssl confere por fora.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-assina; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
C=casa-assina; T=/var/tmp/ow-dock/chaves-assina; falhas=0; H=localhost:5084
rm -rf /var/tmp/ow-dock/casa-assina /var/tmp/ow-dock/casa-assina-2 /var/tmp/ow-dock/chaves-assina; mkdir -p $T; cp -a semente $C; cp -a semente casa-assina-2
O="env RUSTDOCK_HOME=/var/tmp/ow-dock/casa-assina-2 $R"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
$R hub on --porta 5084 >/dev/null
for n in web ruim; do printf "FROM alpine\nRUN echo $n > /quem\nCMD [\"cat\",\"/quem\"]\n" | $R build -q -t $H/loja/$n -f - $T >/dev/null 2>&1; $R push $H/loja/$n >/dev/null 2>&1; done

# a chave e a assinatura
$R trust key > $T/daqui.pub 2>/dev/null
tem "a chave pública" "$(openssl pkey -pubin -in $T/daqui.pub -noout -text 2>&1)" "prime256v1"
nao "a particular não fica aberta no disco" "$(cat $C/trust/key)" "PRIVATE"
quero "é sempre a mesma" "$($R trust key 2>/dev/null | cmp - $T/daqui.pub && echo sim)" sim
tem "sem assinatura, diz" "$($R trust verify $H/loja/web 2>&1)" "não tem assinatura"
tem "assina" "$($R trust sign $H/loja/web)" "imagem assinada"
tem "confere" "$($R trust verify $H/loja/web)" "assinatura certa"
D=$($R trust verify $H/loja/web | awk '/digest:/{print $2}'); SIG=sha256-${D#sha256:}.sig
curl -s $H/v2/loja/web/manifests/$SIG > $T/m.json
quero "no formato do cosign" "$(python3 -c 'import json,sys; l=json.load(open(sys.argv[1]))["layers"][0]; print(l["mediaType"], *l["annotations"])' $T/m.json)" "application/vnd.dev.cosign.simplesigning.v1+json dev.cosignproject.cosign/signature"
python3 - $T <<'P'
import json, sys, base64, urllib.request
t = sys.argv[1]; l = json.load(open(t + "/m.json"))["layers"][0]
open(t + "/sig", "wb").write(base64.b64decode(l["annotations"]["dev.cosignproject.cosign/signature"]))
open(t + "/dito", "wb").write(urllib.request.urlopen("http://localhost:5084/v2/loja/web/blobs/" + l["digest"]).read())
P
tem "o openssl confere" "$(openssl dgst -sha256 -verify $T/daqui.pub -signature $T/sig $T/dito 2>&1)" "Verified OK"
quero "fala desta imagem" "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["critical"]["image"]["docker-manifest-digest"])' $T/dito)" "$D"
$R trust sign $H/loja/web >/dev/null; tem "assinar de novo não estraga" "$($R trust verify $H/loja/web)" "assinatura certa"
quero "uma chave, uma assinatura" "$(curl -s $H/v2/loja/web/manifests/$SIG | grep -o cosignproject | wc -l)" 1
tem "o Hub mostra quem é assinada" "$($R hub ls | grep loja/web)" "sim"
nao "e a assinatura não é outra versão" "$($R hub ls)" ".sig"
# uma assinatura feita só com o openssl, como outro programa faria
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $T/fora.pem 2>/dev/null; openssl pkey -in $T/fora.pem -pubout -out $T/fora.pub 2>/dev/null
tem "assina com outra chave" "$($R trust sign --chave $T/fora.pem $H/loja/web)" "imagem assinada"
tem "a primeira continua" "$($O trust verify --chave $T/daqui.pub $H/loja/web)" "assinatura certa"
tem "e a segunda vale" "$($O trust verify --chave $T/fora.pub $H/loja/web)" "assinatura certa"
openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-384 -out $T/p384.pem 2>/dev/null
tem "outro tipo de chave não" "$($R trust sign --chave $T/p384.pem $H/loja/web 2>&1)" "P-256"
tem "pública no lugar da particular" "$($R trust sign --chave $T/fora.pub $H/loja/web 2>&1)" "não é uma chave particular"

# outro computador, que só aceita o que nós assinamos
tem "exige" "$($O trust require "$H/*" --chave $T/daqui.pub)" "só com a assinatura"
tem "lista" "$($O trust ls)" "$H/*"
tem "a assinada baixa" "$($O pull $H/loja/web 2>&1)" "$D"
quero "e roda" "$($O run --rm $H/loja/web 2>&1)" web
tem "a outra não baixa" "$($O pull $H/loja/ruim 2>&1)" "não tem assinatura"
tem "nem roda" "$($O run --rm $H/loja/ruim 2>&1)" "não tem assinatura"
quero "nada ficou" "$($O images | grep -c ruim)" 0
quero "o resto continua livre" "$($O run --rm alpine echo oi 2>&1)" oi
tem "nem por dentro de um build" "$(printf "FROM $H/loja/ruim\n" | $O build -t x -f - $T 2>&1)" "não tem assinatura"

# tentar burlar
tem "outra com o nome da assinada" "$($O tag alpine $H/loja/web; $O run --rm $H/loja/web echo burlei 2>&1)" "não tem assinatura"
$O pull $H/loja/web >/dev/null 2>&1; quero "baixar de novo conserta" "$($O run --rm $H/loja/web 2>&1)" web
W=sha256-$(curl -sI -H 'Accept: application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' $H/v2/loja/ruim/manifests/latest | tr -d '\r' | awk 'tolower($1)=="docker-content-digest:"{print $2}' | cut -d: -f2).sig
python3 - $T $W <<'P'
import json, sys, urllib.request
t, tag = sys.argv[1:]; b = open(t + "/m.json", "rb").read(); m = json.loads(b); base = "http://localhost:5084/v2/loja/"
def call(method, url, data=None, kind="application/octet-stream"):
    return urllib.request.urlopen(urllib.request.Request(url, data, {"Content-Type": kind}, method=method))
for d in [m["config"], *m["layers"]]:
    call("POST", base + "ruim/blobs/uploads/?digest=" + d["digest"], urllib.request.urlopen(base + "web/blobs/" + d["digest"]).read())
print(call("PUT", base + "ruim/manifests/" + tag, b, m["mediaType"]).status)
P
tem "assinatura copiada de outra imagem" "$($O pull $H/loja/ruim 2>&1)" "não tem assinatura"
tem "assinada por outra chave" "$($R trust sign --chave $T/fora.pem $H/loja/ruim >/dev/null; $O pull $H/loja/ruim 2>&1)" "não tem assinatura"
tem "pelo digest também" "$($O pull $H/loja/ruim@$(echo $W | sed 's/sha256-/sha256:/;s/.sig//') 2>&1)" "não tem assinatura"

# tudo assinado, com exceção
$O trust require "*" --chave $T/daqui.pub >/dev/null
tem "agora nem a alpine" "$($O run --rm alpine echo oi 2>&1)" "não tem assinatura"
tem "nem pelo ID" "$($O run --rm $($O images -q alpine | head -1) echo oi 2>&1)" "não tem assinatura"
tem "nem a feita aqui" "$(printf "FROM scratch\nCOPY daqui.pub /\n" | $O build -q -t minha -f - $T >/dev/null 2>&1; $O create minha x 2>&1)" "não tem assinatura"
tem "pela API também" "$($O serve --socket $T/s >/dev/null 2>&1 & sleep 1.5; curl -s --unix-socket $T/s -H 'Content-Type: application/json' -d '{"Image":"alpine","Cmd":["echo"]}' http://x/containers/create; kill %% 2>/dev/null)" "não tem assinatura"
$O trust allow "library/*" >/dev/null; quero "a exceção vale" "$($O run --rm alpine echo oi 2>&1)" oi
tem "assinar aqui também libera" "$($O trust require minha >/dev/null; $O trust sign --local minha)" "imagem assinada"
nao "e ela cria" "$($O create minha x 2>&1)" "assinatura"
echo '{' > casa-assina-2/trust/rules.json; tem "regra estragada não libera" "$($O run --rm alpine echo oi 2>&1)" "regras de assinatura"
rm casa-assina-2/trust/rules.json; quero "sem regra, tudo volta" "$($O run --rm alpine echo oi 2>&1)" oi

# pelo aplicativo
pede(){ printf '%s\n' "$1" | $R __desktop-api 2>/dev/null; }
tem "assina pelo botão" "$(pede "{\"action\":\"hub_sign\",\"image\":\"$H/loja/ruim:latest\"}")" "assinada"
tem "e confere" "$($R trust verify $H/loja/ruim)" "assinatura certa"
$R hub rm loja/ruim:latest >/dev/null; $R hub prune >/dev/null; nao "apagar leva a assinatura" "$(curl -s $H/v2/_catalog)" "loja/ruim"

# a assinatura acompanha a imagem
$R tag $H/loja/web $H/copia/web; $R push $H/copia/web >/dev/null 2>&1
quero "foi junto" "$(curl -s -o /dev/null -w '%{http_code}' $H/v2/copia/web/manifests/$SIG)" 200
$R tag alpine $H/loja/troca; $R push $H/loja/troca >/dev/null 2>&1; $R tag $H/loja/web $H/loja/troca
tem "não assina o que não viu" "$($R trust sign $H/loja/troca 2>&1)" "não é a que está aqui"
tem "no histórico" "$($R team history 2>&1)" "assinar imagem"
$R hub off >/dev/null; $O rm -f $($O ps -aq) >/dev/null 2>&1; sleep 1
rm -rf /var/tmp/ow-dock/casa-assina /var/tmp/ow-dock/casa-assina-2 /var/tmp/ow-dock/chaves-assina
echo "FALHAS: $falhas"
