# 0117 — Component Downloads Use the Platform Trust Store

- Status: Accepted
- Date: 2026-12-31
- Related: ADR 0039

## Context

`alef-component-runtime` verifies a download against the Mozilla roots compiled into the binary unless told
otherwise. A proxy that inspects TLS signs with a CA that is installed on the machine and is not in that set, so every
component fails with `download_failed`.

## Decision

- **The component host selects `RootCerts::PlatformVerifier`**, with the runtime's `platform-verifier` feature.
- **There is no setting and no fallback to the compiled-in roots.** A fallback would accept a server the machine's
  trust store rejects.

## Consequences

- A CA installed on the machine is trusted. On Linux and the BSDs, `SSL_CERT_FILE` and `SSL_CERT_DIR` name the roots;
  on macOS and Windows they are ignored and the CA goes into the system store.
- A Linux image without CA certificates can no longer download components until they are installed.
- What may be installed is unchanged: the lock pins each archive's size, SHA-256 and signature.

## Alternatives Considered

- **Keep the compiled-in roots and have proxied hosts mirror or pre-seed components.** Every such host pays for the
  workaround, and `POLY_COMPONENT_MIRROR` over HTTPS with a private CA fails the same way.
- **Trust the compiled-in and the system roots together.** The runtime offers no such mode, and it would keep trusting
  roots an administrator removed.
