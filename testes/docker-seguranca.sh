# As opções de segurança e os ajustes finos do run (precisa de testes/imagens-registro.sh antes)
C=casa-dks; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-dks; cp -a semente $C; mkdir cx-dks; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
r(){ $R run --rm --network none "$@" 2>&1; }

caps(){ r "$@" alpine grep CapEff /proc/self/status | awk '{print $2}'; }
quero "poderes de sempre" "$(caps)" 00000000a00425fb
quero "cap-drop ALL" "$(caps --cap-drop ALL)" 0000000000000000
quero "cap-add" "$(caps --cap-drop ALL --cap-add net_admin)" 0000000000001000
quero "usuário comum não tem nenhum" "$(caps -u 1000)" 0000000000000000
quero "cap-drop vale" "$(r --cap-drop CHOWN alpine sh -c 'touch /a; chown 5 /a 2>/dev/null || echo nao')" nao
# filtro de chamadas
quero "filtro ligado" "$(r alpine grep Seccomp: /proc/self/status | awk '{print $2}')" 2
quero "mount recusado mesmo com o poder tirado do filtro" "$(r alpine mount -t tmpfs x /mnt >/dev/null; echo $?)" 1
quero "unshare recusado" "$(r alpine unshare -U true >/dev/null 2>&1; echo $?)" 1
quero "sem filtro" "$(r --security-opt seccomp=unconfined alpine grep Seccomp: /proc/self/status | awk '{print $2}')" 0
echo '{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO"}]}' > cx-dks/p.json
quero "perfil próprio" "$(r --security-opt seccomp=cx-dks/p.json alpine sh -c 'mkdir /a 2>/dev/null || echo barrado; touch /b && echo passou' | xargs)" "barrado passou"
quero "no-new-privileges" "$(r --security-opt no-new-privileges alpine grep -E 'NoNewPrivs|Seccomp:' /proc/self/status | awk '{print $2}' | xargs)" "1 2"
quero "com usuário comum" "$(r --security-opt no-new-privileges -u 1000 alpine sh -c 'id -u; grep Seccomp: /proc/self/status' | awk '{print $NF}' | xargs)" "1000 2"
quero "SYS_ADMIN monta" "$(r --cap-add SYS_ADMIN alpine sh -c 'mount -t tmpfs x /mnt && echo montou')" montou
# dispositivos
DISCO=$(lsblk -dno MAJ:MIN | head -1 | tr -d ' '); M=${DISCO%:*}; m=${DISCO#*:}
quero "nó do disco não abre" "$(r --cap-add MKNOD alpine sh -c "mknod /d b $M $m && (head -c 1 /d >/dev/null 2>&1 && echo LEU || echo barrado)")" barrado
quero "os de sempre funcionam" "$(r alpine sh -c 'head -c 4 /dev/urandom | wc -c; echo x > /dev/null && echo ok' | xargs)" "4 ok"
quero "device" "$(r --device /dev/kmsg:/dev/meu:r alpine sh -c 'test -c /dev/meu && echo tem; (echo x > /dev/meu) 2>/dev/null || echo so-leitura' | xargs)" "tem so-leitura"
quero "sem device não tem" "$(r alpine ls /dev/kmsg >/dev/null 2>&1; echo $?)" 1
# privileged
quero "privileged" "$(r --privileged alpine sh -c 'mount -t tmpfs x /mnt && echo montou; ls /dev | wc -l | awk "{print (\$1>30)}"; grep Seccomp: /proc/self/status' | awk '{print $NF}' | xargs)" "montou 1 0"
$R run -d --network none --name s alpine sleep 60 >/dev/null
quero "exec tem as mesmas travas" "$($R exec s grep -E 'CapEff|Seccomp:' /proc/self/status | awk '{print $2}' | xargs) $($R exec --privileged s grep Seccomp: /proc/self/status | awk '{print $2}')" "00000000a00425fb 2 0"
# só leitura
quero "read-only" "$(r --read-only --tmpfs /tmp -v solto:/v alpine sh -c 'touch /a 2>/dev/null || echo travado; touch /tmp/a /v/a /dev/shm/a && echo livre' | xargs)" "travado livre"
quero "proc/sys travado" "$(r alpine sh -c '(echo 1 > /proc/sys/vm/drop_caches) 2>/dev/null || echo travado')" travado
# limites
quero "ulimit" "$(r --ulimit nofile=100:200 --ulimit core=0 alpine sh -c 'ulimit -Sn; ulimit -Hn; ulimit -c' | xargs)" "100 200 0"
quero "sysctl" "$(r --sysctl net.ipv4.ip_forward=1 --sysctl kernel.msgmax=9000 alpine cat /proc/sys/net/ipv4/ip_forward /proc/sys/kernel/msgmax | xargs)" "1 9000"
quero "shm-size" "$(r --shm-size 2m alpine sh -c 'df -k /dev/shm | tail -1 | xargs | cut -d" " -f2')" 2048
quero "oom, grupo e cpuset" "$(r --oom-score-adj 300 --group-add 1234 --group-add audio --cpuset-cpus 0-1 alpine sh -c 'cat /proc/self/oom_score_adj; id -G; grep Cpus_allowed_list /proc/self/status' | awk '{$1=$1; print}' | sed 's/Cpus_allowed_list: //' | xargs)" "300 0 1 2 3 4 6 10 11 18 20 26 27 1234 0-1"
quero "cpu, reserva e swap" "$(r -c 2048 -m 64m --memory-swap 96m --memory-reservation 32m alpine sh -c 'cd /sys/fs/cgroup; cat cpu.weight memory.low memory.swap.max' | xargs)" "79 33554432 33554432"
$R run --network none --name gordo -m 16m alpine sh -c 'tail /dev/zero' >/dev/null 2>&1; quero "falta de memória" "$($R inspect -f '{{.State.OOMKilled}} {{.State.ExitCode}}' gordo)" "true 137"
# init, pid e ipc
quero "init recolhe órfãos" "$(r --init alpine sh -c '(sleep 0.1 &) ; sleep 0.6; echo $$; ps -o stat | grep -c Z' | xargs)" "2 0"
quero "init devolve o código" "$(r --init alpine sh -c 'exit 7'; echo $?)" 7
$R run -d --init --network none --name ini alpine sleep 100 >/dev/null; T=$SECONDS; $R stop ini >/dev/null; quero "init repassa o sinal" "$((SECONDS-T < 4)) $($R inspect -f '{{.State.ExitCode}}' ini)" "1 143"
quero "pid do outro" "$(r --pid container:s alpine ps | grep -c 'sleep 60')" 1
quero "pid do computador" "$(r --pid host alpine sh -c 'ps | wc -l' | awk '{print ($1>5)}')" 1
$R exec s sh -c 'echo dividido > /dev/shm/x'; quero "ipc do outro" "$(r --ipc container:s alpine cat /dev/shm/x)" dividido
# nomes
quero "dns" "$($R run --rm --dns 9.9.9.9 --dns-search casa --dns-option ndots:3 --add-host fixo:1.2.3.4 alpine sh -c 'grep -v "^#" /etc/resolv.conf; grep -o "1.2.3.4 fixo" /etc/hosts' | xargs)" "nameserver 9.9.9.9 search casa options ndots:3 1.2.3.4 fixo"
$R rm -f s gordo ini >/dev/null; rm -rf $C cx-dks; echo "FALHAS: $falhas"
