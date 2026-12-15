#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
lab="$PWD/target/hs-lab"
router=openuu-nat-router:local
for n in 0 1 2; do
 subnet="10.217.$n.0/24"
 if [ "$n" = 0 ]; then subnet="192.0.0.0/24"; fi
 docker network create --internal --subnet="$subnet" "ou-hs-$n"
done
for i in 1 2; do
 docker run -d --name ou-hs-r$i --cap-add NET_ADMIN --sysctl net.ipv4.ip_forward=1 --network ou-hs-0 --ip 192.0.0.2$i "$router" sleep infinity
 docker network connect --ip 10.217.$i.2 ou-hs-$i ou-hs-r$i
 docker run -d --name ou-hs-p$i --cap-add NET_ADMIN --network ou-hs-$i --ip 10.217.$i.3 "$router" sleep infinity
 docker exec ou-hs-p$i ip route replace default via 10.217.$i.2
 docker exec ou-hs-r$i sh -ec "iptables -P FORWARD DROP
 iptables -A FORWARD -s 10.217.$i.3 -d 192.0.0.0/24 -j ACCEPT
 iptables -A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
 iptables -t nat -A POSTROUTING -s 10.217.$i.3 -j MASQUERADE"
done
docker run -d --name ou-hs-ctrl --network ou-hs-0 --ip 192.0.0.10 -v "$lab/headscale:/usr/local/bin/headscale:ro" -v "$lab/enroll:/usr/local/bin/enroll:ro" -v "$PWD/tools/nat-lab/config.yaml:/etc/headscale/config.yaml:ro" python:3.12-slim-bookworm sleep infinity
docker exec ou-hs-ctrl sh -ec 'mkdir -m 700 /state; cd /state; openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3 -subj /CN=OpenUU-Lab-CA -keyout ca.key -out ca.crt'
docker exec -i ou-hs-ctrl sh < tools/nat-lab/cert.sh
docker exec ou-hs-ctrl headscale configtest
docker cp ou-hs-ctrl:/state/ca.crt "$lab/hs.crt"
docker exec -d ou-hs-ctrl sh -c 'headscale serve >/state/hs.log 2>&1'
sleep 1
docker exec ou-hs-ctrl headscale users create lab -o json
docker exec -d -e HEADSCALE_CONFIG=/etc/headscale/config.yaml -e HEADSCALE_USER_ID=1 -e ALLOWLIST=/state/allowed -e TLS_CERT=/state/hs.crt -e TLS_KEY=/state/hs.key ou-hs-ctrl sh -c 'enroll >/state/enroll.log 2>&1'
docker run -d --name ou-hs-iroh --network ou-hs-0 --ip 192.0.0.11 n0computer/iroh-relay@sha256:50a2f5697d8f69537037503c81b989be17eeb694dbb2d3fdfd5418c9a71c8ec6 --dev
for n in 12 13; do
 docker run -d --name ou-hs-stun$n --network ou-hs-0 --ip 192.0.0.$n -v "$PWD/tools/nat-lab/stun.py:/stun.py:ro" python:3.12-slim-bookworm python /stun.py
done
