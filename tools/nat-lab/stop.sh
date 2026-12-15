#!/usr/bin/env bash
set -euo pipefail
# Remove only this isolated lab, including its disposable node identities.
for c in node1 node2 stun12 stun13 ctrl iroh p1 p2 r1 r2; do
 if docker inspect "ou-hs-$c" >/dev/null 2>&1; then
  docker stop --time 1 "ou-hs-$c" >/dev/null
  docker container rm "ou-hs-$c"
 fi
done
for n in 0 1 2; do docker network rm "ou-hs-$n"; done
