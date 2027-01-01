export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock; cd /var/tmp/ow-dock
t(){ n="$1"; shift; o=$(timeout 60 "$@" 2>&1); c=$?; echo "[$c] $n :: $(echo "$o" | tail -4 | tr '\n' '|' | cut -c1-260)"; }
t selftest $R self-test
t pull $R pull alpine:latest
t run $R run --rm alpine:latest echo ola
t run-codigo $R run --rm alpine:latest sh -c 'exit 7'
t internet $R run --rm alpine:latest wget -qO- -T 8 http://example.com
t memoria $R run --rm -m 64m alpine:latest cat /sys/fs/cgroup/memory.max
t volume $R run --rm -v dados:/d alpine:latest sh -c 'echo x > /d/a; ls /d'
t volume2 $R run --rm -v dados:/d alpine:latest cat /d/a
t pullnginx $R pull nginx:alpine
t web $R run -d --name web -p 18080:80 nginx:alpine
sleep 3; t ps $R ps -a
t porta curl -s -m 8 -o /dev/null -w '%{http_code}' http://127.0.0.1:18080
t logs $R logs web
t exec $R exec web nginx -v
t stop $R stop web
t start $R start web; sleep 2
t porta2 curl -s -m 8 -o /dev/null -w '%{http_code}' http://127.0.0.1:18080
t restart $R restart web
mkdir -p b; printf 'FROM alpine:latest\nRUN echo oi > /oi\nCMD ["cat","/oi"]\n' > b/Dockerfile
t build $R build -t minha:1 b
t runbuild $R run --rm minha:1
t rm $R rm -f web
echo '{"action":"snapshot"}' | $R __desktop-api | cut -c1-500
$R ps -a; $R images; echo FIM TESTE
