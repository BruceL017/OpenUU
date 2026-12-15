"""OpenUU transport comparison on isolated Docker bridges. Run after setup.sh and peers.sh."""

import json
import random
import subprocess as sp
import sys
from datetime import datetime, timezone


def run(container, *args):
    return sp.check_output(["docker", "exec", "ou-hs-" + container, *args], text=True)


def configure(mode):
    for i in (1, 2):
        randomize = mode == "random-both" or (mode == "random-client" and i == 2)
        drop = "iptables -A FORWARD -p udp -j DROP" if mode == "udp-off" else ""
        run(
            f"r{i}",
            "sh",
            "-ec",
            f"""
iptables -P FORWARD DROP
iptables -F FORWARD
iptables -F INPUT
iptables -A INPUT -p udp -j DROP
iptables -A FORWARD -s 10.217.{i}.3 -p udp -d 192.0.0.2{3 - i}
iptables -t nat -F POSTROUTING
iptables -t nat -A POSTROUTING -s 10.217.{i}.3 -p udp -j MASQUERADE {"--random-fully" if randomize else ""}
iptables -t nat -A POSTROUTING -s 10.217.{i}.3 -j MASQUERADE
{drop}
iptables -A FORWARD -s 192.0.0.2{3 - i} -p udp -m conntrack --ctstate ESTABLISHED -j ACCEPT
iptables -A FORWARD -s 10.217.{i}.3 -d 192.0.0.0/24 -j ACCEPT
iptables -A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
""",
        )


def counters():
    return [
        sum(
            int(line.split()[1])
            for line in run(f"r{i}", "iptables", "-nvxL", "FORWARD").splitlines()
            if "ACCEPT" in line and "udp" in line and f"192.0.0.2{3 - i}" in line
        )
        for i in (1, 2)
    ]


ports = iter(random.sample(range(18000, 31000), 3000))


def trial(mode, transport, index):
    configure(mode)
    base = {
        "scenario": mode,
        "transport": transport,
        "trial": index,
        "utc": datetime.now(timezone.utc).isoformat(),
    }
    host = sp.Popen(
        [
            "docker",
            "exec",
            "ou-hs-node1",
            "timeout",
            "35",
            "/peer",
            "host",
            transport,
            str(next(ports)),
        ],
        stdout=sp.PIPE,
        text=True,
    )
    try:
        t = json.loads(host.stdout.readline())
        base["host_setup_ms"] = t["setup_ms"]
        result = run(
            "node2",
            "timeout",
            "20",
            "/peer",
            "client",
            transport,
            t["id"],
            t["fp"],
            t["ticket"],
        )
        base.update(json.loads(result))
        base["peer_bytes"] = counters()
        base["success"] = (
            base["final"] == "direct"
            and base["direct_streak"] >= 3
            and min(base["peer_bytes"]) > 16384
        )
    except (sp.CalledProcessError, ValueError) as e:
        base.update(final="failed", success=False, error=str(e)[:90])
    finally:
        try:
            host.wait(timeout=1)
        except sp.TimeoutExpired:
            run(
                "node1",
                "sh",
                "-c",
                'for p in /proc/[0-9]*; do if [ "$(readlink "$p/exe")" = /peer ]; then kill "${p##*/}"; fi; done',
            )
            host.wait(timeout=5)
    print(json.dumps(base), flush=True)


for n in range(int(sys.argv[1])):
    for mode in sys.argv[2:] or ["stable", "random-client", "random-both", "udp-off"]:
        for transport in ["ts", "iroh"] if n % 2 == 0 else ["iroh", "ts"]:
            trial(mode, transport, n + 1)
