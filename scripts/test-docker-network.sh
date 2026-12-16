#!/bin/sh
set -eu

image=${1:?usage: sh scripts/test-docker-network.sh IMAGE [PLATFORM]}
platform=${2:-linux/amd64}
port=${WAKEZILLA_DOCKER_TEST_PORT:-38300}
network_id=
fixture_id=
client_id=
proxy_id=

cleanup() {
    result=$?
    if [ -n "$proxy_id" ]; then
        if [ "$result" -ne 0 ]; then
            docker logs "$proxy_id" >&2 || true
        fi
        docker rm -f "$proxy_id" >/dev/null || true
    fi
    if [ -n "$fixture_id" ]; then
        docker rm -f "$fixture_id" >/dev/null || true
    fi
    if [ -n "$client_id" ]; then
        docker rm -f "$client_id" >/dev/null || true
    fi
    if [ -n "$network_id" ]; then
        docker network rm "$network_id" >/dev/null || true
    fi
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

subnet="198.19.$(($$ % 256)).0/28"
network_id=$(docker network create --internal --subnet "$subnet" "wakezilla-docker-test-$$")
fixture_id=$(docker run -d --network "$network_id" busybox:1.37 sleep 300)
client_id=$(docker run -d --network "$network_id" busybox:1.37 sleep 300)
gateway=$(docker network inspect --format '{{(index .IPAM.Config 0).Gateway}}' "$network_id")
fixture_ip=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$fixture_id")
fixture_mac=$(docker inspect --format '{{range .NetworkSettings.Networks}}{{.MacAddress}}{{end}}' "$fixture_id")
url="http://$gateway:$port"

fetch() {
    docker exec "$client_id" wget -q -T "${2:-30}" -O - "$url$1"
}

test_scan() {
    description=$1
    shift
    proxy_id=$(docker run -d --platform "$platform" --network host "$@" "$image" \
        --no-update-check proxy-server --port "$port")

    attempts=0
    until dashboard=$(fetch / 2 2>/dev/null); do
        attempts=$((attempts + 1))
        if [ "$attempts" -ge 30 ]; then
            printf 'Wakezilla dashboard did not start\n' >&2
            return 1
        fi
        sleep 1
    done
    printf '%s\n' "$dashboard" | grep -qi '<title>.*wakezilla'

    # Select only the isolated bridge so this test never scans a physical LAN.
    interfaces=$(fetch /api/interfaces)
    interface=$(printf '%s\n' "$interfaces" | jq -er --arg ip "$gateway" '.[] | select(.ip == $ip) | .name')
    devices=$(fetch "/api/scan?interface=$interface")
    printf '%s\n' "$devices" | jq -e --arg ip "$fixture_ip" --arg mac "$fixture_mac" \
        'any(.[]; .ip == $ip and (.mac | ascii_upcase) == ($mac | ascii_upcase))' >/dev/null
    printf '%s dashboard and discovery passed (%s)\n' "$platform" "$description"

    docker rm -f "$proxy_id" >/dev/null
    proxy_id=
}

# Test the fallback before any other scan can populate the host's neighbor table.
test_scan 'without NET_RAW' --cap-drop NET_RAW
test_scan 'default capabilities'
