echo -1 > /proc/sys/kernel/panic
export RUSTDOCK_KEY_DIR=/var/tmp/ow-dock/cofres RUSTDOCK_HOME=/var/tmp/ow-dock/casa; R=/var/tmp/ow-dock/src/target/debug/rustdock
Q='echo 5 > /proc/sys/vm/swappiness && echo PODE_KERNEL; wc -c < /proc/kcore; ps | wc -l'
$R run -d --name z alpine:latest sleep 60 >/dev/null; echo "-- run"; $R run --rm alpine:latest sh -c "$Q" 2>&1; echo "-- exec"; $R exec z sh -c "$Q; ps" 2>&1
mkdir -p /tmp/ow-host/etc; echo original > /tmp/ow-host/etc/resolv.conf; $R exec z sh -c 'mv /etc /etc2; ln -s /tmp/ow-host/etc /etc'; $R stop -t 1 z >/dev/null; $R start z 2>&1 | head -2; echo "-- arquivo do host: $(head -c 60 /tmp/ow-host/etc/resolv.conf) $(ls /tmp/ow-host/etc | tr '\n' ' ')"; $R rm -f z; rm -rf /tmp/ow-host; cat /proc/sys/kernel/panic
