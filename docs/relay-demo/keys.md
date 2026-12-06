# Endpoint key lifecycle

## In the shipping desktop

On Linux/X11 with an unlocked Secret Service collection:

1. **Generate identity** showed [the name and fingerprint](keys-generated.png). The system Save dialog exported a 1,974-byte public SPKI. Its SHA-256 matched the saved `identity`. The entire relay preference object contained only `address`, `identity`, and `peer_key_file`.
2. With the viewer and host enrolled, **Connect** opened [the remote `vault-demo` shell](keys-connected.png). It printed `before-cutover`.
3. With that shell still attached, **Stage replacement** showed [distinct saved and staged fingerprints](keys-staged.png). The operator replaced the trusted viewer SPKI and registry by rename. During the gap the desktop reported refusal of **new** circuits and preserved the pane read-only. **Finish rotation** verified and persisted the replacement. Without clicking Retry, reopening the tab, or restarting the bridge, the [same shell printed `after-cutover`](keys-rotated.png). Six established relay-side TCP peer addresses/ports were present in both samples taken across the cutover.
4. Revoking the replacement made [the next metadata request fail](keys-revoked.png). Switching away and making a [fresh connection](keys-revoked-connect.png) returned `endpoint key revoked` with no session roster. The relay, bridge and desktop stdout/stderr logs in this run were all empty. The public exports were separate from settings; no key bytes were displayed.

The first interactive run exposed a real failure: the desktop used to tear down the roster when its periodic **list** circuit hit the old key during rotation. The live stream now stays attached while only read-only metadata fetches wait for admission. A complete loss of the original event stream still follows the separate reconnect policy; mutating daemon requests are never replayed.

## Reproduce the live check

With the two checkouts side by side, build the relay in `astynomux-relay/` with `cargo build --locked`. On a Unix workstation with an unlocked native credential store, run this from the main checkout:

```sh
ASTYNOMUX_RELAY_BIN="$PWD/../astynomux-relay/target/debug/astynomux-relay" \
  cargo test --locked -p astynomux-cli --test ssh_e2e \
  relay::native_key_lifecycle_on_live_pane -- --ignored --exact --nocapture
```

This case does not need an SSH server. It starts the shipping relay and local daemon, generates ML-DSA-65 identities in the native vault, exports only public SPKIs into the private test directory, and connects using the production client and bridge. The test removes its vault entries at teardown. Unlike tests with in-memory identity fixtures, this check requires a functioning OS credential store and is opt-in.

## Observed on macOS and Linux

- The generated viewer authenticated and reported the same pane as the private daemon socket. An attempt to finish rotation **before** revocation did not apply.
- After independently replacing the bridge's viewer pin and atomically replacing the relay registry, the viewer authenticated with the replacement. A fresh dial using the **original**, still-present private identity returned `relay refused connection: endpoint key revoked`.
- The daemon endpoint's signing key was then rotated too. A command entered through a new circuit printed `rotation-survived` in the original attached PTY watch. Its connection generation remained **1**; reconnecting and restoring a snapshot would have incremented it.
- Revoking the replacement without restarting the relay refused the next list request with `relay refused connection: endpoint key revoked`. Revocation does **not** retroactively terminate streams admitted before the change.

The lower-level `only_pinned_clients_reach_daemon_and_leaving_closes_an_idle_watch` test observes an encrypted control record after waking an idle TLS stream for KeyUpdate, then reads more daemon data on that same stream. This is two operations by design: TLS KeyUpdate refreshes traffic secrets on existing circuits; a fresh mutually pinned handshake proves the new signing identity. An active stream is not retroactively authenticated under a different identity.

The [desktop workflow](../desktop.md#relay) and [headless workflow](../cli.md) describe enrollment and planned rotation. The [registry](../../../astynomux-relay/README.md#admission-and-identity-replacement) stores public fingerprints, never signing keys. The future expiry decision belongs in `AllowedEntry` and `Registry::check` in the relay repo's `src/registry.rs`; this lifecycle performs no billing or entitlement lookup.

## Verification limits

macOS Keychain and Linux Secret Service were exercised with generated credentials. The Windows client and CLI, including the Credential Manager backend, passed `cargo check --target x86_64-pc-windows-gnullvm`; no native Windows login session was tested. The screenshot run used a real GPUI window and a real Linux file chooser on a private X11 display. It was not a public Internet or Kubernetes rollout. Replica policy convergence and termination of pre-existing compromised connections remain operator responsibilities.
