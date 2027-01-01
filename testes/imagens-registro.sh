# Imagens de verdade: baixar, nomes, donos e datas, limpeza e um registro nosso.
C=casa-registro; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
rm -rf $C; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
# um registro rodando no próprio motor
[ -d semente ] && cp -a semente $C  # o registro fica guardado, para não baixar toda vez
$R pull alpine:latest >/dev/null 2>&1; $R pull registry:2 >/dev/null 2>&1; [ -d semente ] || cp -a $C semente
$R run -d --name reg -p 5055:5000 registry:2 >/dev/null 2>&1; sleep 1; $R tag alpine:latest localhost:5055/eu/alpine:1
tem "envia" "$($R push localhost:5055/eu/alpine:1 2>&1)" "imagem enviada"
A=$($R images -q | sort -u | wc -l); $R rmi localhost:5055/eu/alpine:1 alpine:latest >/dev/null
tem "traz de volta" "$($R run --rm localhost:5055/eu/alpine:1 cat /etc/os-release 2>&1)" "Alpine"
quero "mesma imagem" "$($R images -q | sort -u | wc -l)" "$A"
$R rm -f reg >/dev/null
rm -rf $C; echo "FALHAS: $falhas"
