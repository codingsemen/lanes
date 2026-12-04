# Security

Lanes gives a paired machine full control of this one: its screens, keyboard, mouse, clipboard,
sound, microphone and camera. Pair only machines you own.

## How it's protected

- **Connections:** QUIC with TLS 1.3. Each machine has its own key and certificate, and both
  sides check the other's certificate fingerprint.
- **Pairing:** the first connection shows a six-digit code on both machines, derived from both
  fingerprints. It goes ahead only when the code is confirmed on both. After that the
  fingerprint is trusted, and a device that only uses the same name is asked again.
- **Local network only:** connections and the download page are refused from addresses outside
  private ranges.
- **Updates:** a machine fetches a newer Lanes only from a paired machine.

## Known limits

- The download page and its install lines (`irm … | iex`, `curl … | sh`) use plain HTTP. Someone
  who can change traffic on your network could swap the installer. Use it on networks you trust.
- A paired machine is fully trusted, including the Lanes builds it hands out as updates.
- Self-signed builds: Windows builds aren't code-signed, and Mac builds use a self-signed
  certificate.
- The code was written entirely by AI and no human has reviewed or audited it.

## Reporting a vulnerability

Please report it privately through GitHub (**Security → Report a vulnerability** on this
repository), not in a public issue.
