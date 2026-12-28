#!/bin/sh
# run.sh [NETEM...]: transfers data between this library and libutp, and libtorrent, both ways,
# each in its own container, and checks every byte. NETEM is applied to both sides, the default
# is a round trip of 50 ms and a loss of 1 %: run.sh delay 25ms loss 1%
# Needs Docker and the musl target. TCP beside libtorrent is there to compare the CPU time.
set -e
here=$(cd "$(dirname "$0")" && pwd)
[ $# -gt 0 ] || set -- delay 25ms loss 1%
size=${SIZE:-16777216}
image=tsr-utp-interop
work=$(mktemp -d)
target=x86_64-unknown-linux-musl

on() {
	name=$1
	shift
	docker exec -w /work "$image-$name" "$@"
}
finish() {
	docker rm -f "$image-near" "$image-far" >/dev/null 2>&1 || true
	docker network rm "$image" >/dev/null 2>&1 || true
	rm -r "$work"
}
trap finish EXIT

(cd "$here/.." && cargo build --release --example interop --target $target)
targets=${CARGO_TARGET_DIR:-$here/../../../target}
cp "$targets/$target/release/examples/interop" "$here/peer.py" "$work"
docker build -q -t $image "$here"
head -c "$size" /dev/urandom >"$work/data"

docker network create $image >/dev/null
for name in near far; do
	docker run -d --rm --init --name "$image-$name" --network $image --cap-add NET_ADMIN \
		-v "$work:/work" $image sleep infinity >/dev/null
	on $name tc qdisc add dev eth0 root netem limit 100000 "$@"
done
far=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' $image-far)
on far python3 peer.py make data torrent 0
hash=$(sha1sum <"$work/data" | cut -d' ' -f1)

echo "libutp sends"
on far server send data 7001 &
sleep 1
on near ./interop read utp "$far:7001" | tee "$work/read"
grep -q "$hash" "$work/read"

echo "libutp receives"
on far server receive /tmp/received 7002 &
sleep 1
on near ./interop write utp "$far:7002" data
wait
[ "$(on far sha1sum /tmp/received | cut -d' ' -f1)" = "$hash" ]

port=7003
for kind in utp tcp; do
	echo "libtorrent seeds over $kind"
	on far timeout 600 python3 peer.py seed . torrent $port >/dev/null 2>&1 &
	sleep 3
	on near ./interop get $kind "$far:$port" torrent
	echo "libtorrent leeches over $kind"
	port=$((port + 1))
	on far mkdir "/tmp/$kind"
	on far timeout 600 python3 peer.py leech "/tmp/$kind" torrent $port 2>/dev/null &
	leech=$!
	sleep 3
	# It ends when the peer has everything and leaves, or falls silent.
	on near ./interop put $kind "$far:$port" torrent data &
	wait $leech
	on far cmp "/tmp/$kind/data" data
	on near pkill interop || true
	port=$((port + 1))
done
echo "all data is right"
