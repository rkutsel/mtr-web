# mtrapp for VXLAN/EVPN data-center fabrics: research report

Researched in December 2026 from public documentation, standards and papers, plus a reading of the mtrapp and trippy-core 0.13.0 sources. Nothing was tested on real fabric hardware. Section 8 describes how far the claims were checked.

## 1. Bottom line

- mtrapp already works for one job in a VXLAN/EVPN fabric. It measures reachability, loss and latency between hosts or VMs over the overlay. VXLAN is invisible to an IP probe, so these numbers are real.
- It does not yet serve the fabric well. It cannot enumerate ECMP paths, probe inside a VRF, test MTU, or alert at data-center RTT scales.
- Spine and underlay hops are visible only from an agent in the underlay or default VRF (a host, hypervisor or switch). A tenant VM sees overlay hops at best.
- The smallest set that makes it useful is five items. They are per-target probe options, a data-center detector preset, per-VRF agent deployment, a multi-flow ECMP sweep, and a containerlab/FRR lab to validate all of it.
- Mesh targets, rollups and hop annotation come next. MTU testing, black-hole analytics, vendor OAM adapters and control-plane correlation are optional and should wait for demand.
- Nothing here has been tested on a live fabric, and mtrapp's ECMP behaviour is untested against real load-balanced paths.

## 2. What VXLAN/EVPN changes for traceroute and MTR

| Fact | Consequence for mtrapp | Source |
|---|---|---|
| RFC 7348 does not say how TTL or hop limit is set, copied or decremented across encap and decap. Behavior is left to the implementation. | Tenant traceroute may or may not show underlay hops. Do not assume either. | [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348) |
| The NVO3 encapsulations in a 2016 draft were either pipe model or silent on outer TTL. The draft is expired and has no IETF standing. It shows the 2016 state, not current behavior. | By default and on common implementations, tenant traceroute does not show spines. | [draft-nordmark-nvo3-transcending-traceroute](https://datatracker.ietf.org/doc/draft-nordmark-nvo3-transcending-traceroute/), [IETF 92 slides](https://www.ietf.org/proceedings/92/slides/slides-92-nvo3-5.pdf) |
| RFC 7348 only recommends that the VTEP hash inner-packet fields into the outer UDP source port, preferably in 49152-65535. The example is the inner Ethernet headers, not the inner IP 5-tuple. Implementations differ. | A fixed inner flow normally stays on one underlay path while the fabric is stable. The RFC does not guarantee it. Varying the inner source port moves the underlay path only as far as the VTEP hash includes it. | [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348) |
| In symmetric IRB, both ingress and egress PEs decrement TTL. In asymmetric IRB, only the ingress PE does. | The same destination sits at different hop counts depending on IRB mode. The RFC does not say "two leaf hops". That is an inference from the double decrement. | [RFC 9135](https://www.rfc-editor.org/rfc/rfc9135) |
| With an anycast gateway, every leaf carries the same gateway IP and MAC for a subnet. Arista warns that pings from a VTEP to a remote workload can fail. Its workaround is a per-VRF `ip address virtual source-nat` loopback. | Hop 1 likely shows the same address from every rack. This follows from the design but is not tested. Whether the traceroute reply uses the anycast IP is unverified. Whether mtrapp dedupes hop 1 is also unverified. | [Arista EVPN Deployment Guide](https://www.arista.com/assets/data/pdf/Whitepapers/EVPN_Deployment_Guide.pdf) |
| Routers limit ICMP error generation. RFC 4443 says an IPv6 node MUST limit the rate. RFC 1812 says routers SHOULD limit it. One operator capped switches at 100 ICMP messages per second. Cumulus documents a 1000 per second default in its extended traceroute section. | Loss at one intermediate hop is often an artifact. The usual check is whether loss persists at later hops. That step is an inference. No cited source states it. Do not hard-code one universal rate. | [RFC 4443](https://www.rfc-editor.org/rfc/rfc4443), [RFC 1812](https://www.rfc-editor.org/rfc/rfc1812), [007, NSDI'18](https://www.usenix.org/system/files/conference/nsdi18/nsdi18-arzani.pdf), [Cumulus 5.17](https://docs.nvidia.com/networking-ethernet-software/cumulus-linux-517/Monitoring-and-Troubleshooting/Network-Troubleshooting/) |
| The ICMP time-exceeded source address is an address of the interface that sends the reply. It is not guaranteed to be the ingress interface. RFC 5837 adds interface identification. Cumulus 5.17 supports incoming-interface info only, disabled by default. | Hop addresses may not match an inventory of interface IPs. Inventory must list every address on a device. | [RFC 1812](https://www.rfc-editor.org/rfc/rfc1812), [RFC 5837](https://www.rfc-editor.org/rfc/rfc5837), [Cumulus 5.17](https://docs.nvidia.com/networking-ethernet-software/cumulus-linux-517/Monitoring-and-Troubleshooting/Network-Troubleshooting/) |
| One fixed 5-tuple covers one of N equal-cost paths. Prior art that finds faults uses many tuples. 007 holds the tuple fixed only to replay one observed flow. | A fixed flow per target misses faults on the other members. | [007](https://www.usenix.org/system/files/conference/nsdi18/nsdi18-arzani.pdf), [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348) |
| Standard overlay OAM is thin. BFD for VXLAN (RFC 8971, Informational) only checks VTEP-to-VTEP liveness and defines no path discovery. RFC 9772 covers Geneve only. IOAM-over-VXLAN exists only as expired drafts. | There is no standard "VXLAN traceroute" for mtrapp to speak. | [RFC 8971](https://www.rfc-editor.org/rfc/rfc8971.html), [RFC 9772](https://www.rfc-editor.org/rfc/rfc9772.html), [IOAM VXLAN-GPE draft](https://datatracker.ietf.org/doc/html/draft-brockners-ippm-ioam-vxlan-gpe-05) |
| Vendors ship their own on-box tools. Cisco has NGOAM (`ping nve`, `pathtrace nve`) and Juniper has `traceroute overlay`. Both are CLI features. Juniper requires Juniper VTEPs at both ends. | Real underlay visibility exists, but only per vendor. | [Cisco VXLAN guide 10.5(x)](https://www.cisco.com/c/en/us/td/docs/dcn/nx-os/nexus9000/105x/configuration/vxlan/cisco-nexus-9000-series-nx-os-vxlan-configuration-guide-release-105x/vxlan-path-validation-and-verification.html), [Juniper overlay traceroute](https://networkingdocs.hpe.com/documentation/us/en/software/junos/evpn-vxlan/ovsdb-vxlan/topics/ref/command/traceroute-overlay.html) |

## 3. What already works today

| Capability | Why it works | Caveats |
|---|---|---|
| Host-to-host reachability, loss and RTT over the overlay | An IP probe sees an ordinary routed path. The agent model, scheduler, run summaries and detector need no change. | Per-hop view is overlay-only. IRB shifts hop counts by one. Anycast hops repeat the same IP on every leaf. |
| Stable flow per target | `probe.rs` derives a flow id from `sha256(target_id)` and maps it to a UDP source port in 49152-65535 with `FixedBoth(src, dst)`. Each target keeps one 5-tuple. | One flow is one of N paths. A faulty member the flow does not hash onto stays invisible. Classic+FixedBoth and TCP+FixedBoth call `unimplemented!()` in trippy-core and panic. They must stay unreachable. Checked on 2026-12-16: `port_direction` in `probe.rs` uses `FixedDest` for TCP and Classic UDP and `FixedBoth` only for Paris or Dublin UDP, so the agent never builds them today. |
| ECMP-tolerant path identity | Paths keep per-TTL address sets and equivalence works by intersection. Normal ECMP does not raise route-change events. | A lost or added member goes unnoticed while the sets intersect. If the single flow moves to a disjoint next hop, mtrapp reports a route change even though the ECMP group is intact. This is my inference from the code, not a tested result. |
| Private fabric addresses | Works once `allow_private` is on at both server (`MTR_ALLOW_PRIVATE_TARGETS`) and agent (`MTR_AGENT_ALLOW_PRIVATE_TARGETS`). All-private paths give an empty AS path and no false AS-path events. | Both switches are all-or-nothing. 198.18.0.0/15 is never allowed. Single-label hostnames such as `leaf01` are rejected, so use IPs or FQDNs. Every change is `IP_PATH`, so there is no AS-level triage. Scheduled runs get no reverse DNS. |
| IPv4 and IPv6, ICMP/UDP/TCP | Targets carry protocol, port and address family. | trippy-core has no IPv6 flow-label control. Only L4 ports can vary the hash. |
| Delay and loss change detection | EWMA, hysteresis and reachability events work. RTT travels as `f32` ms and the UI shows two decimals below 1 ms. | Thresholds are tuned for WANs (ratio 1.5 and +20 ms). Only `confirm_runs` is overridable. A 20 ms floor makes the detector blind to regressions inside a fabric with 0.1 to 1 ms baselines. RTT comes from userspace `SystemTime`. Accuracy below about 10 microseconds is unverified. |
| Dial-out agents | mTLS gRPC with enrollment tokens works behind NAT and across tenant boundaries. | The agent uses the host's default routing context. It cannot enter a VRF natively. |

What the agent cannot do, in short:

- It cannot test MTU. trippy-core always sets DF on raw IPv4 probes and caps `packet_size` at 1024 bytes. A VXLAN overhead of about 50 bytes cannot be checked at 1500 or 9000 bytes. This holds for ICMP and privileged UDP. TCP and unprivileged UDP leave DF to the OS.
- It cannot bind a device or VRF. The trippy-core `interface` option only looks up a source IP.
- It cannot send VXLAN-encapsulated probes. trippy-core has no VXLAN code.
- It sets none of `tos`, `packet_size`, `first_ttl`, `source_addr` or `interface`, although the trippy-core builder supports them. Only `max_ttl` is wired.
- It has no mesh targets and no label-based selection. Labels are stored and editable but never used for assignment or filtering. The fleet map is geographic.
- It runs at most 500 targets per agent, at a 10 s minimum interval, with 8 concurrent traces by default.

## 4. Recommended features

Effort scale is S, M, L, XL. All proto changes below are optional fields appended to existing messages, so old agents and servers keep working.

### Tier 1. High value, buildable now

**1.1 Per-target probe options (DSCP/TOS, packet size, first TTL, source address, interface)**

- **Problem.** The agent hard-codes most builder settings. Fabrics classify traffic by DSCP. Multi-homed hosts need a chosen source. A leaf-to-leaf probe from a host wants `first_ttl` to skip local hops.
- **What it does.** Adds optional `tos`, `packet_size`, `first_ttl`, `source_addr`, `interface` and an ICMP-extension toggle per target and ad-hoc run. Enables per-QoS-class probing.
- **Where agents run.** Any agent. `source_addr` matters most for multi-homed hosts and VTEP loopback sources.
- **Changes.**
  - proto: new optional fields on `Target` and `AdhocRequest`.
  - agent: pass them to the trippy-core builder in `probe.rs`, persist in the target spec.
  - core: validate in `safety.rs` (size 28 to 1024, `first_ttl` not above `max_ttl`, source must be local).
  - server: migration with nullable columns, API and gRPC mapping.
  - web: Advanced section in `TargetForm.tsx`.
  - docs: state the 1024-byte cap, that DF is always set, and that `interface` does not bind the socket.
- **trippy-core.** Supported. This is plumbing only. Limits are the 1024-byte cap and always-on DF. RFC 5837 data arrives only as raw `UnknownExtension` bytes. MPLS extensions decode.
- **Effort.** M.
- **Risk.** Low. A wrong `source_addr` makes probes unroutable, so validate it. A DSCP probe can hit different queues than production data.
- **Evidence.** [Confirmed claims](https://www.rfc-editor.org/rfc/rfc1812) on source address behavior and trippy-core limits (linux-agent-1, -2, -3, visibility-7).

**1.2 Detector DC preset and ICMP rate-limit awareness**

- **Problem.** WAN thresholds never fire inside a fabric. Separately, rate-limited ICMP replies produce false per-hop loss.
- **What it does.** Adds a per-agent or per-target detector profile (WAN default, DC preset such as ratio 2.0 and +0.3 ms, or custom). Flags intermediate-hop loss that does not persist at later hops as "suspected ICMP rate limit" and leaves it out of degradation scoring.
- **Where agents run.** All vantage points. The effect is strongest when probing switch interfaces from underlay or switch agents.
- **Changes.**
  - proto: optional detector fields in `AgentSettings`.
  - agent: `scheduler.rs` builds `DetectorConfig` from settings.
  - core: profile enum and the loss-persistence rule in `detect.rs`, with unit tests.
  - server: store and push settings, expose the flag in hop stats.
  - web: settings form and a hop-table flag.
  - docs: explain the preset. Do not state a universal ICMP rate.
- **trippy-core.** Not applicable.
- **Effort.** M.
- **Risk.** The persistence rule can mask a real intermediate black hole that also drops transit traffic. DC thresholds need lab data. Keep WAN as the default to avoid regressions.
- **Evidence.** [RFC 4443](https://www.rfc-editor.org/rfc/rfc4443), [RFC 1812](https://www.rfc-editor.org/rfc/rfc1812), [007](https://www.usenix.org/system/files/conference/nsdi18/nsdi18-arzani.pdf). The 100 per second figure is one operator's setting.

**1.3 VRF and netns placement for the agent (staged)**

- **Problem.** Tenant traffic lives in VRFs. Unbound TCP and UDP sockets are scoped to the default VRF, and trippy-core cannot bind a device. An agent in the default VRF sees only the underlay.
- **What it does.**
  - Stage 1: a systemd template unit and docs that run one agent per VRF under `ip vrf exec`, plus `vrf` and `vantage_type` labels.
  - Stage 2: native netns or per-target VRF option.
  - Stage 3: an upstream trippy-core patch for device binding.
  - Paths and targets are keyed by (agent, vrf, target) so the same IP in two VRFs does not collide.
- **Where agents run.** A host, hypervisor or switch with access to both default and tenant VRFs. A tenant VM needs none of this.
- **Changes.**
  - proto: optional `vrf` and `vantage_type` on `AgentInfo`, `vrf` on `Target` for stage 2.
  - agent: stage 1 none. Stage 2 adds a netns or VRF setting. Report both at enrollment.
  - core: include `vrf` in path and target keys.
  - server: migration, uniqueness constraints including `vrf`, API filters.
  - web: VRF and vantage badges and filters.
  - docs: the systemd template and `ip vrf exec` usage.
- **trippy-core.** Not supported natively. `ip vrf exec` works by attaching a cgroup v2 BPF hook that sets the bound device at socket creation. It needs root and cgroup v2. Whether the hook fires for trippy's raw IPPROTO_RAW sockets is untested. The kernel path suggests it should. Test it in the lab first.
- **Effort.** L overall. Stage 1 is small.
- **Risk.** Stage 1 may fail with raw sockets. Per-NOS mechanisms (SONiC, Cumulus, EOS, SR Linux) came from unverified claims. Do not promise them. `setns` in a multi-thread tokio runtime needs care. Key changes touch many queries.
- **Evidence.** [Linux VRF docs](https://docs.kernel.org/networking/vrf.html), [ip-vrf(8)](https://man7.org/linux/man-pages/man8/ip-vrf.8.html), [raw(7)](https://man7.org/linux/man-pages/man7/raw.7.html). Depends on 1.1.

**1.4 Multi-flow ECMP sweep (K flows per target)**

- **Problem.** One flow per target covers one of N paths. A gray failure on another member is invisible, and a lost or added member goes undetected.
- **What it does.** Adds optional `flows_per_target` (K, default 1). The agent runs K tracers per round, each with its own UDP source port. It records a `flow_id` per run and derives an ECMP-width metric. A new change kind reports ECMP member added or lost, so a flow landing on an already known member is not a route change. K can follow the MDA table for a target confidence. Rotating a fraction of flows over time (R-Pingmesh rotates 20% hourly) keeps coverage fresh.
- **Where agents run.** Any agent. A tenant VM exercises overlay ECMP only as far as the VTEP hashes inner fields. The full underlay spread needs a host or switch in the underlay.
- **Changes.**
  - proto: `flows_per_target` and `flow_rotation_pct` on `Target`, `flow_id` and optional `ecmp_width` on `RunSummary`, new `ECMP_MEMBER_CHANGE` kind.
  - agent: `run_once` loops K tracers with distinct flow ids, bounded by the concurrency semaphore and a K cap.
  - core: union view over per-flow paths, member add/lose detector with its own hysteresis, `safety.rs` counts probes as targets times K.
  - server: nullable `flow_id` column, per-flow series and ECMP width in the API. Row growth multiplies by K.
  - web: flows input, per-hop fan-out in `HopGraph`, address sets in `MtrTable`, worst-flow badge.
  - docs: K multiplies probe and switch CPU load. UDP with Paris or Dublin is required.
- **trippy-core.** Supported without upstream changes. UDP `FixedBoth(src, dst)` with Paris (varies the UDP checksum) or Dublin (varies the IPv4 identifier, or the payload length on IPv6) holds the 5-tuple. K tracers run as separate builders. `max_flows` is a cap on recorded hop paths and is not a multi-flow prober. Classic and TCP with `FixedBoth` panic, so reject them up front.
- **Effort.** L.
- **Risk.** Probe load grows K-fold against rate-limited switch CPUs. Hash coverage is imperfect, so K flows do not guarantee all N paths. Detector complexity and data volume rise. Pair with rollups (2.2).
- **Evidence.** [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348), [MDA, INFOCOM 2009](https://paris-traceroute.net/images/Veitch-INFOCOM2009.pdf), [R-Pingmesh](https://cs.stanford.edu/~keithw/sigcomm2024/sigcomm24-final234.pdf), [007](https://www.usenix.org/system/files/conference/nsdi18/nsdi18-arzani.pdf). The claim that mtrapp under-samples is my inference from the code.

**1.5 Fabric lab test pack (containerlab and FRR) and deployment targets**

- **Problem.** ECMP, VRF and detector behavior are untested live, and no deployment path exists for Kubernetes or switch NOS. Nothing above can be validated without a lab.
- **What it does.** Ships a topology (2 spines, 4 leaves, EVPN/VXLAN with ECMP, VRFs and an anycast gateway). Scripted scenarios cover link down, gray loss with `tc netem`, ICMP rate limit and MTU mismatch, each with an expected detector outcome. Adds a container image and a DaemonSet.
- **Where agents run.** Tenant containers, leaf namespaces and leaf VRFs.
- **Changes.** Packaging and docs only, under `deploy/`. Mark any per-NOS agent instructions unverified until run.
- **trippy-core.** Not applicable. The lab verifies the UDP `FixedBoth` behavior.
- **Effort.** M.
- **Risk.** FRR on Linux does not match vendor ASIC hashing or ICMP behavior. Switch-NOS and Kubernetes CNI statements came from unverified claims.
- **Evidence.** [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348) on hashing being implementation-specific.

### Tier 2. Worth doing after Tier 1

**2.1 Mesh targets, label selectors and agent probe address**

- **Problem.** Targets are host-only, so a mesh of N agents means N times N-1 hand-made targets. Agents report no probe address, and labels are never used for selection.
- **What it does.** Agents report probe addresses. A mesh definition (source and destination label selectors, interval, flows) expands server-side into per-agent targets. Start at rack or zone level and make full mesh optional, as Pingmesh does. If the server is unreachable, agents keep the last list or stop. They never widen probing. The server enforces total rate and fan-out caps.
- **Where agents run.** Leaf agents give a leaf-to-leaf matrix over the underlay. Host agents give a host mesh over the overlay. Mixed fleets need the VRF and vantage labels from 1.3.
- **Changes.**
  - proto: `probe_addrs` on `AgentInfo`, `mesh_id` and origin on `Target`.
  - agent: report probe addresses, apply mesh targets like any other.
  - core: mesh budget checks in `safety.rs`.
  - server: meshes tables and a reconciler that reuses `target_assignments`, with caps.
  - web: mesh builder and label filters.
  - docs: sizing and fail-closed behavior.
- **trippy-core.** Not applicable.
- **Effort.** L.
- **Risk.** Load and data grow with the square of agents. A 50-agent full mesh at 10 s is about 21M rows a day, about 7.5 GB at 355 B a row. Needs 2.2 first. Probe-address discovery is error-prone on multi-homed hosts.
- **Evidence.** [Pingmesh](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/pingmesh_sigcomm2015.pdf) (three complete-graph levels, fail-closed agent, 10 s minimum interval), [NetNORAD](https://engineering.fb.com/2016/02/18/production-engineering/netnorad-troubleshooting-networks-via-end-to-end-probing/), [R-Pingmesh](https://cs.stanford.edu/~keithw/sigcomm2024/sigcomm24-final234.pdf).

**2.2 Rollups and retention for high-volume data**

- **Problem.** Meshes and K-flow sweeps overrun `run_summaries`.
- **What it does.** Server-side 1-minute and 1-hour buckets (avg, min, max, p95, loss), tiered retention and daily partitions. Charts read rollups for long ranges. An opt-in fabric mode may raise the 500-target limit and lower the 10 s minimum, with hard ceilings.
- **Where agents run.** Server-side, independent of vantage point.
- **Changes.**
  - proto: optional fabric-mode flag.
  - agent: configurable limits under fabric mode.
  - core: `MIN_INTERVAL_S` and `MAX_TARGETS_PER_AGENT` become configurable with ceilings.
  - server: rollup tables or views, partitions, tiered jobs in `retention.rs`.
  - web: charts switch source by range.
  - docs: sizing and partition upkeep.
- **trippy-core.** Not applicable.
- **Effort.** M.
- **Risk.** Migrations on a large live table. Rollup semantics for path changes and loss need agreement. Lower intervals raise switch ICMP load.
- **Evidence.** [Pingmesh](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/pingmesh_sigcomm2015.pdf) agent safety limits. Sizing numbers come from reading the mtrapp source.

**2.3 Hop annotation, inventory import and private-IP enrichment**

- **Problem.** Hops show as bare IPs. Anycast gateways repeat, IRB shifts hop counts, and ASN lookup means nothing for fabric addresses.
- **What it does.** Operators upload a CSV or JSON inventory that maps IP or prefix to role (leaf, spine, VTEP loopback, anycast gateway, border), device, VRF and VNI. The server labels hops and shows a "spines not visible" banner when an overlay trace has no underlay hops. An optional detector hint marks a +1 or +2 hop shift that coincides with an IRB or gateway change. Optional reverse DNS for scheduled runs on configured private prefixes. NetBox sync can come later.
- **Where agents run.** Any vantage. A tenant VM sees the anycast gateway and remote-leaf egress. An underlay agent sees spines and loopbacks.
- **Changes.**
  - proto: parallel repeated label fields on `PathHop`.
  - agent: skip ASN and reverse DNS for configured fabric prefixes, optional private-prefix reverse DNS.
  - core: optional hop-shift hint in `detect.rs`. Equivalence stays unchanged.
  - server: inventory table, import endpoint, enrich on read.
  - web: role badges in `HopDetail`, `MtrTable`, `HopGraph`.
  - docs: inventory format and IRB TTL behavior.
- **trippy-core.** Not needed.
- **Effort.** M. The import-only part is S.
- **Risk.** Stale inventory. Because ICMP sources follow the egress interface, the inventory needs every address per device. Anything NetBox-based rests on unverified claims.
- **Evidence.** [RFC 9135](https://www.rfc-editor.org/rfc/rfc9135), [RFC 1812](https://www.rfc-editor.org/rfc/rfc1812), [Arista guide](https://www.arista.com/assets/data/pdf/Whitepapers/EVPN_Deployment_Guide.pdf).

**2.4 Underlay VTEP-to-VTEP probing profile**

- **Problem.** Overlay probes cannot show which spine is bad. BFD for VXLAN checks only VTEP liveness.
- **What it does.** A target template that probes remote VTEP loopbacks with UDP to port 4789, Paris or Dublin, the VTEP loopback as source, and the multi-flow sweep. It reveals leaf and spine hops and per-path loss and RTT.
- **Where agents run.** Underlay or default VRF of a host, hypervisor or switch. A tenant VM cannot do this.
- **Changes.**
  - proto: optional `UNDERLAY_VTEP` profile on `Target`.
  - agent: preset (UDP, port 4789, Paris or Dublin, `source_addr` set to the local VTEP loopback).
  - core: allow destination port 4789 only for private-allowed targets.
  - server: store the profile, optional vantage check.
  - web: "VTEP underlay" template and fan-out view in `HopGraph`.
  - docs: vantage requirement and last-hop behavior.
- **trippy-core.** UDP `FixedBoth(src, 4789)` with Paris or Dublin works. The probe is a bare UDP packet, not valid VXLAN. The remote VTEP may drop it or stay silent. Transit hops still return ICMP time-exceeded.
- **Effort.** M.
- **Risk.** Reply behavior at the destination VTEP is unverified and varies by platform. Coverage is not guaranteed because the hash is implementation-specific.
- **Evidence.** [RFC 7348](https://www.rfc-editor.org/rfc/rfc7348), [RFC 8971](https://www.rfc-editor.org/rfc/rfc8971.html). Depends on 1.1, 1.3 and 1.4.

### Tier 3. Optional or research-grade

**3.1 MTU and PMTU sweep.** Value medium, effort L.
- Problem: VXLAN adds about 50 bytes (IPv4 underlay) and VTEPs do not fragment, so an MTU error black-holes large packets. The 70-byte IPv6 figure is derived, not sourced.
- Does: a separate raw-socket prober sends DF packets of increasing size on a slow cadence and reports the largest size that passes. Adds an `MTU_CHANGE` kind and a warning below the expected overlay MTU.
- Agents: any. A tenant VM measures end-to-end overlay MTU. An underlay agent measures VTEP-to-VTEP MTU.
- Changes: proto adds optional `pmtu` and `MTU_CHANGE`. Agent adds a prober module (CAP_NET_RAW). Core adds change detection with hysteresis. Server adds a column and API. Web shows a warning chip. Docs cover jumbo caveats.
- trippy-core: not possible. DF is always set and size is capped at 1024 bytes. It needs custom code or an upstream patch.
- Risk: custom privileged code. Many fabrics drop ICMP frag-needed, so judge by probe success and failure, not by ICMP.
- Evidence: trippy-core source.

**3.2 Fabric UI (leaf-to-leaf matrix, Clos view, label grouping).** Value medium, effort M.
- Problem: the map is geographic and there is no matrix or label grouping.
- Does: a source by destination heatmap, a Clos view built from observed paths on `HopGraph`, grouping by label, VRF and vantage, and a microsecond RTT format.
- Agents: presentation only.
- Changes: server adds matrix endpoints and label filters. Web adds pages and components. No proto, agent or core change.
- trippy-core: not applicable.
- Risk: low. It needs rollups at hundreds of agents. Depends on 2.1 and 2.3.
- Evidence: mtrapp source.

**3.3 Black-hole and loss-localisation analytics.** Value medium, effort XL.
- Problem: operators want "which link is bad", not "which pair is slow".
- Does: phase 1 scores persistent loss on some 5-tuples but not others (Pingmesh style). Phase 2 votes 1/h on the links of failing flows' traced paths (007 style). NetBouncer-style regression needs IP-in-IP path control. It is not feasible from tenant VMs.
- Agents: server-side over many agents in different racks.
- Changes: pure scoring module in core, periodic job and suspects table on the server, suspect list in the web UI. Optional `SUSPECT_LINK` kind.
- trippy-core: not applicable.
- Risk: high. Statistical false positives, address-to-link attribution errors and ICMP rate limits. Treat it as an experiment. Depends on 1.2, 1.4 and 2.1.
- Evidence: [Pingmesh](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/02/pingmesh_sigcomm2015.pdf), [007](https://www.usenix.org/system/files/conference/nsdi18/nsdi18-arzani.pdf), [NetBouncer](https://www.usenix.org/system/files/nsdi19-tan.pdf), [fbtracert](https://github.com/facebookarchive/fbtracert) (archived).

**3.4 Optional vendor OAM adapters (NX-OS NGOAM, Junos overlay traceroute).** Value low, effort XL.
- Problem: real overlay-aware path tracing exists only as vendor on-box CLI.
- Does: a separate optional adapter triggers the vendor command through the device API and ingests the result as a vendor-sourced path. Spike first.
- Agents: runs against a switch management API.
- Changes: new optional proto message or tagged path source, a separate adapter with per-vendor drivers, secret storage on the server, a source badge in the web UI. Not part of the core agent.
- trippy-core: not applicable.
- Risk: heavy credential handling, per-vendor upkeep, low expected demand. The route is plausible but unproven per vendor. See the refuted claim in section 8.
- Evidence: [Cisco VXLAN guide](https://www.cisco.com/c/en/us/td/docs/dcn/nx-os/nexus9000/105x/configuration/vxlan/cisco-nexus-9000-series-nx-os-vxlan-configuration-guide-release-105x/vxlan-path-validation-and-verification.html), [Juniper overlay traceroute](https://networkingdocs.hpe.com/documentation/us/en/software/junos/evpn-vxlan/ovsdb-vxlan/topics/ref/command/traceroute-overlay.html).

**3.5 Control-plane event correlation (BMP/EVPN, gNMI, BFD).** Value low, effort XL.
- Problem: a path change cannot be tied to an EVPN or BGP event.
- Does: a separate collector stores control-plane events and overlays them on the change timeline within a time window.
- Agents: none. It is a collector, not a probing vantage point.
- Changes: a separate service or crate, an events table, a timeline overlay. No core agent change.
- trippy-core: not applicable.
- Risk: the supporting claims for BMP, gNMI, NetBox and LLDP were not verified. Only BFD for VXLAN is backed. Scope creep toward a monitoring stack. Build it only if a collector already exists.
- Evidence: [RFC 8971](https://www.rfc-editor.org/rfc/rfc8971.html).

## 5. Suggested order of work

1. Build the lab pack (1.5) as a minimum viable topology. It validates every later step.
2. Add probe options (1.1).
3. Add the DC detector preset and rate-limit flag (1.2).
4. Test `ip vrf exec` with trippy in the lab, then ship the systemd template and docs (1.3 stage 1).
5. Build the multi-flow sweep (1.4). Run the lab scenarios for link down and gray loss.
6. Build rollups (2.2), then mesh targets (2.1).
7. Add inventory and hop annotation (2.3), then the underlay VTEP profile (2.4).
8. Take Tier 3 items only on demand.

Fit with the "Not built yet" backlog. This mapping is my reading. The backlog names are all I have.

| Backlog item | Fit |
|---|---|
| Alerting | Build it after step 3. Alerts on WAN thresholds would stay silent in a fabric, and alerts on raw per-hop loss would fire on ICMP rate limiting. |
| CI | The lab pack (1.5) needs a runner that can run containerlab. That likely means privileged containers. Check what your CI allows. |
| Packaging | The container image, DaemonSet and systemd template belong to the same work as 1.3 and 1.5. |
| Self-update | One agent per VRF multiplies the agent instances to update. Design the update path with that in mind. |

## 6. Not recommended

| Idea | Reason |
|---|---|
| Send VXLAN-encapsulated probes or implement an EVPN/OAM protocol in the agent | trippy-core has no VXLAN support. Tenant VNI injection needs fabric cooperation. The standards are thin (see section 2). Plain overlay probing plus underlay UDP probing covers the practical need. |
| IOAM or INT collection | IOAM over VXLAN exists only as expired drafts. It needs ASIC support you cannot assume. It belongs in a vendor telemetry pipeline. |
| Microburst or queue-depth detection by probe | A 10 s or longer interval and userspace RTT cannot see microbursts. Use switch streaming telemetry. |
| A full topology, BGP/EVPN or CMDB stack inside mtrapp | Scope creep. Take an inventory import and leave routing state to dedicated collectors. |
| NetBouncer-style tomography from tenant VMs | It needs IP-in-IP or source routing, which tenant VMs lack. Voting (3.3) is the realistic substitute. |
| Promising multi-vendor BMP, gNMI or NetBox support up front | The supporting claims are unverified and vendors differ. Offer it only as a spike after you confirm vendors. |
| A hard-coded universal ICMP budget or full-mesh defaults at 10 s | The 100 per second figure is one operator's setting. The 10 s minimum is a Pingmesh agent limit. Use configurable budgets and hierarchical meshes. |
| Classic or TCP multipath with `FixedBoth` | Both call `unimplemented!()` in trippy-core 0.13 and panic. Restrict sweeps to UDP with Paris or Dublin. |

## 7. Open questions

1. Where will agents run? Options are tenant VMs, underlay hosts or hypervisors, switch NOS containers (which NOS), or Kubernetes nodes. Only underlay and switch vantage points see spines.
2. Which vendors and NOS are in the fabric? VRF mechanics, ICMP behavior and any OAM adapter differ per vendor.
3. How many VRFs must you monitor? Is one agent per VRF acceptable, or do you need native VRF binding?
4. Do you run IPv6, including an IPv6 underlay? trippy-core cannot vary the flow label.
5. What mesh scale and probe interval do you expect? This decides whether rollups and fabric mode are mandatory.
6. How much ICMP load can switch CPUs and CoPP take? Is K flows per target allowed through spines?
7. Does an inventory source exist (NetBox, CSV, CMDB)? Is a one-off import enough?
8. Do you already run BMP, gNMI or streaming telemetry? Should correlation be in scope?
9. Do jumbo-MTU overlays matter? That needs a custom prober.
10. Is the IRB mode (symmetric or asymmetric) known per VRF, and is an anycast gateway used?
11. Is the host side a Linux VTEP (FRR) or a vendor VTEP? Do you have a lab for ECMP and EVPN tests?

## 8. Research method and confidence

**Scope.** The research covered visibility, OAM standards and vendor tools, prior art, the Linux agent environment, the control plane, and fabric issues. The mtrapp and trippy-core 0.13.0 sources were read but not run for this report.

**Verification.** Only the main claims were checked against their sources. The control-plane and fabric-issues material (BMP, gNMI, NetBox, LLDP) was not verified. Features 3.4 and 3.5 and the NOS-specific VRF mechanics rest on that. Several claims were confirmed only after being narrowed, and this report uses the narrowed wording.

**Refuted claim.** The claim that no vendor OAM tool can be triggered remotely by a non-switch agent through a documented API was refuted. Cisco's NX-API REST documentation covers executing ping NVE, traceroute NVE and path trace NVE. That makes a vendor adapter (3.4) plausible. It is still unproven per vendor. The Cisco page was not checked directly for this report.

**Corrections worth knowing.**

- RFC 9772 (Geneve) is not the only recent standards-track NVO3 OAM. RFC 9521 (BFD for Geneve) is also Standards Track. RFC 8971 (BFD for VXLAN) is Informational.
- The MDA stopping values 6, 11, 16 do not come from the INFOCOM 2009 paper. Its Table I gives 9, 17, 24, 33 and so on for a 0.05 bound.
- Pingmesh has three complete-graph levels, not four. Its agent stops probing after three failed controller connections or an empty pinglist.
- In R-Pingmesh, RNIC timestamps measure RTT and host delay. ToR-mesh probing, not timestamps, separates RNIC problems from network problems.
- Cisco NGOAM support starts at 9.3(3) on 9300-FX/FX2/GX, not 10.2(3)F. The list of unsupported features belongs to loop detection, not to ping or pathtrace.
- Cisco's "flow entropy" wording is confirmed from the 9.3(x) guide only. The 10.5(x) page was not opened directly.
- The 007 and Cumulus rate figures are one operator's setting and one extended-traceroute default. Neither is a universal limit.
- The `ip vrf exec` BPF and cgroup details come from the man page and iproute2 source. The Cumulus page does not mention them.

**Confidence.**

- High: what trippy-core and the mtrapp stack can and cannot do today. This comes from source reading.
- Medium: general fabric behavior (ECMP hashing, TTL handling, ICMP rate limits). The standards and papers back it, but behavior varies by vendor.
- Low: any statement about a specific NOS, a live fabric, or sub-10-microsecond RTT accuracy. Nothing was run on real hardware.
