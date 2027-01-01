# IP fixo, redes internas, IPv6 e a parede entre as redes (precisa de testes/imagens-registro.sh antes)
C=casa-red; export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/$C; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock || exit 1
rm -rf $C cx-red; cp -a semente $C; mkdir cx-red; falhas=0
quero(){ if [ "$2" = "$3" ]; then echo "ok    $1 (${SECONDS}s)"; else falhas=$((falhas+1)); echo "FALHA $1: veio [$2], queria [$3]"; fi; }
tem(){ case "$2" in *"$3"*) echo "ok    $1 (${SECONDS}s)";; *) falhas=$((falhas+1)); echo "FALHA $1: [$2] não tem [$3]";; esac; }
liga(){ N=$1; shift; $R run -d --name $N "$@" alpine sleep 90 2>&1 | grep -E "erro|aviso"; }
pinga(){ $R exec $1 ping -c 1 -W 1 $2 >/dev/null 2>&1 && echo sim || echo nao; }
# Uma "internet" de mentira, que não sabe o caminho de volta: só responde a quem sai com o endereço do computador.
ip netns add rdfora; ip link add rdf0 type veth peer name rdf1 netns rdfora; ip addr add 10.77.0.1/24 dev rdf0; ip -6 addr add fd77::1/64 dev rdf0 nodad; ip link set rdf0 up
ip -n rdfora addr add 10.77.0.2/24 dev rdf1; ip -n rdfora -6 addr add fd77::2/64 dev rdf1 nodad; ip -n rdfora link set rdf1 up
limpa(){ $R rm -f $($R ps -aq) >/dev/null 2>&1; $R network prune -f >/dev/null 2>&1; ip netns del rdfora; }; trap limpa EXIT
# endereços escolhidos
tem "network create com tudo" "$($R network create --subnet 10.66.0.0/24 --gateway 10.66.0.254 --ip-range 10.66.0.64/28 --aux-address impressora=10.66.0.65 fixa)" "gateway 10.66.0.254"
liga a --network fixa; liga b --network fixa --ip 10.66.0.9 --mac-address 02:11:22:33:44:55; liga c --network name=fixa,ip=10.66.0.77,alias=apelido
quero "sorteado na parte certa" "$($R exec a hostname -i)" 10.66.0.64; liga d --network fixa; quero "pula o reservado" "$($R exec d hostname -i)" 10.66.0.66
quero "IP e MAC fixos" "$($R exec b sh -c 'hostname -i; cat /sys/class/net/eth0/address' | xargs)" "10.66.0.9 02:11:22:33:44:55"
quero "se falam" "$(pinga a b) $(pinga b 10.66.0.77) $(pinga a apelido)" "sim sim sim"
quero "rota pelo gateway escolhido" "$($R exec a ip route | awk '/default/{print $3}')" 10.66.0.254
quero "sai para fora" "$(pinga a 10.77.0.2)" sim
quero "inspect" "$($R inspect -f '{{.NetworkSettings.Networks.fixa.IPAMConfig.IPv4Address}} {{.NetworkSettings.Networks.fixa.MacAddress}}' b)" "10.66.0.9 02:11:22:33:44:55"
tem "repetido é recusado" "$(liga e --network fixa --ip 10.66.0.9)" "já está com o contêiner b"
tem "fora da faixa é recusado" "$(liga f --network fixa --ip 10.67.0.9)" "não serve na rede fixa"
tem "na rede padrão é recusado" "$(liga g --ip 172.30.0.9)" "criada por você"
$R stop -t 0 b >/dev/null; $R run --rm --network fixa alpine true; $R start b >/dev/null; quero "volta com o mesmo" "$($R exec b hostname -i)" 10.66.0.9
$R network create --subnet 10.68.0.0/24 outra >/dev/null; $R network connect --ip 10.68.0.44 outra a; quero "connect --ip" "$($R exec a ip -4 -o addr | awk '!/ lo /{print $4}' | xargs)" "10.66.0.64/24 10.68.0.44/24"
tem "rede repetida" "$($R network create --subnet 10.66.0.0/25 x 2>&1)" "já é usada"
# parede entre redes
liga longe --network outra; IPL=$($R exec longe hostname -i); quero "uma rede não alcança a outra" "$(pinga d $IPL) $(pinga longe 10.66.0.9) $(pinga a $IPL)" "nao nao sim"
# interna
$R network create --internal --ipv6 --subnet 10.69.0.0/24 fechada >/dev/null; liga i1 --network fechada; liga i2 --network fechada
quero "interna: vizinho sim, fora não" "$(pinga i1 i2) $(pinga i1 10.77.0.2) $(pinga i1 fd77::2)" "sim nao nao"
quero "interna sem rota" "$($R exec i1 sh -c 'ip route; ip -6 route' | grep -c default)" 0
$R run -d --name fura --network fechada --cap-add NET_ADMIN alpine sleep 90 >/dev/null; $R exec fura ip route add default via 10.69.0.1; quero "interna: nem criando rota" "$(pinga fura 10.77.0.2) $(pinga longe 10.69.0.2)" "nao nao"
tem "interna não publica" "$($R run --rm --network fechada -p 127.0.0.1:18777:80 alpine true 2>&1)" "é interna"
$R run -d --name duas --network fechada --network fixa alpine sleep 90 >/dev/null; quero "interna mais outra sai pela outra" "$(pinga duas 10.77.0.2) $(pinga duas i1)" "sim sim"
$R network disconnect fixa duas; quero "e deixa de sair" "$(pinga duas 10.77.0.2) $(pinga duas i1)" "nao sim"; $R network connect fixa duas; quero "e volta a sair" "$(pinga duas 10.77.0.2)" sim
# gateway isolado: nem o computador é alcançado, mesmo criando rota
nuas(){ ip -o link | grep -o 'rdbr[0-9a-f]*' | sort -u | while read b; do ip -4 -o addr show $b | grep -q inet || echo $b; done; }; ANTES=$(nuas)
$R network create --internal --ipv6 --subnet 10.72.0.0/24 -o gateway_mode_ipv4=isolated -o gateway_mode_ipv6=isolated selada >/dev/null; liga z1 --network selada; $R run -d --name z2 --network selada --cap-add NET_ADMIN alpine sleep 90 >/dev/null
BR=$(nuas | grep -vxF -e "${ANTES:-nenhuma}")
quero "isolada: sem endereço na bridge" "$(echo $BR | wc -w) $(ip -o addr show $BR | wc -l)" "1 0"
quero "isolada: vizinho sim, computador não" "$(pinga z1 z2) $(pinga z1 10.72.0.1)" "sim nao"
$R exec z2 ip route add default dev eth0; $R exec i2 true; $R exec fura ip route replace 10.77.0.0/24 dev eth0
quero "isolada: nem criando rota" "$(pinga z2 10.77.0.1)" nao
tem "isolada no inspect" "$($R network inspect selada)" '"com.docker.network.bridge.gateway_mode_ipv4": "isolated"'
tem "isolada pede interna" "$($R network create -o gateway_mode_ipv4=isolated x 2>&1)" "--internal"
tem "opção que não vale avisa" "$($R network create -o gateway_mode_ipv4=routed roteada 2>&1)" "ainda não funciona"; $R network rm roteada >/dev/null
# IPv6
$R network create --ipv6 --subnet fd66::/64 seis >/dev/null; liga s1 --network seis; liga s2 --network seis --ip6 fd66::99
quero "IPv6 entre vizinhos" "$(pinga s1 fd66::99) $($R exec s1 ping -6 -c 1 -W 1 s2 >/dev/null 2>&1 && echo sim)" "sim sim"
quero "IPv6 sai para fora" "$(pinga s1 fd77::2) $(pinga s1 10.77.0.2)" "sim sim"
quero "IPv6 no inspect" "$($R inspect -f '{{.NetworkSettings.Networks.seis.GlobalIPv6Address}}/{{.NetworkSettings.Networks.seis.GlobalIPv6PrefixLen}} {{.NetworkSettings.Networks.seis.IPv6Gateway}}' s2)" "fd66::99/64 fd66::1"
$R run -d --name site6 --network seis -p '[::1]:18778:80' alpine nc -lk -p 80 -e printf 'HTTP/1.0 200 OK\r\n\r\nseis\n' >/dev/null; sleep 0.5; quero "porta em IPv6" "$(curl -sgm 3 'http://[::1]:18778')" seis
$R network connect seis d; quero "IPv6 ao vivo" "$(pinga d fd66::99)" sim; quero "IPv6 separado" "$($R network create --ipv6 oito >/dev/null; liga o1 --network oito; pinga o1 fd66::99)" nao
quero "network ls" "$($R network ls --format '{{.Name}} {{.IPv6}} {{.Internal}}' --filter name=fechada)" "fechada true true"
# compose
cat > cx-red/compose.yaml <<'Y'
name: red
services:
  a: {image: alpine, command: "sleep 60", stop_grace_period: 0s, networks: {r: {ipv4_address: 10.70.0.5, ipv6_address: "fd70::5"}}}
  b: {image: alpine, command: "sleep 60", stop_grace_period: 0s, mac_address: "02:00:00:00:00:07", networks: {r: }}
networks:
  r: {internal: true, enable_ipv6: true, ipam: {config: [{subnet: 10.70.0.0/24, gateway: 10.70.0.9}, {subnet: "fd70::/64"}]}}
Y
S=$($R compose -f cx-red/compose.yaml up -d 2>&1); quero "compose sem avisos" "$? $(echo "$S" | grep -c aviso)" "0 0"
quero "compose com IP fixo" "$($R compose -f cx-red/compose.yaml exec -T b sh -c 'ping -c 1 -W 1 10.70.0.5 >/dev/null && ping -c 1 -W 1 fd70::5 >/dev/null && echo sim; cat /sys/class/net/eth0/address' | xargs)" "sim 02:00:00:00:00:07"
quero "compose não recria à toa" "$($R compose -f cx-red/compose.yaml up -d 2>&1 | grep -c 'já está no ar')" 2; $R compose -f cx-red/compose.yaml down >/dev/null 2>&1
# pelo Docker oficial
if [ -x docker-cli/docker ]; then
  D="docker-cli/docker -H unix://cx-red/s"; export DOCKER_CONFIG=$PWD/cx-red/cfg; mkdir -p $DOCKER_CONFIG/cli-plugins; ln -s $PWD/docker-cli/plugins/docker-compose $DOCKER_CONFIG/cli-plugins/; $R serve --socket cx-red/s >/dev/null 2>&1 & W=$!; sleep 1
  $D network create --ipv6 --subnet 10.71.0.0/24 --subnet fd71::/64 --gateway 10.71.0.3 dk >/dev/null; $D run -d --name dk1 --network dk --ip 10.71.0.8 --ip6 fd71::8 --mac-address 02:00:00:00:00:08 alpine sleep 60 >/dev/null
  quero "docker run --ip" "$($D exec dk1 ip -o addr show eth0 | awk '/global/{print $4}' | xargs) $($D exec dk1 cat /sys/class/net/eth0/address)" "10.71.0.8/24 fd71::8/64 02:00:00:00:00:08"
  $D network create --internal dki >/dev/null; $D network connect --ip 10.71.0.9 dk i1; quero "docker network connect" "$(pinga dk1 10.71.0.9) $($D network inspect -f '{{.Internal}} {{.EnableIPv6}}' dki dk | xargs)" "sim true false false true"
  S=$($D compose -f cx-red/compose.yaml up -d 2>&1); quero "docker compose com IP fixo" "$? $($D compose -f cx-red/compose.yaml exec -T b ping -c 1 -W 1 fd70::5 </dev/null | grep -c '1 packets received')" "0 1"; $D compose -f cx-red/compose.yaml down >/dev/null 2>&1; kill $W
fi
limpa; trap - EXIT; quero "sem sobras" "$(ip addr | grep -cE '10[.](66|68|69|70|71|72)[.]|fd66:|fd70:')" 0
rm -rf $C cx-red; echo "FALHAS: $falhas"
