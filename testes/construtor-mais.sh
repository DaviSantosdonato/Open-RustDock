# Segredos, SSH, contextos, saídas, git e .tar.xz no `rustdock build` (precisa de testes/imagens-registro.sh antes, de internet e do git)
C=casa-cm; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-cm; cp -a semente $C; mkdir -p cx-cm/a/x/y cx-cm/a/z; X=cx-cm; A=$X/a; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
b(){ timeout 60 $R build "$@" 2>&1; }; roda(){ $R run --rm --network none "$@" 2>&1; }
echo 1 > $A/x/um.txt; echo 2 > $A/x/y/dois.txt; echo 3 > $A/z/tres.md; printf segredo-xyz > $X/s
# segredo
printf 'FROM alpine\nRUN --mount=type=secret,id=s,env=S,target=/k,mode=0444 cat /k > /r; echo -$S >> /r\nRUN ls /k 2>/dev/null; true\nCMD cat /r\n' > $X/D
tem "segredo de arquivo" "$(b -t s:1 --secret id=s,src=$X/s -f $X/D $A)" "imagem construída"; quero "segredo no comando" "$(roda s:1 | xargs)" "segredo-xyz-segredo-xyz"
quero "segredo não fica no cache" "$(grep -rl segredo-xyz $C/buildcache | wc -l)" 0
tem "segredo de variável" "$(VAR=zzz b --no-cache -t s:2 --secret id=s,env=VAR -f $X/D $A >/dev/null; roda s:2 | xargs)" "zzz-zzz"
tem "segredo sem arquivo" "$(b --secret id=s,src=/nao/ha $A)" "/nao/ha"
# ssh
if command -v ssh-agent > /dev/null; then
  eval "$(ssh-agent)" > /dev/null; ssh-keygen -q -t ed25519 -N '' -C chave-local -f $X/k; ssh-add -q $X/k 2>/dev/null
  printf 'FROM alpine\nRUN --mount=type=ssh (printf "\\000\\000\\000\\001\\013"; sleep 1) | nc local:$SSH_AUTH_SOCK | strings | grep chave > /k\nCMD cat /k\n' > $X/D
  b -t ssh:1 --ssh default -f $X/D $A > $X/o; tem "ssh" "$(roda ssh:1; tail -4 $X/o)" chave-local; ssh-agent -k > /dev/null
fi
tem "ssh sem agente" "$(SSH_AUTH_SOCK= b --ssh default=/dev/null -f $X/D $A)" "não é um agente"
# rede e nomes
printf 'FROM alpine\nRUN ls /sys/class/net | xargs > /n; grep casa /etc/hosts | cut -f1 >> /n\nRUN --network=default ls /sys/class/net | wc -w >> /n\nCMD cat /n\n' > $X/D; b -t rede:1 --network none --add-host casa:10.9.8.7 -f $X/D $A > $X/o; quero "sem rede e nome fixo" "$(roda rede:1 | head -2 | xargs)" "lo 10.9.8.7"
# --parents, --exclude, **
printf 'FROM alpine\nCOPY --parents x/**/*.txt z /p/\nCOPY --parents ./x/./y /q/\nCOPY --exclude=x/*.txt --exclude=x/y . /e/\nCOPY **/*.md /m/\nCMD find /p /q /e /m -type f | sort\n' > $X/D; b -t p:1 -f $X/D $A > $X/o
quero "--parents e --exclude" "$(roda p:1 | xargs)" "/e/z/tres.md /m/tres.md /p/x/um.txt /p/x/y/dois.txt /p/z/tres.md /q/y/dois.txt"
# saídas
printf 'FROM alpine AS b\nRUN mkdir /s; echo 1 > /s/um; ln -s um /s/dois\nFROM scratch\nCOPY --from=b /s /\n' > $X/D; b -o $X/sai -f $X/D $A > $X/o; quero "-o pasta" "$(cat $X/sai/dois) $(readlink $X/sai/dois)" "1 um"
b -o type=tar,dest=$X/sai.tar -t junto:1 -f $X/D $A > $X/o; quero "-o tar com imagem" "$(tar xOf $X/sai.tar um) $($R images -q junto:1 | wc -l)" "1 1"
# contextos com nome
mkdir $X/lado; echo ladinho > $X/lado/l; printf 'FROM troca\nCOPY --from=lado l /l\nCMD cat /l\n' > $X/D; b -t c:1 --build-context lado=$X/lado --build-context troca=docker-image://alpine -f $X/D $A > $X/o; quero "--build-context" "$(roda c:1)" ladinho
echo mudou > $X/lado/l; b -t c:1 --build-context lado=$X/lado --build-context troca=docker-image://alpine -f $X/D $A > $X/o; quero "contexto mudou" "$(roda c:1)" mudou
# .tar.xz e .tar.bz2
(cd $A && tar cJf ../t.tar.xz x && tar cjf ../t.tar.bz2 z); mkdir $X/t; mv $X/t.tar.* $X/t; printf 'FROM alpine\nADD t.tar.xz t.tar.bz2 /t/\nADD --unpack=false t.tar.xz /inteiro/\nCMD find /t /inteiro -type f | sort\n' > $X/t/Dockerfile; b -t xz:1 $X/t > $X/o; quero "ADD .tar.xz e .bz2" "$(roda xz:1 | xargs)" "/inteiro/t.tar.xz /t/x/um.txt /t/x/y/dois.txt /t/z/tres.md"
# git
G=https://github.com/BurntSushi/ripgrep.git; printf "FROM alpine\nADD $G#14.1.1 /r\nADD $G?branch=master&subdir=crates/globset /g/\nCMD cat /r/Cargo.toml | head -4\n" > $X/D; b -t git:1 -f $X/D $A > $X/o; tem "ADD de git" "$(roda git:1)$(tail -3 $X/o)" 14.1.1
printf "FROM scratch\nADD $G#14.1.1 /\n" > $X/D; b -o $X/nosso -f $X/D $A > $X/o; git clone -q --depth 1 -b 14.1.1 $G $X/dele 2>/dev/null; rm -rf $X/dele/.git; quero "igual ao git de verdade" "$(cd $X && diff -r --no-dereference nosso dele 2>&1 | head -5; ls nosso | wc -l | sed 's/^[1-9][0-9]$/muitos/')" muitos
quero "permissões do git" "$(cd $X/nosso && find . -type f -perm -100 | sort | md5sum)" "$(cd $X/dele && find . -type f -perm -100 | sort | md5sum)"
tem "versão que não existe" "$(printf "FROM alpine\nADD $G#nao-ha /r\n" | b -f - $A)" "não achei a versão"
tem "repositório que não existe" "$(printf "FROM alpine\nADD https://github.com/BurntSushi/nao-existe-mesmo.git /r\n" | b -f - $A)" "privado"
tem "commit errado" "$(printf "FROM alpine\nADD --checksum=1234567 $G#14.1.1 /r\n" | b -f - $A)" "não no pedido"
b -t end:1 'https://github.com/alpinelinux/docker-alpine.git#v3.20:x86_64' > $X/o; tem "build de um endereço git" "$(roda end:1 cat /etc/alpine-release)" 3.20
tar cf $X/ctx.tar -C $X/t .; (cd $X && exec python3 -m http.server 18765 --bind 127.0.0.1 > /dev/null 2>&1) & W=$!; sleep 1; b -t end:2 http://127.0.0.1:18765/ctx.tar > $X/o; tem "build de um .tar da internet" "$(roda end:2)" dois.txt
b -t end:3 http://127.0.0.1:18765/D2 > $X/o; tem "endereço que não existe" "$(cat $X/o)" 404; kill $W
cat > $X/compose.yaml <<Y
services:
  a:
    image: comp:1
    build:
      context: a
      additional_contexts: {lado: ./lado}
      secrets: [s]
      network: none
      extra_hosts: ["casa:1.1.1.9"]
      dockerfile_inline: |
        FROM alpine
        COPY --from=lado l /l
        RUN --mount=type=secret,id=s cat /run/secrets/s >> /l; grep casa /etc/hosts | cut -f1 >> /l
        CMD cat /l
secrets: {s: {file: ./s}}
Y
$R compose -f $X/compose.yaml build > $X/o 2>&1; quero "compose build" "$(roda comp:1 | xargs)" "mudou segredo-xyz1.1.1.9"
# cache
tem "builder du" "$($R builder du)" "total:"; tem "builder prune" "$($R builder prune -f)" "espaço liberado"; quero "vazio depois" "$($R builder du | tail -1)" "total: 0 B"
quero "imagens continuam" "$(roda c:1)" mudou; quero "sem sobras" "$(ls $C/tmp | wc -l)" 0
echo "FALHAS: $falhas"
