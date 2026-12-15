#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
lab="$PWD/target/hs-lab"
for i in 1 2; do
 docker run -d --name ou-hs-node$i --network container:ou-hs-p$i -e OPENUU_TSNET_DIR=/state/network -e OPENUU_HEADSCALE_URL=https://hs.openuu.test -e OPENUU_HEADSCALE_CA_FILE=/lab.crt -e SSL_CERT_FILE=/lab.crt -v "$lab/hs.crt:/lab.crt:ro" python:3.12-slim-bookworm sleep infinity
 docker cp "$lab/peer" ou-hs-node$i:/peer
 docker exec ou-hs-node$i sh -ec 'mkdir -m 700 /state; echo "192.0.0.10 hs.openuu.test
192.0.0.12 stun.chat.bilibili.com stun.cloudflare.com
192.0.0.13 stun.relay.metered.ca stun.douyucdn.cn stun.sipgate.net openuu-relay.1kb.ren" >>/etc/hosts; /peer id'
done
for i in 1 2; do docker exec ou-hs-node$i /peer id; done | docker exec -i ou-hs-ctrl sh -c 'cat > /state/allowed'
