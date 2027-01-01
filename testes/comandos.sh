# Os comandos do terminal (precisa de testes/imagens-registro.sh antes, que guarda a alpine).
C=casa-cmd; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C ctx2; cp -a semente $C; mkdir ctx2; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }

$R run -d --name a --label x --label y=1 alpine sh -c 'i=0; while [ $i -lt 5000 ]; do echo linha $i; i=$((i+1)); done; sleep 300' >/dev/null
$R run -d --name b --rm alpine sleep 300 >/dev/null
S=$($R stop -t 0 b nada a 2>&1); quero "um erro não para os outros" "$?" 1; tem "conta o erro" "$S" "erro: "; quero "parou o que dava" "$(echo "$S" | grep -c '^[ab]$')" 2
quero "o --rm sumiu" "$($R ps -a | grep -c 'sleep 300.* b$')" 0
quero "start" "$($R start a)" a
quero "logs cortado sem erro" "$($R logs a 2>&1 | head -2 | tail -1)" "linha 1"
quero "logs -f cortado termina" "$(timeout 10 $R logs -f a 2>&1 | head -1)" "linha 0"
until $R logs a | grep -q "linha 4999"; do sleep 0.2; done; quero "tail" "$($R logs --tail 2 a | head -1)" "linha 4998"
tem "tail errado" "$($R logs --tail x a 2>&1)" "número de linhas"
$R exec a naoexiste 2>/tmp/e; quero "exec de programa que não existe" "$?" 127; tem "e diz qual" "$(cat /tmp/e)" naoexiste
$R exec a sh -c 'exit 9'; quero "código do exec" "$?" 9
quero "entrada do exec" "$(echo oi | $R exec -i a cat)" oi
$R run --rm alpine naoexiste 2>/dev/null; quero "run de programa que não existe" "$?" 127
quero "e não sobra contêiner" "$($R ps -aq | wc -l)" 1
quero "entrada do run" "$(echo oi | $R run -i --rm alpine cat)" oi
S=$($R run --name a imagem-que-nao-existe 2>&1); quero "nome repetido avisa antes de baixar" "$S" "erro: já existe um contêiner chamado a"
quero "erros não se repetem" "$($R inspect nada 2>&1)" "erro: não há contêiner nem imagem chamado nada"
tem "inspect de contêiner" "$($R inspect a)" '"Name": "/a"'; tem "inspect de imagem" "$($R inspect alpine)" '"RepoTags"'
quero "wait" "$( (sleep 1; $R kill a >/dev/null) & $R wait a)" 137
quero "rm" "$($R rm a)" a
for erro in "-p x" "--cap-add VOAR" "--device sda" "--ulimit x=1" "--sysctl kernel.panic=1" "--dns x" "--tmpfs x" "--security-opt x" "--memory-swap 1g" "--pid x" "--add-host x" "-v /a:b" "--cpus 0" "--memory x" "--restart talvez" "--network nada" "--workdir x" "--stop-signal X" "--pids-limit 0" "--mount type=x,target=/a" "--env-file /nada" "-v /a:/x -v /b:/x"; do
  $R run --rm $erro alpine true >/tmp/e 2>&1; [ $? = 1 ] && grep -q "^erro: " /tmp/e || { falhas=$((falhas+1)); echo "FALHA run $erro: $(cat /tmp/e)"; }
done; quero "opções erradas não criam nada" "$($R ps -aq | wc -l) $($R volume ls -q | wc -l)" "0 0"

quero "volume create" "$($R volume create dados)" dados
quero "pasta relativa" "$(echo conteudo > ctx2/f; $R run --rm -v ./ctx2:/c:ro -v dados:/d alpine sh -c 'cp /c/f /d; cat /d/f; touch /c/x 2>/dev/null || echo travado' | xargs)" "conteudo travado"
quero "sem resposta não apaga" "$($R volume prune -a </dev/null 2>&1 | tail -1 | grep -o 'cancelado$'; $R volume ls -q)" "$(printf 'cancelado\ndados')"
$R run -d --name usa -v dados:/d alpine sleep 60 >/dev/null
$R volume rm dados >/dev/null 2>&1; quero "volume em uso não sai" "$?" 1
$R volume prune -af >/dev/null; quero "nem na limpeza" "$($R volume ls -q)" dados
tem "tabela de volumes" "$($R volume ls)" "dados"
quero "network" "$($R network create minha >/dev/null; $R network ls -q | grep -c minha; $R network inspect minha | grep -c '"Containers": {}'; $R network rm minha)" "$(printf '1\n1\nminha')"
$R rm -f usa >/dev/null; $R volume prune -af >/dev/null; quero "limpou" "$($R volume ls -q)" ""

printf 'FROM alpine\nARG QUEM=padrao\nARG OUTRO=x\nRUN echo $QUEM $OUTRO > /q\n' > ctx2/Dockerfile
OUTRO=ambiente $R build --build-arg QUEM --build-arg OUTRO --label z -t arg ctx2 >/dev/null 2>&1; quero "build-arg do ambiente" "$($R run --rm arg cat /q)" "padrao ambiente"
tem "history" "$($R history arg)" 'echo $QUEM'
quero "tag e rmi" "$($R tag arg outro:2; $R rmi outro:2 nada 2>/dev/null; echo $?)" "$(printf 'etiqueta removida: outro:2\n1')"
quero "images -q" "$($R images -q | wc -l)" 3
tem "df" "$($R system df)" "total em disco"; tem "info" "$($R info)" "Contêineres:   0"; tem "self-test" "$($R self-test)" "autoteste OK"; tem "version" "$($R version)" "roda contêineres aqui: sim"
tem "prune sem resposta" "$($R system prune -a </dev/null)" cancelado; quero "nada saiu" "$($R images -q | wc -l)" 3
$R system prune -af >/dev/null; quero "prune" "$($R images -q | wc -l)" 0
tem "login sem senha" "$($R login -u x </dev/null 2>&1)" "password-stdin"; tem "logout" "$($R logout https://ghcr.io/x)" "Não havia login em ghcr.io"
tem "aplicativo: pedido errado" "$(echo '{"action":"run","image":"alpine","ports":["x"]}' | $R __desktop-api)" '"ok":false'
rm -rf $C ctx2; echo "FALHAS: $falhas"
