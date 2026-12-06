# Relay protocol loopback capture

[`loopback.pcap`](loopback.pcap) is a real, full-snaplen tcpdump capture of a single exchange on a Linux guest’s `lo` interface. SHA-256: `9fb1875d8983ddbb476eeb72b6cd07266fc4d959d3b0211944121ae148834c31`.

The [example](../../crates/relay-protocol/examples/loopback.rs) creates two independent, in-memory ML-DSA-65 demo identities and gives each endpoint the other’s public pin before opening a session. It never connects to a daemon. The client requests a TLS key update, then sends a v1.10 `create` record, including its LF. The server compares the bytes before sending a fixed `created` reply; the client compares the reply and requires authenticated EOF. The example uses the relay library for every protocol operation. The application bytes are fixtures, not evidence that a pane was actually created.

Observed endpoint output:

```text
127.0.0.1:45251: mutually authenticated; rekeyed; verified 94 request and 137 reply bytes; received close_notify
```

## What was visible without keys

TShark 4.6.6 decoded 21 IPv4/TCP packets between `127.0.0.1:42134` and `127.0.0.1:45251`, from SYN through teardown in 94.819 ms. tcpdump reported zero kernel drops. TCP reassembly yielded 6,921 client bytes and 6,887 server bytes.

- Packets 4 and 6 expose ClientHello and ServerHello, **not** just ciphertext. Each has a public hybrid key share: group `4588` (`0x11ec`, X25519MLKEM768), with 1,216 and 1,120 share bytes respectively. The selected version is `0x0304` (TLS 1.3), cipher `0x1302` (AES-256-GCM/SHA-384). The client offers signature scheme `0x0905` (ML-DSA-65), raw-public-key certificate type extensions, and clear ALPN `astynomux-relay/1`; no server-name extension appears. Compatibility ChangeCipherSpec records are also clear.
- All remaining TLS records have outer type 23 (opaque). In capture order, their **body** lengths are `5428, 5373, 18, 22, 111, 22, 154, 19` bytes. The five-byte record headers are not included. Packet 17 alone contains two opaque records: packets and frames are not interchangeable. There is no application padding in this exchange: with the endpoint trace, the 111- and 154-byte bodies match 94- and 137-byte messages plus one inner type byte and a 16-byte tag. Lengths and timing are not secret.
- Neither reassembled direction contains the common fixture marker `cobalt-canary-71` or the JSON field `"version"`. The same search **did** find `astynomux-relay/1` in the client stream. No session secrets were exported or supplied to the decoder. Endpoint authentication messages, key updates, application data and close alerts are inside encrypted records; the clear ephemeral public shares above are neither signing private keys nor traffic secrets. The passive capture alone cannot verify identities, classify each encrypted record, or prove cryptographic security. The endpoint checks and negative tests supply evidence the capture cannot.

## Reproduce

Build the example first. On Linux, start a capture in one terminal with existing capture privileges and run the example in another, then stop tcpdump with Ctrl-C. Do not enable TLS key logging.

```sh
cargo build --locked -p astynomux-relay-protocol --example loopback
sudo tcpdump -i lo -n -s 0 -U -w loopback.pcap 'ip and host 127.0.0.1 and tcp port 45251'
# separate terminal, from workspace root:
cargo run --locked -p astynomux-relay-protocol --example loopback -- 45251
```

To inspect the supplied file, run these from this directory. The decode-as option is needed on the demo’s nonstandard port. Fresh keys, ciphertext, client port, packet boundaries and timings vary between runs.

```sh
tshark -n -r loopback.pcap -d tcp.port==45251,tls -Y 'tls.handshake.type' -V
tshark -n -r loopback.pcap -d tcp.port==45251,tls -Y tls.record \
  -T fields -e frame.number -e tls.record.content_type -e tls.record.opaque_type -e tls.record.length
tshark -n -r loopback.pcap -q -z follow,tcp,raw,0 > /tmp/relay-follow.txt
python3 - <<'PY'
import re
from pathlib import Path
lines = Path('/tmp/relay-follow.txt').read_text().splitlines()
for prefix in ['', '\t']:  # initiator then responder in TShark follow output
    stream = bytes.fromhex(''.join(s.strip() for s in lines if re.fullmatch(prefix + '[0-9a-fA-F]+', s)))
    print(len(stream), {s: s in stream for s in [b'cobalt-canary-71', b'"version"', b'astynomux-relay/1']})
PY
```
