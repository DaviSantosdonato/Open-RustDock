export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock
Q='grep CapEff /proc/self/status; mount -t tmpfs x /mnt 2>&1 && echo PODE_MONTAR; mknod /tmp/d b 8 0 2>&1 && echo PODE_DISCO; echo 1 > /proc/sys/kernel/panic && echo PODE_KERNEL; echo b > /proc/sysrq-trigger_x; ls /proc/kcore; ip link set lo down 2>&1 | head -1'
echo "-- run"; $R run --rm alpine:latest sh -c "$Q" 2>&1; $R run -d --name z alpine:latest sleep 60 >/dev/null; echo "-- exec"; $R exec z sh -c "$Q" 2>&1; $R rm -f z
printf 'FROM alpine:latest\nRUN grep CapEff /proc/self/status && apk add --no-cache curl >/dev/null && curl -sI http://example.com | head -1\n' > /var/tmp/ow-dock/b/Dockerfile; $R build --no-cache -t t:3 /var/tmp/ow-dock/b | sed -n 3,5p
$R run --rm -u nobody alpine:latest id -u; $R run --rm alpine:latest ping -c1 -W3 1.1.1.1 | tail -2 | head -1
