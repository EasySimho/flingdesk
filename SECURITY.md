# Security

Flingdesk can type and click on your PC, so this matters.

## Reporting a problem

Please don't open a public issue. Use **Security > Report a vulnerability** on GitHub.

## How it works

- **Pairing.** The two computers make an encrypted connection (Noise NN) and both show a six-digit number derived from it. The Mac commits to its random number before seeing the PC's, so someone in the middle can't steer the digits: each attempt has one chance in a million, and you'd see different numbers. You confirm on both. The Mac then hands over a 100-bit random secret. A computer can ask to pair only while the Mac is in pairing mode.
- **Connections.** Every connection uses Noise NNpsk0 (X25519, ChaCha20-Poly1305, BLAKE2s) with a key derived from that secret, and new keys each time. Recorded traffic can't be replayed, or decrypted later by someone who gets the secret.
- **Discovery.** The PC broadcasts an identifier derived from the secret on UDP port 47811 and only the paired Mac answers. The identifier doesn't reveal the secret, but it stays the same until you pair again, so someone on your network can tell it's the same pair.
- **Files.** Names are cleaned up and can't leave the destination folder. Nothing is overwritten. Programs and scripts are never opened automatically. Shared folders are read-only and limited to the folder you pushed.
- **On disk.** The secret is in the settings file. On the Mac only your user can read it; on Windows it's in your user's profile.

## What it doesn't protect from

Another program running as your user on either computer, or someone who controls one of the two: once paired, they trust each other.
