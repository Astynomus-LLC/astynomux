# Relay wire protocol v1

`crates/relay-protocol` is shared endpoint/forwarder code, not a network service. [Construction decision](relay-construction.md) · [Observable metadata](relay-metadata.md) · [Loopback capture](relay-demo/README.md) · [Desktop relay setup](desktop.md#relay). The [local socket protocol](../PROTOCOL.md) is unchanged.

## Forwarder: copy complete TLS records

One already-paired circuit carries one reliable, ordered, full-duplex byte stream. The endpoints run TLS **to each other**. In each direction, `read_wire_frame(reader, &mut buffer)` reads a complete public frame including its original header. On `Ok(true)`, write the entire buffer verbatim to the paired stream. Repeat using the same buffer. `Ok(false)` is carrier EOF between frames, not proof the session ended cleanly; an error (including a partial header/body) ends the circuit. Never resynchronize, retry, concatenate circuits, or treat a parsed header as authenticated. Forward the handshake by the same rule. No key, TLS termination, daemon parser, per-record route, or outer crypto envelope.

| Offset | Width | Meaning |
|---|---|---|
| 0 | 1 | TLS outer content type: 20 compatibility ChangeCipherSpec, 21 plaintext alert, 22 plaintext handshake, 23 protected record |
| 1 | 2 | Legacy record version: `03 03`, or `03 01` for an initial ClientHello. **Not the relay version.** |
| 3 | 2 | Unsigned big-endian length of the following body; excludes the five-byte header |
| 5 | length | Original TLS record body, including authentication tag for a protected record |

Handshake fragments are at most 16,384 bytes, protected bodies at most 16,640 bytes (RFC 8446 §§5.1–5.2). Public wire buffer bound: **16,645 bytes**, independent of daemon response size. Packet and socket-read boundaries are irrelevant. TLS itself authenticates the protected record header and ciphertext, uses implicit per-direction sequence numbers, and owns all nonces and rekey state. The forwarder's bounded header check cannot detect a forged or replayed valid-looking record; the endpoint does that.

## Endpoints: version, authentication, and data

1. Supply a blocking duplex `Read + Write` transport and an `Identity::from_pkcs8` ML-DSA-65 identity; independently provision the peer's exact DER SubjectPublicKeyInfo (`Identity::public_key()`). A pin learned from the connection being authenticated is not a trust anchor.
2. Run `Session::connect` on the TLS client and `Session::accept` on the server. Require TLS 1.3, X25519MLKEM768, AES-256-GCM/SHA-384, both RFC 7250 raw public keys and their ML-DSA-65 CertificateVerify proofs. The **application version** is the transcript-bound ALPN identifier `astynomux-relay/1`; absent or incompatible selection is fatal. No downgrade, PSK, tickets, or early data.
3. After verifying the client's Finished, the server sends a single encrypted application octet `01` (READY). The client consumes it before `connect` succeeds. It is not daemon input. TLS 1.3 alone gives the client no final confirmation that the server accepted its key. Never release application data before setup succeeds.
4. Thereafter the entire application stream is opaque bytes. `send` writes them in order; `receive` writes authenticated bytes into a caller-sized buffer. No lengths, delimiters, or JSON are added. One `send`, daemon record, TLS record, and carrier read need not align. LF, invalid UTF-8, NUL, and multi-megabyte snapshots are ordinary data here. Prompt 5 must preserve the local protocol's one transaction or stream per connection and its daemon-side limits; this library neither interprets requests nor grants authorization to the local socket.
5. `Session::rekey` queues and flushes a TLS 1.3 KeyUpdate; Tokio `Rekey::request_rekey` queues the same operation and the caller flushes. This changes traffic secrets, **not** the authenticated identity or KEX. During a planned signing-key rotation, the desktop verifies a fresh handshake against the independently updated pin before committing the new OS-keychain reference. Every new circuit authenticates afresh; existing subscriptions keep their original handshake and byte stream and issue KeyUpdate. No pending daemon request is replayed. Registry revocation blocks admission; it does not kill a circuit admitted before revocation.
6. `close` sends authenticated `close_notify` and releases the transport. `receive` into a nonempty buffer returns zero on clean peer close; unannounced transport EOF is truncation. A session error invalidates the handle and releases the channel; reconnect with a new handshake. A write/close is not evidence the peer application processed a request. Never automatically replay a mutating request.

The library does not select addresses, open sockets, set timeouts, schedule reconnects, or pair routes. Those are caller responsibilities. The optional `async-io` feature supports Tokio endpoints using the same TLS profile. A future incompatible profile requires a different ALPN; don't reassign `/1`.

## Registry admission is separate from endpoint TLS

The relay operator enrolls SHA-256 fingerprints, not private identities. Before pairing, the client signs a fresh relay challenge bound to the role and both routing addresses. The relay checks the canonical public SPKI against the claimed fingerprint and verifies the ML-DSA-65 signature. A routing hash alone cannot reserve a protected circuit. A registry probe checks admission without consuming a waiter. Public registration refusals are operator diagnostics, **not authenticated TLS alerts**: a malicious relay or active intermediary can lie about its own policy or deny service. Neither a successful probe nor a successful registration grants access to the daemon. Only mutually pinned TLS does. See the [desktop key workflow](desktop.md#relay) and [operator registry](../../astynomux-relay/README.md).
