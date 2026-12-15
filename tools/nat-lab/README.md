# OpenUU NAT comparison / 穿透对照实验

## 2026-12-14 · Local Linux arm64 Docker lab

OpenUU core 0.12.0 (experimental worktree), Iroh 1.5.0, tsnet 1.106.5, Headscale 0.29.8. Each pair used two separate, internally routed IPv4 networks on one machine. No live ISP, mobile network, public coordinator or screen capture was involved.

| Scenario / 场景 | Iroh final direct / 最终直连 | tsnet final direct / 最终直连 | Iroh qualified / 达标 | tsnet qualified / 达标 |
| --- | ---: | ---: | ---: | ---: |
| Both ports stable / 两端端口稳定 | 5/5 | 5/5 | 5/5 | 3/5 |
| Client randomized / 控制端随机映射 | 0/4 | 0/4 | 0/4 | 0/4 |
| Both randomized / 两端随机映射 | 0/4 | 0/4 | 0/4 | 0/4 |
| UDP blocked / 两端禁用 UDP | 0/5 | 0/5 | 0/5 | 0/5 |
| All runs / 全部 | 5/18 | 5/18 | 5/18 | 3/18 |

**结论**　两条路径各有 18/18 次收到控制消息回包，其中 5 次最终直连，13 次走中继。排除禁 UDP 的对照组，两者最终直连均为 5/13。两次 tsnet 到第 5 秒后才观测到直连，6 秒窗口内双向流量未达标。这个样本没有显示 tsnet 能打通 Iroh 无法直连的场景。保留 Iroh 作为默认方案，Headscale 适合需要私有组网和设备准入的部署。单机模拟环境的场景占比不能作为公网成功率估计。

**Interpretation** Both delivered control echoes in 18/18 trials, with 13 relayed and 5 ending direct. Excluding the negative UDP control, both ended direct in 5/13. No additional direct coverage was observed from tsnet. Keep Iroh as the default and consider Headscale for managed networks. This small, deliberately weighted lab mix cannot estimate Internet-wide success rates.

## Measurement

- The host and client run in separate processes behind independent NAT routers. Stable routers use Linux MASQUERADE and conntrack return filtering. Randomized routers add UDP `--random-fully` per mapping. The negative control drops forwarded UDP. Only the simulated WAN contains Headscale with embedded DERP/STUN, a local Iroh development relay and two STUN responders. The development relay uses HTTP. Do not compare these timings as production relay latency.
- Each trial uses one transport only. The app's normal OpenUU handshake and control channel exchange a 1 KiB text echo roughly every 120 ms for six seconds from dial start. Node setup is recorded separately. The probe passes the host ticket or endpoint and certificate pin between processes. It does not time device-code lookup. Fresh processes reuse node state within each batch.
- `final` is the last selected Iroh path or the tsnet peer's active address without a peer relay. `success` additionally requires at least three consecutive direct samples and over 16 KiB of accepted UDP in **each** direction between router WAN IPs, excluding relay and STUN. Both late tsnet sessions ended direct but missed that threshold. One first echoed at 5,267 ms. The other echoed at 14 ms and first reported direct at 5,094 ms. Neither is counted as a relay failure.
- [Three original rounds](results/rounds.jsonl) alternated transport order and scored 3/12 qualified for each. [Fresh enrollment recheck](results/recheck.jsonl) repeated only stable and UDP-off using a fresh network. [Final full round](results/final-round.jsonl) followed the cold-start changes and a smart-dial check on another fresh network. Totals include all three batches with different startup conditions. The additional smart checks use the Swift-facing FFI with a synthetic pinned ticket, no LAN candidates or working Iroh host, and verify delivery of a synthetic mouse event. These checks are excluded from the table.

## Reproduce / 复现

From the repository root on Apple Silicon with Docker Desktop, Python 3.9+, curl and shasum. Use a Docker engine with no existing `ou-hs-*` resources. The setup needs Docker network administration inside the test routers. It binds no host ports. The lab CA expires after three days and the server certificate after two.

```sh
tools/nat-lab/build.sh
tools/nat-lab/setup.sh
tools/nat-lab/peers.sh
python3 tools/nat-lab/smart.py
python3 tools/nat-lab/run.py 3 >target/hs-lab/new.jsonl
python3 tools/nat-lab/summary.py target/hs-lab/new.jsonl
python3 tools/nat-lab/smart.py  # UDP remains blocked after the last trial
tools/nat-lab/stop.sh
```

To audit the recorded data, run `python3 tools/nat-lab/summary.py tools/nat-lab/results/*.jsonl`. For actual deployments see [managed enrollment](../../deploy/headscale/README.md).
