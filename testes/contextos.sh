# Outro computador por SSH (precisa de testes/imagens-registro.sh antes)
# O "ssh" daqui é de mentira: roda o comando neste mesmo Linux, com outra casa do RustDock e sem nenhuma variável daqui.
B=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1; C=casa-cl; P=cx-cl
rm -rf $C $P; cp -a semente $C; mkdir -p $P/eu $P/b/sub $P/loja/dados; cd $P || exit 1; falhas=0; T=$PWD; N="--network none"
cat > ssh <<F
#!/bin/bash
echo "\$*" >> $T/chamadas; while [ "\$1" != -- ]; do shift; done; [ "\$2" = eu@fora ] && { echo "Connection refused" >&2; exit 255; }
cd /; exec env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root RUSTDOCK_HOME=/var/tmp/ow-dock/$C sh -c "\$3"
F
chmod +x ssh; export RUSTDOCK_SSH=$T/ssh RUSTDOCK_HOME=$T/eu; R="timeout 60 $B"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
# guardar e escolher
tem "create" "$($R context create casa ssh://eu@casa:2222 --program $B --description 'o de casa' 2>&1)" "respondeu, com o Open RustDock"
tem "create como no Docker, sem resposta" "$($R context create fora --docker host=ssh://eu@fora 2>&1)" "Connection refused"; tem "sem o programa lá" "$($R context create nada ssh://eu@nada 2>&1)" "não achei o rustdock"
tem "nome repetido" "$($R context create casa ssh://eu@x 2>&1)" "já existe"; tem "só ssh" "$($R context create x tcp://1.2.3.4:2375 2>&1)" "use ssh://"; tem "senha no endereço" "$($R context create x ssh://eu:abc@casa 2>&1)" "não escreva a senha"
tem "opção escondida no endereço" "$($R context create x ssh://-oProxyCommand=id 2>&1)" "endereço inválido"
quero "ls -q" "$($R context ls -q | xargs)" "default casa fora nada"; quero "show" "$($R context show)" default; tem "inspect" "$($R context inspect casa)" '"Host": "ssh://eu@casa:2222"'
$R context rm fora nada > /dev/null; quero "rm" "$($R context ls -q | xargs)" "default casa"
quero "sem escolher, é aqui" "$($R images -q | wc -l)" 0; [ "$($R -c casa images -q | wc -l)" -gt 0 ]; quero "-c vai para lá" $? 0; quero "RUSTDOCK_CONTEXT" "$(RUSTDOCK_CONTEXT=casa $R context show)" casa
tem "-H" "$($R -H ssh://eu@fora ps 2>&1)" "Connection refused"
$R context use casa > /dev/null 2>&1; quero "use" "$($R context show)" casa; quero "volta só neste comando" "$($R --context default images -q | wc -l)" 0; tem "em uso não sai" "$($R context rm casa 2>&1)" "está em uso"
$R ps > /dev/null; tem "porta do SSH" "$(tail -1 chamadas)" "-p 2222"
# rodar
quero "palavras chegam iguais" "$($R run --rm $N alpine:latest printf '%s|' 'a b' "it's" '$HOME' '*' '')" "a b|it's|\$HOME|*||"
$R run --rm $N alpine:latest sh -c 'exit 7'; quero "código de saída" $? 7; quero "entrada" "$(echo oi | $R run -i --rm $N alpine:latest cat)" oi
echo A=1 > env; echo x=y > rot; quero "--env-file e -e NOME" "$(SEGREDO='s 1' $R run --rm $N --env-file env -e SEGREDO alpine:latest sh -c 'echo $A $SEGREDO')" "1 s 1"
grep -q "s 1" chamadas; quero "o valor não vai no comando" $? 1
$R run -d --name um $N --label-file=rot --cidfile id alpine:latest sleep 1000 > /dev/null; quero "--cidfile vem" "$(cat id)" "$($R inspect -f '{{.Id}}' um)"; quero "--label-file" "$($R inspect -f '{{index .Config.Labels "x"}}' um)" y
quero "não está aqui" "$($R -c default ps -aq | wc -l)" 0; tem "-v de uma pasta daqui" "$($R run --rm -v ./b:/b alpine:latest true 2>&1)" "deste computador"; quero "exec --env-file" "$($R exec --env-file env um sh -c 'echo $A')" 1
# copiar
echo um > b/x; echo dois > b/sub/y; ln -s x b/link; $R cp b um:/tmp/ > /dev/null; quero "cp de uma pasta" "$($R exec um sh -c 'cat /tmp/b/x /tmp/b/sub/y; readlink /tmp/b/link' | xargs)" "um dois x"
$R cp b/. um:/opt > /dev/null; quero "cp do conteúdo" "$($R exec um cat /opt/sub/y)" dois; $R cp b/x um:/z > /dev/null; quero "cp com outro nome" "$($R exec um cat /z)" um
$R cp b/link um:/l1 > /dev/null; $R cp -L b/link um:/l2 > /dev/null; quero "cp de link e -L" "$($R exec um sh -c 'readlink /l1; cat /l2' | xargs)" "x um"
$R cp um:/opt volta; quero "cp de lá" "$(cat volta/sub/y)" dois; $R cp um:/opt volta; quero "cp para pasta que existe" "$(cat volta/opt/x)" um; $R cp um:/opt/. junto; quero "cp do conteúdo de lá" "$(cat junto/x)" um
$R cp um:/z ./arq; quero "cp de arquivo" "$(cat arq)" um; quero "cp para -" "$($R cp um:/z - | tar xO)" um; tar c -C b x | $R cp - um:/srv; quero "cp de -" "$($R exec um cat /srv/x)" um
tem "cp do que não existe" "$($R cp um:/nada k 2>&1)" "não existe"; [ -e k ]; quero "e não cria nada" $? 1; quero "nada de sobra aqui" "$(ls -a | grep -c rustdock-cp)" 0
# imagens
printf segredo-de-longe > sec.txt; $R secret create longe sec.txt > /dev/null; quero "segredo daqui para lá" "$($R run --rm $N --secret longe alpine cat /run/secrets/longe)" segredo-de-longe; $R secret rm longe > /dev/null
$R save -o im.tar alpine:latest; tar tf im.tar | grep -q index.json; quero "save -o" $? 0; $R -c default load -i im.tar > /dev/null; quero "load aqui" "$($R -c default images -q | wc -l)" 1
$R export -o ex.tar um; quero "export" "$(tar xOf ex.tar z)" um; $R import ex.tar imp:1 > /dev/null; quero "import" "$($R run --rm $N imp:1 cat /z)" um; $R tag alpine:latest al:2; $R save al:2 > s.tar; $R rmi al:2 > /dev/null; tem "load de lá" "$($R load -i s.tar 2>&1)" al:2
$R save -o ruim.tar nao-existe:1 2> /dev/null; [ -e ruim.tar ]; quero "save que falha não deixa arquivo" $? 1
# build
printf 'FROM alpine:latest\nARG V\nCOPY . /c\nCOPY --from=outro y /y\nRUN --mount=type=secret,id=s cp /run/secrets/s /s; echo $V > /v\nCMD ls -A /c\n' > b/Dockerfile
printf 'fora\n!fora/sim\n' > b/.dockerignore; mkdir b/fora; echo 1 > b/fora/sim; echo 2 > b/fora/nao; echo psiu > seg
V=9 $R build -t con:1 --build-arg V --secret id=s,src=seg --build-context outro=b/sub --iidfile iid b > o 2>&1; tem "build" "$(cat o)" "imagem construída: con:1"
quero "o que foi" "$($R run --rm $N con:1 sh -c 'ls /c/fora; cat /y /s /v' | xargs)" "sim dois psiu 9"; quero "--iidfile" "$(cat iid)" "$($R inspect -f '{{.Id}}' con:1)"
(cd b && $R build -t con:2 . > ../o 2>&1 --secret id=s,src=../seg --build-context outro=sub); quero "build de ." "$($R run --rm $N con:2 cat /c/x)" um
printf 'FROM scratch\nCOPY x /x\n' > so; $R build -f so -o saida b > o 2>&1; quero "-f de fora e -o" "$(cat saida/x)" um; $R build -f so -o type=tar,dest=saida.tar b > o 2>&1; quero "-o tar" "$(tar xOf saida.tar x)" um
printf 'FROM scratch\nCOPY fora/nao /x\n' > nao; $R build -f nao b > o 2>&1; quero "o que é ignorado não vai" $? 1; quero "Dockerfile pela entrada" "$($R build -q -f - -t con:3 b < so | grep -c ^sha256:; $R create --name c3 con:3 x > /dev/null; $R cp c3:/x - | tar xO)" "1
um"
printf 'FROM alpine:latest\nRUN echo motivo; false\n' > erra; tem "build -q mostra o erro" "$($R build -q -f erra b 2>&1)" motivo
# compose
cat > loja/compose.yaml <<'F'
services:
  web:
    image: alpine:latest
    network_mode: none
    command: sh -c 'echo $QUEM > /d/feito; sleep 1000'
    stop_grace_period: 0s
    env_file: [web.env]
    environment: [QUEM]
    volumes: [./dados:/d, ./conf.txt:/conf.txt]
F
echo B=2 > loja/web.env; echo c1 > loja/conf.txt; echo inicio > loja/dados/banco; mkdir loja/.git; echo q > loja/.git/q; export QUEM=ana; K="$R compose -f loja/compose.yaml"
tem "up" "$($K up -d 2>&1)" "enviando 5 arquivos"; quero "pasta e variáveis" "$($K exec -T web sh -c 'echo $B; cat /conf.txt /d/banco /d/feito' | xargs)" "2 c1 inicio ana"
$K exec -T web sh -c 'echo mudou > /d/banco'; $K up -d > o 2>&1; grep -q enviando o; quero "sem mudança não envia" $? 1; echo c22 > loja/conf.txt; tem "envia só o que mudou" "$($K up -d 2>&1)" "enviando 1 arquivos"
quero "o dado do contêiner fica" "$($K exec -T web cat /d/banco)" mudou; (cd loja && $R compose ps -q | wc -l > ../o); quero "da própria pasta" "$(cat o)" 1; tem "nome do projeto" "$($R compose ls 2>&1)" loja
L=$(ls -d ../$C/remoto/projeto-*/loja); quero ".git não vai" "$(ls -A $L | grep -c .git)" 0; echo 'services: {web: {environment: [EXTRA=1]}}' > loja/compose.override.yaml; (cd loja && $R compose config > ../o 2>&1); grep -q EXTRA o; quero "complemento vai" $? 0
rm loja/compose.override.yaml; (cd loja && $R compose config > ../o 2>&1); grep -q EXTRA o; quero "o que apagou some lá" $? 1; quero "e só ele" "$(cat $L/dados/banco)" mudou
tem "watch" "$($K watch 2>&1)" "não funciona em outro"; tem "arquivo fora da pasta" "$($R compose -f loja/compose.yaml --env-file env ps 2>&1)" "fora da pasta do projeto"; $K down -t 0 > /dev/null 2>&1; quero "down" "$($R ps -aq --filter label=com.docker.compose.project=loja | wc -l)" 0
# segurança do lado de lá
F=$($R -c default __remote send ../x y 2>&1); tem "pasta recusada" "$F" "recusado"; tem "projeto não é provisório" "$($R -c default __remote forget projeto-x 2>&1)" "não é provisória"
$R rm -f um c3 > /dev/null 2>&1; quero "nada ficou lá" "$(ls ../$C/tmp | wc -l)" 0; echo "falhas: $falhas em ${SECONDS}s"
