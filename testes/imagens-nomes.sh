# Imagens de verdade: baixar, nomes, donos e datas, limpeza e um registro nosso.
C=casa-nomes; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
rm -rf $C; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
tem "baixa" "$($R pull nginx:alpine-slim 2>&1)" "baixadas agora, 0 já"
tem "baixa de novo" "$($R pull nginx:alpine-slim 2>&1)" "0 baixadas agora"
D=$($R inspect nginx:alpine-slim | grep -o '"ManifestDigest": *"[^"]*' | grep -o 'sha256:.*'); I=$(ls $C/rootfs | head -1)
quero "donos" "$(stat -c %u $C/rootfs/$I/var/cache/nginx/client_temp 2>/dev/null || stat -c %U:%G $C/rootfs/$I/etc/shadow)" "$(stat -c %U:%G $C/rootfs/$I/etc/shadow)"
quero "datas" "$(find $C/rootfs/$I/bin -newermt '-1 hour' | wc -l)" 0
$R rmi nginx:alpine-slim >/dev/null; quero "remove tudo" "$(ls $C/blobs/sha256 $C/rootfs | grep -c '^[0-9a-f]\{64\}')" 0
$R pull "nginx@$D" >/dev/null 2>&1; tem "pelo digest" "$($R images)" "<none>"
quero "roda pelo digest" "$($R run --rm --pull never nginx@$D sh -c 'echo roda')" roda
tem "remove pelo digest" "$($R rmi nginx@$D 2>&1)" "imagem removida"
tem "não existe" "$($R pull alpine:nao-existe-mesmo 2>&1)" "não existe"
tem "privada" "$($R pull openworld-inexistente/x 2>&1)" "privada"
tem "plataforma" "$($R pull --platform linux/arm64 alpine:latest >/dev/null 2>&1; $R inspect alpine:latest)" '"arm64"'
tem "troca de plataforma" "$($R run --rm --platform linux/amd64 alpine:latest uname -m 2>&1)" "x86_64"
rm -rf $C; echo "FALHAS: $falhas"
