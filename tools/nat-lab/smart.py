"""Run the smart-dial test on the lab's current network, including UDP-blocked NAT."""

import subprocess as sp

with sp.Popen(
    ["docker", "exec", "ou-hs-node1", "timeout", "35", "/peer", "smart-host"],
    stdout=sp.PIPE,
    text=True,
) as host:
    ticket = host.stdout.readline().strip()
    if not ticket.startswith("openuu://"):
        raise RuntimeError("host did not produce a ticket")
    sp.run(
        [
            "docker",
            "exec",
            "ou-hs-node2",
            "timeout",
            "30",
            "/peer",
            "smart-client",
            ticket,
        ],
        check=True,
    )
    if host.wait(timeout=5) != 0:
        raise RuntimeError("host did not receive control event")
print("Smart dial and control event passed")
