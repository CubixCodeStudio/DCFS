#!/usr/bin/env bash
# Take the server away in the middle of a copy and put it back. The copy has to
# finish with the right bytes: an application writing to a mount cannot retry
# for itself, so a moment without the server must look like a slow write.
#
# Linux only: needs /dev/fuse and fuse3. Starts its own server, so set
# DATABASE_URL to a THROWAWAY database.
#
#   DATABASE_URL=postgresql://... scripts/fuse-outage.sh
set -uo pipefail

if [[ ! -e /dev/fuse ]]; then
    echo "SKIP: /dev/fuse is missing; this needs Linux with fuse3." >&2
    exit 0
fi
export MASTER_KEY=$(openssl rand -hex 32) API_TOKEN=$(openssl rand -hex 32)
export SERVER_ADDR=127.0.0.1:8080 RUST_LOG=warn OBJECT_STORE_PATH=$(mktemp -d) GC_RETENTION_SECS=3600
export DATABASE_AUTO_MIGRATE=true
# PROFILE=release for a realistic copy speed; debug works but takes longer.
PROFILE="${PROFILE:-release}"
[ "$PROFILE" = release ] && flag=--release || flag=
cargo build -q $flag --bin dcfs-server --bin dcfs-fuse || exit 1
bin="${CARGO_TARGET_DIR:-target}/$PROFILE"
mnt=$(mktemp -d); work=$(mktemp -d)

# The test restarts the server, so cleaning up by one recorded pid is not
# enough: leaving one behind holds the port against whatever runs next.
cleanup() {
    fusermount3 -u "$mnt" 2>/dev/null || true
    pkill -f "$bin/dcfs-server" 2>/dev/null || true
    rm -rf "$mnt" "$work" "$OBJECT_STORE_PATH"
}
trap cleanup EXIT

start_server() { "$bin/dcfs-server" >> /tmp/server.log 2>&1 & echo $!; }
pid=$(start_server)
for _ in $(seq 1 60); do curl -sf http://$SERVER_ADDR/health >/dev/null && break; sleep 1; done

RUST_LOG=dcfs_fuse=warn DCFS_TOKEN=$API_TOKEN "$bin/dcfs-fuse" "$mnt" \
    --server http://$SERVER_ADDR > /tmp/fuse.log 2>&1 &
for _ in $(seq 1 30); do mountpoint -q "$mnt" && break; sleep 1; done
mountpoint -q "$mnt" || { echo "not mounted"; cat /tmp/fuse.log; exit 1; }
echo "mounted"

head -c 31457280 /dev/urandom > "$work/src.bin"   # 30 MB
want=$(sha256sum < "$work/src.bin" | cut -d' ' -f1)

# Kill the server a moment into the copy, bring it back shortly after.
( sleep 1.2; echo "  (server down)"; kill "$pid"; sleep 2.5; start_server >/dev/null; echo "  (server back)" ) &
disruptor=$!

cp "$work/src.bin" "$mnt/through-outage.bin" 2>/tmp/cp.err
rc=$?
wait "$disruptor" 2>/dev/null

got=$(sha256sum < "$mnt/through-outage.bin" 2>/dev/null | cut -d' ' -f1)
size=$(stat -c %s "$mnt/through-outage.bin" 2>/dev/null)
echo "retries logged by the client: $(grep -c 'retrying' /tmp/fuse.log)"

if [ "$rc" != 0 ] || [ "$got" != "$want" ]; then
    echo "FAIL  cp_exit=$rc size=$size err=$(cat /tmp/cp.err)" >&2
    echo "      want ${want:0:16} got ${got:0:16}" >&2
    exit 1
fi
echo "PASS  30 MB copy survived the server restarting mid-copy (size $size)"

# Read-only with a long --attr-ttl: once read, a file has to stay readable with
# no server at all. The short default is mounted beside it to show that the
# option is what makes the difference.
if "$bin/dcfs-fuse" "$mnt" --attr-ttl 60 >/dev/null 2>&1; then
    echo "FAIL  a long --attr-ttl was accepted on a writable mount" >&2; exit 1
fi
fusermount3 -u "$mnt"
mkdir "$work/long" "$work/short"
for name in long short; do
    [ $name = long ] && ttl=3600 || ttl=1
    DCFS_TOKEN=$API_TOKEN "$bin/dcfs-fuse" "$work/$name" --server http://$SERVER_ADDR \
        --read-only --attr-ttl $ttl --cache-dir "$work/cache-$name" > /tmp/fuse-$name.log 2>&1 &
    for _ in $(seq 1 30); do mountpoint -q "$work/$name" && break; sleep 1; done
    sha256sum < "$work/$name/through-outage.bin" > /dev/null
done
pkill -f "$bin/dcfs-server"; sleep 2
got=$(timeout 5 sha256sum "$work/long/through-outage.bin" 2>/dev/null | cut -d' ' -f1)
timeout 3 stat "$work/short/through-outage.bin" >/dev/null 2>&1 && short=answered || short=waited
fusermount3 -uz "$work/long"; fusermount3 -uz "$work/short"
if [ "$got" = "$want" ] && [ "$short" = waited ]; then
    echo "PASS  a file already read stays readable without the server (--attr-ttl 3600)"
    exit 0
fi
echo "FAIL  without the server: long gave ${got:0:16}, short $short" >&2
exit 1
