# Equipes separadas: cada uma tenta ver, usar e derrubar o que é da outra.
C=casa-equipes; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa-equipes; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
T=/var/tmp/ow-dock/chaves-equipes; falhas=0; P=23770
rm -rf /var/tmp/ow-dock/casa-equipes /var/tmp/ow-dock/chaves-equipes; mkdir -p $T
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
nao(){ case "$2" in *"$3"*) falhas=$((falhas+1)); echo "FALHA $1: [$2] tem [$3]";; *) echo "ok    $1 (${SECONDS}s)";; esac; }
D=/var/tmp/ow-dock/docker-cli/docker; export DOCKER_CONFIG=$T/cfg; mkdir -p $T/cfg/cli-plugins; ln -s /var/tmp/ow-dock/docker-cli/plugins/docker-buildx $T/cfg/cli-plugins/
d(){ local quem=$1; shift; DOCKER_HOST=tcp://localhost:$P DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=$T/$quem timeout 40 $D "$@" 2>&1; }
pede(){ local quem=$1 metodo=$2 rota=$3; shift 3; curl -s -m 20 -w ' %{http_code}' -X "$metodo" --cacert $T/$quem/ca.pem --cert $T/$quem/cert.pem --key $T/$quem/key.pem "https://localhost:$P$rota" "$@"; }
entra(){ local nome=$1; shift; local pasta; pasta=$($R team add $nome "$@" --pasta $T 2>&1 | grep -oE "$T/[^ ]+" | head -1); mv -T "$pasta" "$T/$nome"; }
ip(){ $R inspect "$1" | grep -oE '"IPAddress": *"[0-9.]+"' | grep -oE '[0-9]+\.[0-9.]+' | head -1; }
[ -d semente ] && cp -a semente $C
$R image inspect alpine:latest >/dev/null 2>&1 || $R pull alpine:latest >/dev/null 2>&1

$R team on --porta $P >/dev/null 2>&1
entra ana --papel operador --equipe loja; entra bia --papel operador --equipe loja; entra caio --papel operador --equipe escola
entra sol --papel operador; entra leo --papel leitor --equipe loja; entra adm --papel administrador
tem "a lista mostra a equipe" "$($R team ls | grep ana)" "loja"
tem "nome de equipe torto" "$($R team add x --equipe ../y --pasta $T 2>&1)" "inválido"

# cada uma cria as suas coisas
d ana run -d --name site -e SENHA=segredo1 -v dados:/d alpine sh -c 'echo da-loja > /d/a; while true; do echo ola | nc -l -p 80; done' >/dev/null
d caio run -d --name aula alpine sleep 600 >/dev/null
$R run -d --name dono alpine sleep 600 >/dev/null 2>&1
d sol run -d --name avulso alpine sleep 600 >/dev/null
nomes(){ d $1 ps -a --format '{{.Names}}' | sort | tr '\n' ' '; }
quero "a loja vê a loja" "$(nomes ana)" "site "; quero "colega vê também" "$(nomes bia)" "site "; quero "leitor da loja" "$(nomes leo)" "site "
quero "a escola vê a escola" "$(nomes caio)" "aula "; quero "sem equipe vê o que é de ninguém" "$(nomes sol)" "avulso dono "
quero "administrador vê tudo" "$(nomes adm)" "aula avulso dono site "
tem "colega usa" "$(d bia exec site cat /d/a)" "da-loja"

# a escola tenta mexer na loja, pelo nome, pelo ID e pelo começo do ID
site=$($R inspect site | grep -oE '"Id": *"[0-9a-f]{64}"' | grep -oE '[0-9a-f]{64}' | head -1)
for quem in caio sol; do for c in "inspect site" "logs site" "exec site id" "stop site" "start site" "restart site" "rm site" "kill site" "pause site" "rename site z" "cp site:/d/a -" "export site" "commit site roubo" "attach --no-stdin site" "stats --no-stream site" "top site" "diff site" "port site" "wait site" "update --memory 64m site" "inspect $site" "rm ${site:0:12}" "run --rm --volumes-from site alpine cat /d/a" "run --rm --net container:site alpine id"; do
  r=$(d $quem $c </dev/null | head -c 600 | tr -d '\0'); case "$r" in *"não encontrado"*|*"não existe"*|*"404"*|*"o such"*|*"só um administrador"*) echo "ok    $quem não: $c";; *) falhas=$((falhas+1)); echo "FALHA $quem conseguiu: $c: $r";; esac
done; done
for quem in caio sol; do d $quem rm -f site >/dev/null; done
quero "o site continua de pé" "$(d ana inspect -f '{{.State.Running}} {{.Name}}' site)" "true /site"
id=$(pede ana POST /containers/site/exec -H 'Content-Type: application/json' -d '{"Cmd":["id"],"AttachStdout":true}' | grep -oE '[0-9a-f]{64}')
tem "exec alheio: ver" "$(pede caio GET /exec/$id/json)" " 404"; tem "exec alheio: rodar" "$(pede caio POST /exec/$id/start -H 'Content-Type: application/json' -d '{}')" " 404"
tem "nome já usado por outra" "$(d caio run -d --name site alpine true)" "fora da sua equipe"
d caio run -d --name troca --label openworld.rustdock.team=loja alpine true >/dev/null; quero "não dá para trocar o dono" "$(d caio inspect -f '{{index .Config.Labels "openworld.rustdock.team"}}' troca)" escola
nao "nem criando pela rota" "$(pede caio POST '/containers/create?name=falso' -H 'Content-Type: application/json' -d '{"Image":"alpine","Labels":{"openworld.rustdock.team":"loja"}}'; nomes ana)" "falso"; d caio rm -f falso troca >/dev/null

# volumes
tem "volume alheio" "$(d caio run --rm -v dados:/d alpine cat /d/a)" "fora da sua equipe"
nao "nem na lista" "$(d caio volume ls -q; d sol volume ls -q)" "dados"; tem "na da loja" "$(d bia volume ls -q)" "dados"
tem "inspecionar" "$(d caio volume inspect dados)" "não existe"; tem "apagar" "$(d caio volume rm -f dados)" "não existe"
tem "criar com o mesmo nome" "$(d caio volume create dados)" "fora da sua equipe"

# redes
meu=$(ip site); tem "o site tem endereço" "$meu" "."
quero "a loja fala com a loja" "$(d bia run --rm alpine nc -w 3 $meu 80 </dev/null)" "ola"
for quem in caio sol; do nao "$quem não chega no site" "$(d $quem run --rm alpine nc -w 2 $meu 80 </dev/null)" "ola"; done
d ana network create interna >/dev/null; d ana network connect --alias vitrine interna site
quero "pelo nome na rede da loja" "$(d bia run --rm --net interna alpine nc -w 3 vitrine 80 </dev/null)" "ola"
nao "rede fora da lista" "$(d caio network ls --format '{{.Name}}')" "interna"
for c in "network inspect interna" "network rm interna" "network connect interna aula" "run --rm --net interna alpine id" "network rm equipe-loja" "network inspect equipe-loja"; do tem "escola não: $c" "$(d caio $c)" "não existe"; done
nao "a bridge não mostra os outros" "$(d caio network inspect bridge)" "site"
tem "nome reservado" "$(d sol network create equipe-nova)" "feitas pelo motor"

# imagens
mkdir -p $T/b; printf 'FROM alpine\nRUN echo da-loja > /f\nCMD cat /f\n' > $T/b/Dockerfile
d ana build -t loja:1 $T/b >/dev/null; quero "a colega roda a imagem" "$(d bia run --rm loja:1)" da-loja
img=$(d ana image inspect -f '{{.Id}}' loja:1); tem "tem ID" "$img" "sha256:"
nao "fora da lista" "$(d caio images)" "loja"
for c in "image inspect loja:1" "image inspect $img" "run --rm $img" "save $img" "rmi -f $img" "rmi loja:1" "tag $img minha:1" "history loja:1"; do nao "escola não: $c" "$(d caio $c </dev/null | head -c 400 | tr -d '\0')" "da-loja"; done
quero "a imagem continua" "$(d ana run --rm loja:1)" da-loja
printf 'FROM alpine\nRUN echo da-escola > /f\nCMD cat /f\n' > $T/b/Dockerfile
d caio build -t loja:1 $T/b >/dev/null; quero "o mesmo nome, cada uma com a sua" "$(d caio run --rm loja:1) $(d ana run --rm loja:1)" "da-escola da-loja"
d caio tag loja:1 alpine:latest; quero "não troca o alpine dos outros" "$(d ana run --rm alpine ls /f 2>&1 | grep -c '^/f$') $($R run --rm alpine ls /f 2>&1 | grep -c '^/f$')" "0 0"
d caio rmi -f alpine:latest >/dev/null; tem "o alpine de todos fica" "$(d caio rmi alpine:latest)" "só um administrador"
d caio image prune -af >/dev/null; quero "limpar não leva o dos outros" "$(d ana run --rm loja:1) $($R run --rm alpine echo sim)" "da-loja sim"

# builds: passo, cache e downloads
printf 'FROM alpine\nRUN --mount=type=cache,target=/c echo segredo-da-loja > /c/x\n' > $T/b/Dockerfile; d ana build --no-cache $T/b >/dev/null
printf 'FROM alpine\nRUN --mount=type=cache,target=/c cat /c/x; echo fim\n' > $T/b/Dockerfile; nao "cache de build separado" "$(d caio build --no-cache --progress plain $T/b)" "segredo-da-loja
"
mkdir -p $T/w; echo so-do-computador > $T/w/x; python3 -m http.server 23999 --bind 127.0.0.1 -d $T/w >/dev/null 2>&1 & web=$!; sleep 1
quero "o computador tem um serviço" "$(curl -s http://127.0.0.1:23999/x)" "so-do-computador"
printf "FROM alpine\nRUN (wget -T 2 -qO- http://127.0.0.1:23999/x; nc -w 2 $meu 80 </dev/null; wget -T 15 -qO /dev/null http://example.com && echo saiu); echo fim\n" > $T/b/Dockerfile
r=$(d caio build --no-cache --progress plain $T/b); nao "o passo não chega no computador" "$r" "so-do-computador"; nao "nem na loja" "$r" " ola"; tem "mas sai para a internet" "$r" " saiu"
r=$(DOCKER_BUILDKIT=0 d caio build --no-cache $T/b); nao "nem pelo jeito antigo" "$r" "so-do-computador"; tem "que também sai" "$r" "saiu"
printf 'FROM alpine\nADD http://127.0.0.1:23999/x /x\nRUN cat /x\n' > $T/b/Dockerfile
for u in 127.0.0.1 localhost 0x7f.1 '[::ffff:127.0.0.1]'; do sed -i "s#ADD http://.*:23999#ADD http://$u:23999#" $T/b/Dockerfile; r=$(DOCKER_BUILDKIT=0 d caio build --no-cache $T/b); tem "ADD de $u" "$r" "deste computador"; done
tem "contexto deste computador" "$(d caio build http://localhost:23999/x.git)" "erro"
kill $web 2>/dev/null; wait $web 2>/dev/null
quero "não sobra rede de passo" "$(/sbin/ip -4 -br addr | grep -c '^rdbr.* 10\.255\.')" 0

# contagem, eventos e limpeza
quero "info conta só o seu" "$(d caio info -f '{{.Containers}}')" 1
nao "df não mostra os outros" "$(d caio system df -v)" "site"
nao "métricas também não" "$(pede caio GET /metrics)" 'site'
timeout 6 env DOCKER_HOST=tcp://localhost:$P DOCKER_TLS_VERIFY=1 DOCKER_CERT_PATH=$T/caio $D events > $T/ev 2>&1 & ev=$!; sleep 1
d ana restart -t 0 site >/dev/null; d ana volume create novo-loja >/dev/null; d ana network create nova-loja >/dev/null; d ana tag loja:1 loja:9; d caio restart -t 0 aula >/dev/null; wait $ev
tem "eventos da escola" "$(cat $T/ev)" "aula"; nao "sem os da loja" "$(cat $T/ev)" "loja"; nao "nem os do site" "$(cat $T/ev)" "site"
d ana stop -t 0 site >/dev/null; d caio container prune -f >/dev/null; d caio volume prune -af >/dev/null; d caio network prune -f >/dev/null; d sol system prune -af --volumes >/dev/null
d ana start site >/dev/null; quero "a limpeza de uma não leva a outra" "$(d ana exec site cat /d/a) $(d ana network ls -q -f name=interna | wc -l)" "da-loja 1"

# variável sem valor não traz a do motor
nao "sem as variáveis do computador" "$(pede caio POST '/containers/create?name=env' -H 'Content-Type: application/json' -d '{"Image":"alpine","Env":["RUSTDOCK_HOME"]}' >/dev/null; d caio inspect -f '{{.Config.Env}}' env)" "casa-equipes"

# mudar de equipe vale na hora
$R team group caio loja >/dev/null; quero "mudou de equipe" "$(nomes caio)" "site "
$R team group caio >/dev/null; quero "sem equipe" "$(nomes caio)" "avulso dono "
tem "o histórico conta" "$($R team history -n 50)" "equipe loja"

$R team off >/dev/null; $R rm -f site aula dono avulso env >/dev/null 2>&1
for n in interna nova-loja equipe-loja equipe-escola; do $R network rm $n >/dev/null 2>&1; done
pid=$(grep -oE '"engine": *[0-9]+' $C/team/state.json | grep -oE '[0-9]+'); [ -n "$pid" ] && kill "$pid" 2>/dev/null
rm -rf /var/tmp/ow-dock/casa-equipes /var/tmp/ow-dock/chaves-equipes; echo "FALHAS: $falhas"
