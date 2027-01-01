# Imagens de verdade: baixar, nomes, donos e datas, limpeza e um registro nosso.
C=casa-limpeza; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
rm -rf $C; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
# limpar no meio de um download não estraga
$R pull nginx:alpine-slim >/dev/null 2>&1 & sleep 1; $R system prune -f >/dev/null 2>&1; wait $!; quero "limpeza durante o download" $? 0
quero "imagem inteira" "$($R run --rm nginx:alpine-slim sh -c "echo 42")" 42
$R system prune -af >/dev/null 2>&1; quero "sobra nada" "$(ls $C/blobs/sha256 $C/tmp $C/rootfs | grep -vc ':$\|^$')" 0
rm -rf $C; echo "FALHAS: $falhas"
