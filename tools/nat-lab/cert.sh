#!/bin/sh
set -eu
cd /state
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=hs.openuu.test -keyout hs.key -out hs.csr
echo 'subjectAltName=DNS:hs.openuu.test,IP:192.0.0.10
basicConstraints=CA:FALSE
extendedKeyUsage=serverAuth' > leaf.ext
openssl x509 -req -in hs.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out hs.crt -days 2 -extfile leaf.ext
