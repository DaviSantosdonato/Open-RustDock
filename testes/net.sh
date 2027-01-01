export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock
for u in http://example.com http://1.1.1.1; do timeout 20 $R run --rm alpine:latest wget -qO- -T 8 $u | head -c 60; echo " <- $u"; done
$R network create loja; $R run --rm --network loja alpine:latest sh -c 'ip -4 addr | grep inet; wget -qO- -T 8 http://example.com | head -c 20'; echo
$R run -d --name w1 --network loja nginx:alpine >/dev/null; $R run --rm --network loja alpine:latest wget -qO- -T 4 http://w1 | head -c 40; echo " <- outro conteiner pelo nome"; $R rm -f w1; $R network rm loja; echo FIM
