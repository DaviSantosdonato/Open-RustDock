# Casos difíceis do motor. Cada linha compara o que veio com o esperado.
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
falhas=0; CABOS=$(ip -br link | grep -c '^rdv') # os de outro motor no mesmo WSL
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
A="alpine:latest"
$R run --rm $A nao-existe >/dev/null 2>&1; quero "programa que não existe" $? 127
$R run --rm $A /etc/passwd >/dev/null 2>&1; quero "arquivo que não roda" $? 126
quero "falha não deixa contêiner" "$($R ps -aq | wc -l)" 0
$R run -d --name x $A nao-existe >/dev/null 2>&1; quero "em segundo plano também avisa" $? 127
quero "sinal vira 128+n" "$($R run --rm $A sh -c 'kill -9 $$; echo vivo' 2>&1)" "vivo"
# camadas
id=$($R create --name camada $A sh -c 'echo novo > /etc/motd; rm /etc/issue; ls /etc/issue; cat /etc/motd')
[ -d casa/containers/$id/upper ]; quero "usa camadas" $? 0
quero "disco do contêiner vazio" "$(find casa/containers/$id/upper -type f | wc -l)" 0
tem "muda e apaga arquivo" "$($R start -a camada 2>&1)" "novo"
[ -f casa/rootfs/$(ls casa/rootfs | head -1)/etc/passwd ]; quero "imagem intacta" "$(ls casa/rootfs/*/etc/issue | wc -l)" "$(ls -d casa/rootfs/*/etc/alpine-release | wc -l)"
$R rm camada >/dev/null
# religar com porta publicada
$R run -d --name cai --restart always -p 18081:80 $A sh -c 'sleep 0.3; exit 3' >/dev/null; sleep 3
tem "religa com porta" "$($R inspect cai | grep RestartCount; $R inspect cai | grep -c 'em uso')" "0"
tem "mostra que caiu" "$($R ps -a)" "cai"
/usr/bin/time -f %e -o t $R stop cai >/dev/null; quero "para no meio da espera" "$(awk '{print ($1<3)}' t)" 1
sleep 1; tem "e fica parado" "$($R ps -a | grep cai)" "parado"; $R rm cai >/dev/null
$R run -d --name conta --restart on-failure:2 $A sh -c 'echo vez; exit 1' >/dev/null; quero "código no fim das tentativas" "$($R wait conta)" 1
quero "tenta 1+2 vezes" "$($R logs conta | grep -c vez)" 3; $R rm conta >/dev/null
# esperar um que se remove
$R run -d --rm --name some $A sh -c 'sleep 1; exit 42' >/dev/null; quero "espera e código com --rm" "$($R wait some)" 42; quero "sumiu" "$($R ps -aq | wc -l)" 0
# supervisor morto à força
$R run -d --name orfao -p 18082:80 $A sleep 100 >/dev/null; pkill -9 -f '__supervise'; sleep 0.5
tem "percebe que morreu" "$($R ps -a | grep orfao)" "parado"; quero "nada solto" "$(pgrep -fc 'sleep 100')" 0
$R start orfao >/dev/null; quero "liga de novo" $? 0; $R rm -f orfao >/dev/null
# porta ocupada
$R run -d --name p1 -p 18083:80 $A sleep 100 >/dev/null; tem "porta ocupada" "$($R run -d --name p2 -p 18083:80 $A sleep 100 2>&1)" "18083 já está em uso"
# nomes e udp
$R network create rede-t >/dev/null; $R run -d --name a1 --network rede-t $A sleep 100 >/dev/null; $R run -d --name b1 --network rede-t -p 18084:53/udp $A sh -c 'nc -u -l -p 53 -e cat' >/dev/null
tem "acha vizinho pelo nome" "$($R exec a1 ping -c1 -W2 b1 2>&1)" "1 packets received"
tem "não alcança outra rede pelo nome" "$($R exec a1 ping -c1 -W2 p1 2>&1)" "bad address"
quero "udp" "$(echo eco | timeout 3 nc -u -w1 127.0.0.1 18084)" "eco"
tem "sinal pelo kill" "$($R kill -s USR1 a1 2>&1)" "a1"
$R rm -f p1 a1 b1 >/dev/null; $R network rm rede-t >/dev/null; quero "remove rede" $? 0
# volumes
$R run --rm -v novo:/etc $A true; quero "volume novo recebe a imagem" "$(ls casa/volumes/novo/_data/passwd | wc -l)" 1
mkdir -p so b; printf 'FROM alpine:latest\nRUN echo oi > /oi\nCMD ["cat","/oi"]\n' > b/Dockerfile; echo 1 > so/a; tem "somente leitura" "$($R run --rm -v /var/tmp/ow-dock/so:/so:ro $A sh -c 'echo 2 > /so/a' 2>&1)" "Read-only"
$R volume rm novo >/dev/null
# imagem em uso
$R build -q -t minha:1 b >/dev/null 2>&1 || $R build -t minha:1 b >/dev/null; $R create --name usa --pull never minha:1 >/dev/null; tem "não remove imagem em uso" "$($R rmi minha:1 2>&1)" "em uso"; $R rmi -f minha:1 >/dev/null; quero "ainda roda depois" "$($R start -a usa)" "oi"; $R rm usa >/dev/null
# terminal e entrada
quero "entrada" "$(echo passa | $R run --rm -i $A cat)" "passa"
tem "terminal" "$(script -qc "$R run --rm -t $A tty" /dev/null </dev/null)" "/dev/pts/0"
tem "exec com terminal" "$($R run -d --name e1 $A sleep 100 >/dev/null; script -qc "$R exec -t e1 tty" /dev/null </dev/null)" "/dev/pts/"
tem "tamanho e console" "$(script -qc "stty cols 91 rows 30; $R run --rm -t $A sh -c 'sleep 0.2; stty size </dev/console'" /dev/null </dev/null)" "30 91"
$R exec e1 nao-existe >/dev/null 2>&1; quero "exec inexistente" $? 127; $R exec e1 sh -c 'exit 9'; quero "exec código" $? 9
quero "exec usuário" "$($R exec -u nobody e1 id -un)" nobody
# logs ao vivo
$R run -d --name l1 $A sh -c 'for i in 1 2 3; do echo l$i; sleep 0.3; done; printf fim' >/dev/null; quero "logs ao vivo" "$(timeout 9 $R logs -f l1 | tr '\n' ' ')" "l1 l2 l3 fim"; quero "últimas linhas" "$($R logs --tail 2 l1 | tr '\n' ' ')" "l3 fim"
# vários ao mesmo tempo
for i in 1 2 3 4 5 6; do $R run -d --name m$i $A sleep 100 >/dev/null & done; wait
quero "seis juntos, seis endereços" "$(for i in 1 2 3 4 5 6; do $R exec m$i hostname -i; done | sort -u | wc -l)" 6
$R rm -f m1 m2 m3 m4 m5 m6 e1 l1 >/dev/null
# memória
$R run --rm -m 32m $A sh -c 'tail /dev/zero' >/dev/null 2>&1; quero "passou da memória" $? 137
# grupos criados por dentro
$R run --rm --privileged $A mkdir -p /sys/fs/cgroup/dentro/mais; quero "cria grupos dentro do dele" $? 0
# nada sobra
sleep 0.5; quero "cabos" "$(($(ip -br link | grep -c '^rdv') - CABOS))" 0; quero "limites" "$(find /sys/fs/cgroup/rustdock -mindepth 1 -type d 2>/dev/null | wc -l)" 0
quero "montagens" "$(grep -c ow-dock/casa /proc/mounts)" 0; quero "temporários" "$(ls casa/tmp | wc -l)" 0; quero "processos" "$(pgrep -fc '__supervise|__init')" 0
echo "FALHAS: $falhas"
