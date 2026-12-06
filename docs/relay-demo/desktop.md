# Desktop through the shipping relay

A macOS arm64 desktop connected to an Ubuntu arm64 daemon through the standalone relay on a separate Debian arm64 guest. Both legs used raw TCP through Lima port forwards. The relay executable came from the sibling `astynomux-relay` checkout (v0.2.0; tested binary SHA-256 `e5c9238b2e4cb0483b1b6e11c2d7221afe6fdfc183d23e91ce3e7d4bc4a47eca`). Each endpoint had its own temporary ML-DSA-65 identity and an independently supplied peer pin. No signing key or TLS traffic secret was given to the relay or packet decoder.

## What happened in the window

1. Selecting **Relay · Linux observatory** listed `sealed-console-471` and `sealed-journal-471`. The [attached shell](terminal.png) showed `RELAY-BEFORE-471`, `lima-ascii-debug-proof`, and `Linux 7.3.0-11-generic`. On the daemon these were sessions 1 and 3, both running.
2. In the journal, sending `write note` to the repository’s deterministic stdio ACP peer produced a **Needs you** state and a permission request for `field-note.txt`. This was a real daemon session, not a hosted model call.
3. With the shell selected, terminating **only the relay process** produced [Reconnecting (1/4) · Read-only](outage.png). During the outage the host’s local CLI sent `echo RELAY-DURING-OUTAGE-471` to session 1. Restarting the relay on the same port restored the [open shell tab](recovered.png), with the earlier output and the newly printed row. No manual attach or session creation. In the [recovered journal](permission.png) the same request `777009704514119` was still pending. Clicking **Allow once** showed [the result, the diff and a ready composer](approved.png); reading the file on Ubuntu returned `Field note: four trail markers recorded.`
4. Editing **that same host**, choosing SSH, saving, comparing the OpenSSH host fingerprint against the guest’s host key and accepting it showed the [same daemon and output over SSH](ssh.png). Editing it back to Relay restored relay access without another SSH login.
5. With the journal selected, leaving the relay down through all four retries produced [Reconnect attempts exhausted · Read-only](exhausted.png). The tool result, answered permission, diff and reply stayed visible; the composer was gone. Restarting the relay alone did not resume this exhausted viewer. Choosing **Retry** in Hosts opened a fresh workspace. In a separate run, resetting the relay’s established TCP sockets without killing its process also restored [the running pane and subsequent output](tcp-reset.png).

## Capture at the relay

[`desktop.pcap`](desktop.pcap) is the full capture from the Debian relay’s loopback interface during the first desktop attach and permission request. `tcpdump -nn -U -i lo -s0 -w viewer.pcap 'ip and tcp port 45637'`: **1,197 packets, 0 kernel drops**, 839,476 bytes, SHA-256 `89169f7e7f19980141a27defca263ae7cc6866ceb53af3f6aa791e636ded0457`.

TShark TCP reassembly found 57 ASR1 registrations, including 26 paired circuits. After the registration and status bytes, both forwarded directions matched byte-for-byte across all 26 pairs. Across both legs: 736,374 TLS bytes; 104 public hellos, 104 compatibility records, 314 protected records, no partial record at the capture boundary. The clear ALPN `astynomux-relay/1` appeared in 52 hellos across the two legs.

Neither reassembled direction contained `"version"`, `"session"`, either session name, `RELAY-BEFORE-471`, or `field-note.txt`. On **each endpoint**, the same streams were also checked against its original private PKCS#8 DER, both public SPKI DER files and their trailing 32-byte samples; no match. These fixture keys are not part of the deliverable. This is evidence about known bytes in this capture, not a proof that arbitrary content or traffic secrets can be recognized by inspection. Routing fingerprints, public ephemeral key shares, record sizes, direction and timing are visible. **The session payloads were encrypted; the entire wire was not.**

From the main repo, reproduce the independent forwarder comparison for the first capture pair with the sibling repo’s existing inspector:

```sh
tshark -n -r docs/relay-demo/desktop.pcap -q -z follow,tcp,raw,0 > /tmp/ax-wait.txt
tshark -n -r docs/relay-demo/desktop.pcap -q -z follow,tcp,raw,1 > /tmp/ax-dial.txt
cargo run --locked --manifest-path ../astynomux-relay/Cargo.toml --example inspect_capture -- \
  /tmp/ax-wait.txt /tmp/ax-dial.txt sealed-console-471
```

## Repeat the transport regression

On a Unix system with the OpenSSH fixture prerequisites, provide the path to an already built relay. The ignored integration test starts its own relay and bridge, compares the SSH and relay rosters, drives the PTY and ACP, kills/restarts the relay, verifies all 20 rows emitted during the outage plus the pre-outage scrollback, checks the agent state and transcript, then leaves the relay down to verify retry exhaustion. Its temporary endpoint keys are test inputs only.

```sh
ASTYNOMUX_RELAY_BIN="$PWD/../astynomux-relay/target/release/astynomux-relay" \
  cargo test --locked -p astynomux-cli --test ssh_e2e \
  relay::same_host_and_reattach_after_relay_restart -- --ignored --exact
```

## Integration boundaries

- The Phase 0 draft in this checkout is `proof/phase0-spec.md`. The sibling repo actually imports `astynomux-relay-protocol` from **this main workspace**, not vice versa. The client uses that existing crate without copying it. Its optional Tokio API shares the blocking API’s exact authentication profile and encrypted READY. No relay binary, deployment or wire-format change was needed.
- TCP `HOST:PORT` is supported. No default official endpoint, WebSocket/WSS-only ingress, paid access or key management was implemented. No public hosted relay or native Windows session was exercised. Windows x86-64 desktop/client/CLI were cross-checked; macOS desktop and Linux host were run.
- Viewer recovery restores **daemon-retained state**, not a byte journal, intermediate agent transitions or evicted terminal rows. A half-open TCP hop relies on OS keepalive; the measured failures were relay termination and TCP reset, not a measured upper bound for every network partition. Mutating requests with a missing acknowledgement are not retried.
