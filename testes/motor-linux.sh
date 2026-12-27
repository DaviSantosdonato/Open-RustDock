cd /mnt/c/Users/User/OpenWorld/Open-RustDock && tar c --exclude=target --exclude=.git . | tar x -C /var/tmp/ow-dock/src && cd /var/tmp/ow-dock/src
export RUSTFLAGS="-C target-feature=+crt-static"; H=x86_64-unknown-linux-gnu
nice -n 19 taskset -c 0-3 cargo build --locked --release -j 3 --target $H -p rd-cli 2>&1 | grep -E '^error|Finished' -A8
mkdir -p /mnt/c/Users/User/OpenWorld/Open-RustDock/target/motor && cp target/$H/release/rustdock /mnt/c/Users/User/OpenWorld/Open-RustDock/target/motor/rustdock
