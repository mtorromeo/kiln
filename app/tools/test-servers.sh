#!/usr/bin/env bash
# Starts the servers of testdata/servers/ in throwaway containers, runs a
# command with their URLs in the environment, then removes the containers.
#
#   app/tools/test-servers.sh [--keep] [--only NAME,…] [COMMAND…]
#
# The tests of the transports that talk to these servers are ignored and
# named `test::server::…`:
#
#   app/tools/test-servers.sh cargo test -p kiln --target x86_64-unknown-linux-gnu \
#       --no-default-features --features rg35xxsp -- --ignored test::server::
#
# The container runtime is $CONTAINER_RUNTIME, else podman, else docker.
# --keep leaves the servers running and prints the variables to export,
# for running single tests by hand; without a command it only starts them.
# Each host port has a default and a variable to change it, as listed in
# `ports` below. The FTP passive ranges are the same inside and outside the
# container, because the server announces them.
#
# Every server serves testdata/servers/files/ (plus sub/big.bin, 3 MB of
# random bytes made here) read only, and the ones that take writes write to
# an empty folder of their own. The tests read both through $KILN_TEST_DIR:
# files/ and rw/<server>/.
set -euo pipefail

here=$(cd "$(dirname "$0")/../testdata/servers" && pwd)
all=(samba apache rclone rcloneftp nginx vsftpd proftpd openssh)

keep=
only=
while [ $# -gt 0 ]; do
    case "$1" in
    --keep) keep=1 ;;
    --only) only=$2; shift ;;
    --only=*) only=${1#--only=} ;;
    -h | --help) sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    --) shift; break ;;
    *) break ;;
    esac
    shift
done
if [ -n "$only" ]; then
    IFS=, read -r -a servers <<< "$only"
else
    servers=("${all[@]}")
fi

for s in "${servers[@]}"; do
    case " ${all[*]} " in
    *" $s "*) ;;
    *) echo "test-servers: no server $s (${all[*]})" >&2; exit 1 ;;
    esac
done

rt=${CONTAINER_RUNTIME:-$(command -v podman || command -v docker || true)}
[ -n "$rt" ] || { echo "test-servers: no podman or docker" >&2; exit 1; }

smb=${KILN_TEST_SMB_PORT:-39445}
dav=${KILN_TEST_DAV_PORT:-39081}
davs=${KILN_TEST_DAVS_PORT:-39444}
rclone=${KILN_TEST_RCLONE_PORT:-39082}
http=${KILN_TEST_HTTP_PORT:-39080}
https=${KILN_TEST_HTTPS_PORT:-39443}
vsftpd=${KILN_TEST_VSFTPD_PORT:-39021}
vsftpd_pasv=${KILN_TEST_VSFTPD_PASV:-39100-39109}
proftpd=${KILN_TEST_PROFTPD_PORT:-39022}
proftpd_pasv=${KILN_TEST_PROFTPD_PASV:-39110-39119}
rcloneftp=${KILN_TEST_RCLONEFTP_PORT:-39023}
rcloneftp_pasv=${KILN_TEST_RCLONEFTP_PASV:-39120-39129}
sftp=${KILN_TEST_SFTP_PORT:-39222}

dir=$(mktemp -d "${TMPDIR:-/tmp}/kiln-servers.XXXXXX")
started=()

cleanup() {
    local status=$?
    if [ ${#started[@]} -gt 0 ]; then
        "$rt" kill "${started[@]}" > /dev/null 2>&1 || true
        "$rt" rm -f "${started[@]}" > /dev/null 2>&1 || true
    fi
    # The servers write as users of their containers, which the host user
    # may not be allowed to delete.
    "$rt" run --rm -v "$dir:/d:z" docker.io/library/alpine:3.22 rm -rf /d/rw > /dev/null 2>&1 || true
    rm -rf "$dir"
    exit "$status"
}
[ -n "$keep" ] || trap cleanup EXIT

cp -r "$here/files" "$dir/files"
head -c 3000000 /dev/urandom > "$dir/files/sub/big.bin"
for s in "${servers[@]}"; do mkdir -p "$dir/rw/$s"; done
# mktemp makes the folder 0700, and under rootless podman the host user is
# root inside: the servers' own users could not enter it.
chmod -R a+rX "$dir"
chmod a+rwx "$dir"/rw/*

files=(-v "$dir/files:/srv/files:ro,z")
rw() { args+=(-v "$dir/rw/$1:/srv/rw:z"); }
# Publishes the container's port $2 (or range) on the host's $1.
pub() { args+=(-p "127.0.0.1:$1:$2"); }

build() {
    "$rt" build -q -t "kiln-test-$1" \
        --build-context "tls=$here/tls" --build-context "ssh=$here/ssh" \
        -f "$here/$1/Containerfile" "$here/$1" > /dev/null
}

# Starts server $1 with the run options in `args`, then the arguments of
# its command.
start() {
    local name=$1
    shift
    build "$name"
    local id="kiln-test-$name-$$"
    started+=("$id")
    "$rt" run -d --name "$id" "${args[@]}" "kiln-test-$name" "$@" > /dev/null
}

# Waits until the server on host port $1 sends `banner` first, as FTP and
# SSH servers do.
wait_port() {
    local port=$1 banner=$2 name=$3 greeting
    for _ in $(seq 100); do
        greeting=$(timeout 1 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port; head -c 4 <&3" 2> /dev/null || true)
        if grep -q "$banner" <<< "$greeting"; then
            return 0
        fi
        sleep 0.2
    done
    echo "test-servers: $name does not answer on port $port" >&2
    "$rt" logs "kiln-test-$name-$$" >&2 || true
    exit 1
}

# Waits until the server listens on port $1 inside its container. Docker's
# proxy accepts a connection to the host port before anything listens, so a
# server that does not speak first is checked from inside.
wait_listen() {
    local port=$1 name=$2 listening
    for _ in $(seq 100); do
        # grep reads a variable, not a pipe: under pipefail, grep -q can stop
        # netstat early and fail the pipeline.
        listening=$("$rt" exec "kiln-test-$name-$$" netstat -ltn 2> /dev/null || true)
        grep -q ":$port " <<< "$listening" && return 0
        sleep 0.2
    done
    echo "test-servers: $name does not listen on port $port" >&2
    "$rt" logs "kiln-test-$name-$$" >&2 || true
    exit 1
}

wait_http() {
    local url=$1 name=$2
    for _ in $(seq 100); do
        curl -sk -o /dev/null "$url" && return 0
        sleep 0.2
    done
    echo "test-servers: $name does not answer on $url" >&2
    "$rt" logs "kiln-test-$name-$$" >&2 || true
    exit 1
}

vars=("KILN_TEST_DIR=$dir")
for s in "${servers[@]}"; do
    case "$s" in
    samba)
        args=("${files[@]}"); pub "$smb" 445; rw samba
        start samba
        wait_listen 445 samba
        vars+=("KILN_TEST_SMB=smb://127.0.0.1:$smb")
        ;;
    apache)
        args=("${files[@]}"); pub "$dav" 80; pub "$davs" 443; rw apache
        start apache
        wait_http "http://127.0.0.1:$dav/dav/" apache
        vars+=("KILN_TEST_WEBDAV=webdav://127.0.0.1:$dav" "KILN_TEST_WEBDAVS=webdavs://127.0.0.1:$davs")
        ;;
    rclone)
        args=(); pub "$rclone" 80; rw rclone
        start rclone
        wait_http "http://127.0.0.1:$rclone/" rclone
        vars+=("KILN_TEST_RCLONE=webdav://127.0.0.1:$rclone")
        ;;
    rcloneftp)
        args=(); pub "$rcloneftp" 21; pub "$rcloneftp_pasv" "$rcloneftp_pasv"; rw rcloneftp
        start rcloneftp "--passive-port=$rcloneftp_pasv"
        wait_port "$rcloneftp" 220 rcloneftp
        vars+=("KILN_TEST_RCLONEFTP=ftp://127.0.0.1:$rcloneftp")
        ;;
    nginx)
        args=("${files[@]}"); pub "$http" 80; pub "$https" 443
        start nginx
        wait_http "http://127.0.0.1:$http/" nginx
        vars+=("KILN_TEST_HTTP=http://127.0.0.1:$http" "KILN_TEST_HTTPS=https://127.0.0.1:$https")
        ;;
    vsftpd)
        args=("${files[@]}"); pub "$vsftpd" 21; pub "$vsftpd_pasv" "$vsftpd_pasv"; rw vsftpd
        start vsftpd "-opasv_min_port=${vsftpd_pasv%-*}" "-opasv_max_port=${vsftpd_pasv#*-}"
        wait_port "$vsftpd" 220 vsftpd
        vars+=("KILN_TEST_VSFTPD=ftp://127.0.0.1:$vsftpd")
        ;;
    proftpd)
        args=("${files[@]}" -e "PASV_MIN=${proftpd_pasv%-*}" -e "PASV_MAX=${proftpd_pasv#*-}")
        pub "$proftpd" 21; pub "$proftpd_pasv" "$proftpd_pasv"; rw proftpd
        start proftpd
        wait_port "$proftpd" 220 proftpd
        vars+=("KILN_TEST_PROFTPD=ftp://127.0.0.1:$proftpd")
        ;;
    openssh)
        args=("${files[@]}"); pub "$sftp" 22; rw openssh
        start openssh
        wait_port "$sftp" SSH openssh
        vars+=("KILN_TEST_SFTP=sftp://127.0.0.1:$sftp")
        ;;
    esac
done

if [ -n "$keep" ]; then
    printf 'export %q\n' "${vars[@]}"
    echo "# stop with: $rt rm -f ${started[*]}"
    echo "# then remove $dir (its rw/ through a container)"
fi
[ $# -eq 0 ] && exit 0
env "${vars[@]}" "$@"
