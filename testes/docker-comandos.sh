# Os comandos do Docker que mexem em contêineres prontos: cp, diff, commit, attach... (precisa de testes/imagens-registro.sh antes)
C=casa-dk; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-dk; cp -a semente $C; mkdir cx-dk; falhas=0; N="--network none"
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }

$R run -d $N --name a -l cor=azul -l lista=x,y alpine sh -c 'echo saida; echo problema >&2; exec sleep 300' >/dev/null
# listas e modelos
quero "ps --format" "$($R ps --format '{{.Names}} {{.Image}} {{.State}} {{.Label "lista"}}')" "a alpine:latest running x,y"
tem "ps --format json" "$($R ps --format json)" '"Names":"a"'
quero "ps table" "$($R ps --format 'table {{.Names}}\t{{.State}}' | head -1)" "NAMES   STATE"
quero "ps --filter" "$($R ps -aq --filter label=cor=azul --filter status=running | wc -l) $($R ps -aq --filter label=cor=verde | wc -l) $($R ps -aq -f name=^a\$ | wc -l)" "1 0 1"
tem "filtro que não existe" "$($R ps --filter voar=1 2>&1)" "voar não existe"
quero "inspect -f" "$($R inspect -f '{{.State.Running}} {{.Config.Labels.cor}} {{index .Config.Labels "lista"}}' a)" "true azul x,y"
quero "inspect de vários" "$($R inspect a alpine nada 2>/dev/null | python3 -c 'import json,sys; print(len(json.load(sys.stdin)))')" 2
quero "container inspect e image inspect" "$($R container inspect -f '{{.Name}}' a; $R image inspect -f '{{.Os}}' alpine)" "$(printf '/a\nlinux')"
quero "images --format" "$($R images --format '{{.Repository}}:{{.Tag}}' alpine)" "alpine:latest"
# logs
quero "saída e erros separados" "$($R logs a 2>/dev/null)|$($R logs a 2>&1 >/dev/null)" "saida|problema"
quero "logs -t" "$($R logs -t a 2>/dev/null | grep -cE '^20[0-9-]+T[0-9:.]+Z saida$')" 1
quero "logs --since" "$($R logs --since 2099-01-01 a 2>&1 | wc -l) $($R logs --since 10m a 2>&1 | wc -l)" "0 2"
# cp
echo oi > cx-dk/f; mkdir -p cx-dk/pasta/sub; echo dentro > cx-dk/pasta/sub/x
$R cp cx-dk/f a:/tmp; $R cp cx-dk/f a:/tmp/outro; $R cp cx-dk/pasta a:/tmp; $R cp cx-dk/pasta/. a:/tmp/solto 2>/dev/null; $R cp cx-dk/pasta a:/novo
quero "cp para dentro" "$($R exec a sh -c 'cat /tmp/f /tmp/outro /tmp/pasta/sub/x /novo/sub/x; stat -c %u /tmp/f' | xargs)" "oi oi dentro dentro 0"
$R cp a:/etc/hostname cx-dk/; $R cp a:/tmp/pasta cx-dk/volta; $R cp a:/tmp/pasta/. cx-dk/so; mkdir cx-dk/ja; $R cp a:/tmp/pasta cx-dk/ja
quero "cp para fora" "$(wc -l < cx-dk/hostname; cat cx-dk/volta/sub/x cx-dk/so/sub/x cx-dk/ja/pasta/sub/x | xargs)" "$(printf '1\ndentro dentro dentro')"
quero "cp em tar" "$($R cp a:/tmp/pasta - | tar t | sort | xargs)" "pasta/ pasta/sub/ pasta/sub/x"
tar c -C cx-dk f | $R cp - a:/var; quero "tar para dentro" "$($R exec a cat /var/f)" oi
$R exec a ln -s /etc/hostname /tmp/link; $R cp -L a:/tmp/link cx-dk/seguiu; quero "cp -L segue o link" "$(test -L cx-dk/seguiu; echo $?)" 1
tem "cp do que não existe" "$($R cp a:/nada . 2>&1)" "não existe no contêiner"; tem "cp para pasta que não existe" "$($R cp cx-dk/f a:/nada/ 2>&1)" "não existe"
quero "cp não sai do contêiner" "$($R exec a ln -s / /tmp/raiz; echo mal > cx-dk/fuga-dk; $R cp cx-dk/fuga-dk a:/tmp/raiz/; ls /fuga-dk 2>/dev/null; $R exec a cat /fuga-dk)" mal
# diff, commit, export, save, load, import
D=$($R diff a); tem "diff: novo" "$D" "A /novo/sub/x"; tem "diff: mudou" "$D" "C /tmp"; quero "diff não mostra o que é do motor" "$(echo "$D" | grep -cE 'hostname|/proc|/dev|resolv')" 0
ID=$($R commit -m teste -c 'CMD ["cat","/novo/sub/x"]' -c 'ENV X=1' a feita:1); quero "commit" "$($R run --rm $N feita:1) $($R image inspect -f '{{.Id}}' feita:1)" "dentro $ID"
$R export a -o cx-dk/a.tar; quero "export" "$(tar tf cx-dk/a.tar | grep -c '^novo/sub/x$')" 1
quero "import" "$($R import -c 'CMD ["cat","/var/f"]' cx-dk/a.tar trazida:1 >/dev/null; $R run --rm $N trazida:1)" oi
$R save -o cx-dk/s.tar feita:1 alpine; $R rmi feita:1 >/dev/null; quero "load" "$($R load -i cx-dk/s.tar | grep -c feita:1; $R run --rm $N feita:1)" "$(printf '1\ndentro')"
quero "save em cano" "$($R save feita:1 | tar t | grep -c manifest.json)" 1
# pause, rename, port, top, stats, update, exec -d, wait
$R pause a >/dev/null; quero "pause" "$($R inspect -f '{{.State.Status}}' a)" paused; tem "exec em pausado" "$($R exec a true 2>&1)" "unpause"; $R unpause a >/dev/null; quero "unpause" "$($R exec a echo vivo)" vivo
$R rename a b; quero "rename" "$($R ps --format '{{.Names}}')" b
tem "top" "$($R top b)" "sleep 300"
S=$($R stats --no-stream --format '{{.Name}} {{.PIDs}} {{.MemUsage}}' b); tem "stats" "$S" "b 1 "; tem "stats em tabela" "$($R stats --no-stream)" "MEMÓRIA"
$R update -m 64m --cpus 0.5 b >/dev/null; quero "update ao vivo" "$($R exec b sh -c 'cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/cpu.max' | xargs)" "67108864 50000 100000"
$R exec -d b sh -c 'sleep 0.3; echo feito > /tmp/d'; sleep 1.2; quero "exec -d" "$($R exec b cat /tmp/d)" feito
printf 'DO=arquivo\n' > cx-dk/env; quero "exec --env-file" "$($R exec --env-file cx-dk/env b sh -c 'echo $DO')" arquivo
# attach
$R run -dit $N --name eco alpine cat >/dev/null
quero "attach manda e recebe" "$( (sleep 0.5; echo ola; sleep 0.5) | timeout 5 $R attach eco | tr -d '\r' | sort -u)" ola
$R run -di $N --name fim alpine sh -c 'read x; echo "li $x"; exit 5' >/dev/null; S=$(echo algo | timeout 10 $R attach fim); quero "attach devolve o código" "$? $S" "5 li algo"
$R run -d $N --name sinal alpine sh -c 'trap "echo parei; exit 3" INT; while true; do sleep 0.1; done' >/dev/null
$R attach sinal > cx-dk/at & P=$!; sleep 0.7; kill -INT $P; wait $P; quero "Ctrl+C no attach" "$? $(cat cx-dk/at)" "3 parei"
quero "attach em parado" "$($R attach fim >/dev/null 2>&1; echo $?)" 1
# events e filtros de data
quero "events" "$($R events --since 10m --until 0s --filter container=eco --filter type=container --format '{{.Action}}' | xargs)" "create start attach"
quero "events ao vivo" "$( (sleep 0.6; $R kill eco >/dev/null) & timeout 3 $R events --filter event=die --format '{{.Actor.Attributes.name}} {{.Actor.Attributes.exitCode}}')" "eco 137"
# opções do run
$R run $N --cidfile cx-dk/cid --name c1 -v /dados alpine sh -c 'echo guardado > /dados/x'; quero "cidfile" "$($R inspect -f '{{.Id}}' c1)" "$(cat cx-dk/cid)"
quero "volumes-from" "$($R run --rm $N --volumes-from c1:ro alpine sh -c 'cat /dados/x; touch /dados/y 2>/dev/null || echo travado' | xargs)" "guardado travado"
quero "tmpfs" "$($R run --rm $N --tmpfs /t:size=1m,noexec alpine sh -c 'cp /bin/busybox /t/ls; chmod +x /t/ls; /t/ls 2>/dev/null || echo nao; df -k /t | tail -1 | xargs | cut -d" " -f2' | xargs)" "nao 1024"
printf '# nada\na=1\nb=2\n' > cx-dk/lb; quero "label-file" "$($R create $N --name lf --label-file cx-dk/lb alpine >/dev/null; $R inspect -f '{{.Config.Labels.a}}{{.Config.Labels.b}}' lf)" 12
$R run -d $N --name sa --health-cmd 'test -f /ok' --health-interval 200ms --health-retries 2 alpine sleep 60 >/dev/null; sleep 1.6; quero "health-cmd falha" "$($R ps -q -f health=unhealthy | wc -l)" 1
$R exec sa touch /ok; sleep 1; quero "e melhora" "$($R ps --format '{{.Status}}' -f name=sa | grep -o '(healthy)')" "(healthy)"
quero "ps -l, -n e tamanho" "$($R ps -l --format '{{.Names}}'; $R ps -qn 3 | wc -l; $R ps -as | grep -c TAMANHO)" "$(printf 'sa\n3\n1')"
$R rm -f sa >/dev/null; V=$($R container prune -f | tail -1); tem "container prune" "$V" "contêineres removidos: "; quero "prune poupa os ligados" "$($R ps -a --format '{{.Names}}')" b
$R tag feita:1 sobra:1; $R image prune -af >/dev/null; quero "image prune" "$($R images -q --filter reference='sobra*' | wc -l) $($R images -q alpine | wc -l)" "0 1"
$R rm -f b >/dev/null; rm -rf $C cx-dk; echo "FALHAS: $falhas"
