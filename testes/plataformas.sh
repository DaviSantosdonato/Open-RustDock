# Imagens para vários tipos de computador (precisa de testes/imagens-registro.sh antes e do cliente em docker-cli/)
# Um processador x86-64 roda os programas de 32 bits de verdade; os de arm64 não, e servem para provar o resto.
C=casa-pl; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R="timeout 60 /var/tmp/ow-dock/src/target/debug/rustdock"; cd /var/tmp/ow-dock || exit 1
[ -x docker-cli/docker ] || { echo "falta docker-cli/docker"; exit 1; }
rm -rf $C cx-pl; cp -a semente $C; mkdir -p cx-pl/cfg/cli-plugins cx-pl/a; for p in compose buildx; do ln -s $PWD/docker-cli/plugins/docker-$p cx-pl/cfg/cli-plugins/; done; falhas=0; N="--network none"
export DOCKER_CONFIG=$PWD/cx-pl/cfg DOCKER_HOST=unix://$PWD/cx-pl/s BUILDKIT_PROGRESS=plain; D="timeout --foreground -k 1 30 docker-cli/docker"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
# as bases ficam guardadas em arquivo, para não baixar toda vez
[ -f bases-pl.tar ] || { for p in amd64 386 arm64; do $R pull --platform linux/$p alpine:latest || exit 1; done; $R tag alpine:latest base:1; $R save -o bases-pl.tar base:1 || exit 1; }
$R load -i bases-pl.tar > /dev/null; quero "as três versões num nome só" "$($R image inspect base:1 | tr -d ' \n"' | grep -o 'Platforms:\[[^]]*')" "Platforms:[linux/amd64,linux/arm64/v8,linux/386"
quero "roda a daqui" "$($R run --rm $N base:1 apk --print-arch 2>&1)" x86_64
quero "--platform roda a outra" "$($R run --rm $N --platform linux/386 base:1 apk --print-arch 2>&1)" x86
tem "de outro processador: diz o que fazer" "$($R run --rm $N --platform linux/arm64 base:1 true 2>&1)" "falta um emulador"
quero "o nome continua com a daqui" "$($R run --rm $N base:1 apk --print-arch 2>&1)" x86_64
tem "versão que não existe" "$($R run --rm --pull never --platform linux/s390x base:1 true 2>&1)" "base:1"
# rustdock build
A=cx-pl/a; echo oi > $A/x
printf 'FROM --platform=$BUILDPLATFORM base:1 AS faz\nARG TARGETARCH\nRUN echo "$(apk --print-arch) faz para $TARGETARCH" > /feito\nFROM base:1\nCOPY --from=faz /feito /feito\nCOPY x /x\nCMD cat /feito; apk --print-arch\n' > $A/Dockerfile
B=$($R build --platform linux/amd64,linux/386,linux/arm64 -t tres:1 $A 2>&1); tem "build de três" "$B" "plataformas: linux/amd64, linux/386, linux/arm64"; tem "diz de qual é o passo" "$B" "linux/386 COPY x /x"
quero "a daqui" "$($R run --rm $N tres:1 sh -c 'cat /feito; apk --print-arch' | xargs)" "x86_64 faz para amd64 x86_64"
quero "a de 32 bits" "$($R run --rm $N --platform linux/386 tres:1 sh -c 'cat /feito; apk --print-arch' | xargs)" "x86_64 faz para 386 x86"
quero "a de arm64" "$($R create --name braco --platform linux/arm64 tres:1 > /dev/null; $R cp braco:/feito - | tar xO)" "x86_64 faz para arm64"; tem "programa de arm64 dentro" "$($R cp braco:/bin/busybox - | tar xO | head -c 20 | od -An -tx1 | xargs)" "b7 00"
tem "em uso não sai" "$($R rmi tres:1 2>&1)" braco; $R rm braco > /dev/null
quero "de novo dá a mesma" "$($R build --platform linux/amd64,linux/386,linux/arm64 -t tres:2 $A 2>&1 | grep manifesto)" "$(grep manifesto <<< "$B")"
printf 'FROM base:1\nRUN apk --print-arch > /a\n' > $A/roda; tem "RUN de outro processador" "$($R build --platform linux/amd64,linux/arm64 -f $A/roda $A 2>&1)" "falta um emulador"
$R build --platform linux/386,linux/amd64 -f $A/roda -t dois:1 $A > /dev/null 2>&1; quero "RUN em cada uma" "$(for p in amd64 386; do $R run --rm $N --platform linux/$p dois:1 cat /a; done | xargs)" "x86_64 x86"
printf 'FROM --platform=$BUILDPLATFORM base:1 AS faz\nRUN cat /proc/sys/kernel/random/uuid > /u\nFROM base:1\nCOPY --from=faz /u /u\n' > $A/uma; $R build --no-cache --platform linux/amd64,linux/386 -f $A/uma -t uma:1 $A > /dev/null 2>&1
quero "--no-cache faz a parte comum uma vez" "$(for p in amd64 386; do $R run --rm $N --platform linux/$p uma:1 cat /u; done | sort -u | wc -l)" 1
$R build --platform linux/amd64,linux/386 -o cx-pl/saida -f $A/roda $A > /dev/null 2>&1; quero "-o: uma pasta para cada" "$(cat cx-pl/saida/linux_amd64/a cx-pl/saida/linux_386/a | xargs)" "x86_64 x86"
# guardar, limpar e trazer
$R save -o cx-pl/t.tar tres:1; $R rmi tres:1 tres:2 > /dev/null; $R image prune -f > /dev/null; quero "a limpeza não leva versões" "$($R run --rm $N --platform linux/386 dois:1 cat /a)" x86
tem "load" "$($R load -i cx-pl/t.tar 2>&1)" tres:1; quero "load traz todas" "$($R run --rm $N --platform linux/386 tres:1 sh -c 'cat /feito' 2>&1)" "x86_64 faz para 386"
# um registro de verdade
$R run -d --name reg -p 5056:5000 registry:2 > /dev/null 2>&1; for i in $(seq 40); do curl -s localhost:5056/v2/ > /dev/null && break; sleep 0.1; done; T=localhost:5056/eu/tres:1; $R tag tres:1 $T
tem "envia" "$($R push $T 2>&1)" "imagem enviada"; quero "o registro tem a lista" "$(curl -s -H 'Accept: application/vnd.oci.image.index.v1+json' localhost:5056/v2/eu/tres/manifests/1 | grep -o '"architecture":"[a-z0-9]*"' | cut -d'"' -f4 | xargs)" "amd64 386 arm64"
$R rmi $T tres:1 > /dev/null; $R pull $T > /dev/null 2>&1; quero "baixa só a daqui" "$($R image inspect $T | tr -d ' \n"' | grep -o 'Platforms:\[[^]]*')" "Platforms:[linux/amd64"
quero "a outra vem quando precisa" "$($R run --rm $N --platform linux/386 $T cat /feito 2>/dev/null)" "x86_64 faz para 386"; quero "e as duas ficam" "$($R run --rm --pull never $N $T cat /feito 2>&1)" "x86_64 faz para amd64"
$R tag $T localhost:5056/eu/duas:1; $R push localhost:5056/eu/duas:1 > cx-pl/o 2>&1; quero "envia só as que tem" "$(curl -s -H 'Accept: application/vnd.oci.image.index.v1+json' localhost:5056/v2/eu/duas/manifests/1 | grep -o '"architecture":"[a-z0-9]*"' | cut -d'"' -f4 | xargs)" "amd64 386"
# o cliente do Docker
timeout 200 /var/tmp/ow-dock/src/target/debug/rustdock serve --socket cx-pl/s > cx-pl/log 2>&1 & SRV=$!; for i in $(seq 50); do [ -S cx-pl/s ] && break; sleep 0.1; done
B=$($D buildx build --platform linux/amd64,linux/386,linux/arm64 -t dk:1 $A 2>&1 < /dev/null); tem "docker buildx com três" "$B" "exporting to image"; quero "docker run --platform" "$($D run --rm $N --platform linux/386 dk:1 2>&1 | xargs)" "x86_64 faz para 386 x86"
quero "docker build -q" "$($D build -q --platform linux/amd64,linux/386 $A 2>/dev/null < /dev/null | xargs $D run --rm $N 2>&1 | xargs)" "x86_64 faz para amd64 x86_64"
$D buildx build --platform linux/amd64,linux/arm64 --push -t localhost:5056/eu/dk:1 $A > cx-pl/o 2>&1 < /dev/null; tem "--push" "$($D buildx imagetools inspect localhost:5056/eu/dk:1 2>&1)" "linux/arm64"
$D buildx build --platform linux/amd64,linux/386 -o type=oci,dest=cx-pl/oci.tar -t arq:1 $A > cx-pl/o 2>&1 < /dev/null; tem "type=oci" "$($D load -i cx-pl/oci.tar 2>&1; tail -3 cx-pl/o)" arq:1; quero "type=oci traz as duas" "$($D run --rm $N --platform linux/386 arq:1 2>&1 | xargs)" "x86_64 faz para 386 x86"
$D buildx build -o type=docker,dest=cx-pl/dk.tar -t arq:2 $A > cx-pl/o 2>&1 < /dev/null; tem "type=docker" "$($D load -i cx-pl/dk.tar 2>&1; tail -3 cx-pl/o)" arq:2
$D buildx build --load -t arq:3 $A > cx-pl/o 2>&1 < /dev/null; tem "--load" "$($D image ls 2>&1; tail -3 cx-pl/o)" arq
$D buildx build --platform linux/amd64,linux/386 -o cx-pl/saida2 -f $A/roda $A > cx-pl/o 2>&1 < /dev/null; quero "-o pasta" "$(cat cx-pl/saida2/linux_amd64/a cx-pl/saida2/linux_386/a | xargs)" "x86_64 x86"
printf 'services:\n  a:\n    build: {context: a, platforms: [linux/amd64, linux/386]}\n    image: comp:1\n    network_mode: none\n' > cx-pl/compose.yaml
$R compose -f cx-pl/compose.yaml build > cx-pl/o 2>&1; quero "rustdock compose build" "$($R run --rm $N --platform linux/386 comp:1 cat /feito 2>&1)" "x86_64 faz para 386"; $R rmi comp:1 > /dev/null
$D compose -f cx-pl/compose.yaml build > cx-pl/o 2>&1 < /dev/null; quero "docker compose build" "$($R run --rm $N --platform linux/386 comp:1 cat /feito 2>&1)" "x86_64 faz para 386"
# instalar um emulador mexe no Linux de fora: aqui um de mentira, que só responde ao nosso arquivo
M='mount -t binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc 2>/dev/null; cd /proc/sys/fs/binfmt_misc'
$R run --rm $N --privileged base:1 sh -c "$M; echo ':qemu-riscv64:M::OWPROVA::/bin/busybox:F' > register" > cx-pl/o 2>&1; tem "um emulador registrado aparece" "$($D buildx inspect 2>&1; cat cx-pl/o)" "linux/riscv64"
$R run --rm $N --privileged base:1 sh -c "$M; echo -1 > qemu-riscv64" > cx-pl/o 2>&1; quero "e some quando sai" "$($D buildx inspect 2>&1 | grep -c riscv64)" 0
kill $SRV; $R rm -f reg > /dev/null 2>&1; quero "nada ficou para trás" "$(ls $C/tmp 2>/dev/null | wc -l)" 0; echo "falhas: $falhas em ${SECONDS}s"
