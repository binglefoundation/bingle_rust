# Algorithm identifiers

This is Bingle's one registry of cryptographic algorithm identifiers (issue #749, part of the algorithm agility epic #748). Every signed or encrypted format either names its algorithm with an identifier from this registry or carries a version that fixes its algorithms. The code chooses the implementation from the identifier, and an identifier it doesn't know is an explicit error, never a guess.

The code is `bingle_core::crypto::alg`. Signature schemes, typed keys and typed signatures come from the shared `blockchain_address_auth` crate in blockchain_ops_rust, so Bingle and Sidewinder read the same identifiers. Envelope suites are Bingle's own.

## Statuses

- **In use:** implemented; formats may write it.
- **Reserved:** the number is set aside for a planned algorithm. Not implemented: readers refuse it like any unknown identifier. The details may change until the algorithm is implemented, when the entry becomes in use.
- **Retired:** no longer written or accepted (after its sunset, see [deprecation_policy.md](deprecation_policy.md)). The number is never reused.

## Signature schemes

A 16-bit identifier. Where the IANA (Internet Assigned Numbers Authority) TLS SignatureScheme registry has a codepoint, the identifier is that codepoint, so the numbers mean the same as in TLS. Otherwise it takes a value from the private-use range `0xfe00`–`0xffff`, documented here. Each scheme fixes its hash, so there is no separate hash identifier.

| Id | Name | Public key | Signature | Status |
|---|---|---|---|---|
| `0x0807` | `ed25519` (RFC 8032) | 32 bytes | 64 bytes | In use |
| `0x0403` | `ecdsa_secp256r1_sha256` (ECDSA over P-256 with SHA-256) | SEC1 point, held compressed (33 bytes); the uncompressed form (65 bytes) is accepted on input | 64 bytes, `r \|\| s`; the message is hashed with SHA-256 as part of verification | In use (shared verifier); no Bingle format writes it yet |
| `0x0905` | ML-DSA-65 (FIPS 204), at the codepoint in the IETF TLS ML-DSA draft | 1,952 bytes | 3,309 bytes | Reserved |
| `0xfe00` | Falcon-512, until a TLS codepoint is assigned | 897 bytes | up to 666 bytes | Reserved |
| `0xfe01` | Ed25519 + ML-DSA-65 hybrid: both signatures over the same message, both must verify | Ed25519 key then ML-DSA-65 key | Ed25519 signature then ML-DSA-65 signature | Reserved |

### Typed keys and signatures

A key or signature that names its scheme has this binary form, big-endian:

```text
TypedPublicKey = scheme:u16 | len:u16 | key:[len]
TypedSignature = scheme:u16 | len:u16 | sig:[len]
```

With the `serde` feature of `blockchain_address_auth`, the JSON form is the binary form as a standard base64 string. A key's scheme is its key type: each scheme has exactly one public key encoding, so there is no separate key type identifier. A signature verifies only under a key of the same scheme.

### Verifying for an address

A signature on a Bingle record is made for an Algorand address. It is checked in two steps (`verify_for_address`):

1. The signature verifies with the signer's typed key under the scheme both name.
2. Bingle's address authority (`BingleAuthority`) decides whether that key may sign for the address: the key of the address's `auth-addr` (or a member of a 1-of-N multisig it is rekeyed to) when it is rekeyed, else the address's own key. It decides only from a current snapshot of the address's rekey state; with no snapshot, or an expired one, it refuses. Device keys listed against the address join as a rule in front of these, with device linking.

## Envelope suites

The store-and-forward envelope's 16-bit `suite_id` (`bingle_core::crypto::sealed_envelope`). Each suite is one hybrid public key encryption (HPKE, RFC 9180) key encapsulation mechanism (KEM), key derivation function (KDF) and authenticated encryption with associated data (AEAD), in base mode. The encapsulated key length follows from the KEM.

| Id | KEM | KDF | AEAD | Encapsulated key | Status |
|---|---|---|---|---|---|
| `0x0001` | DHKEM(X25519, HKDF-SHA256), `0x0020` | HKDF-SHA256, `0x0001` | ChaCha20-Poly1305, `0x0003` | 32 bytes | In use |
| `0x0002` | DHKEM(P-256, HKDF-SHA256), `0x0010` | HKDF-SHA256, `0x0001` | ChaCha20-Poly1305, `0x0003` | 65 bytes | Reserved |
| `0x0003` | X-Wing (ML-KEM-768 + X25519 hybrid), `0x647a` | HKDF-SHA256, `0x0001` | ChaCha20-Poly1305, `0x0003` | 1,120 bytes | Reserved |

Envelope version 1 frames the encapsulated key as a fixed 32 bytes, so it can carry only suite `0x0001`. Envelope version 2 (#751) length-prefixes it, so any suite here fits.

### Envelope version 2

```text
SealedEnvelope v2 = version:u8 (2) | suite_id:u16 | enc_len:u16 | enc:[enc_len] | ciphertext
InnerPayload v2   = sender_id:[32] | sent_time:i64 | message_id:[16] | signer:TypedPublicKey | signature:TypedSignature | text
```

All integers are big-endian.
- **The header is bound.** `version`, `suite_id` and `enc_len` are the AEAD's associated data, so changing any of them fails authentication.
- **The suite is looked up by id.** The code finds it in `bingle_core::crypto::envelope_suite::Suites` and calls it; the framing doesn't depend on any suite. Adding a suite means a row above, an `EnvelopeSuite` implementation and a line in `Suites::new()`. A test adds a dummy suite with a 48-byte encapsulated key through `Suites::with` (only with the `test-hooks` feature), to show the framing needs no change. Production code never adds suites.
- **The sender and the signer.** `sender_id` is the sender's Algorand address, and `signer` is the key that signed. The signature covers the same canonical fields as version 1, `sender_id | recipient_id | sent_time | text`. It is checked with `verify_for_address` against the sender's address, so the signer may be a key the address is rekeyed to.
- **Readers.** A reader opens both versions with `EnvelopeReader`, until version 1's cut-off.

**A reader doesn't keep senders' rekey state yet.** `BingleAuthority::reading_envelopes` therefore accepts an address's own key while no snapshot of its rekey state is held. That is what version 1 trusts. Until readers keep that state (#794), it has two effects:
- a rekeyed sender's messages, signed with the key it was rekeyed to, are refused;
- a message signed with the sender's original key is still accepted after the sender has rekeyed away from it.

### Choosing the envelope format

A store-and-forward envelope is sealed while the recipient is offline, so there is no handshake to agree a format, as there is for a live session's Datagram TLS (DTLS). The keys the recipient has published say what it can read (issue #750):
- Suite `0x0001` seals to a key derived from the recipient's address, which every recipient has.
- A suite whose key can't be derived, such as X-Wing, seals to a key the recipient has published. A recipient that has published one has the app that reads that suite, so the key is its capability, and no separate record is kept. Keys are published in a Sidewinder key directory (#793).

A sender chooses with `bingle_core::crypto::format_choice`, a pure function of:
- the suites the recipient has published keys for;
- the sender's own preference order;
- the highest format it has used with that recipient, pinned in its state file by the recipient's address and never lowered;
- the deprecation policy (`format_standing`, [deprecation_policy.md](deprecation_policy.md));
- new formats' start dates (`may_start`): a format an older reader can't read is initiated only from its start date.

The outcomes:
- **A format to use:** the best format the recipient reads, not below the pin, that may be initiated now.
- **Wait:** when the recipient's published keys can't be read now, the sender uses only a pinned format that needs no published key; otherwise the message waits.
- **Needs update:** when nothing the recipient reads may be sent, the recipient needs to update, and no weaker message is sent.

This build prefers envelope version 2 with suite `0x0001`, which needs no published key, but no start date is set for it yet. So, until a release sets one, every recipient gets envelope version 1.

### Envelopes a reader can't read yet

A Mailbox read removes the message from the node. So a reader that meets an envelope in a newer version it doesn't know keeps the envelope in its state file instead of dropping it, and opens it at a later poll once an update can read it. A sender can therefore use a new format as soon as the recipient can read it, with nothing lost by a recipient that hasn't updated yet. Clients from before this change drop such envelopes; the cut-offs cover them.

The version byte isn't authenticated, and the sender is inside the part the reader can't open, so anyone can post an envelope no update will ever read. Kept envelopes are limited, and no per-sender limit is possible:
- only a version up to four past the reader's own is kept, and at most 16 KiB; an unknown suite in version 1 is never kept, since version 1 carries only suite `0x0001`;
- at most 200 are kept, dropping the oldest;
- each is dropped 60 days (the stop-accepting period) after it was first kept. A retry keeps that time.

## Formats that fix their algorithms by version

These formats name no algorithm. Their version fixes the algorithms, and a new algorithm means a new version.

| Format | Version | Algorithms |
|---|---|---|
| Store-and-forward envelope version 1, inner signature (`sealed_envelope`) | `ENVELOPE_V1` | Ed25519 inner signature; the sender id is the Ed25519 key. Version 2 carries a typed key and signature, and names its suite ([Envelope version 2](#envelope-version-2)) |
| Sealed state file (`blockchain_account_vault` `sealed_store`) | `SEALED_STORE_VERSION` 1 | AES-256-GCM payload, HKDF-SHA256 key derivation, HMAC-SHA256 over the header. Each slot names its backend |
| Relay IPv6 endpoint record (`relay_endpoint6`) | `ENDPOINT6_VERSION` `0x81` | Ed25519. A later version carries a scheme id (#752) |
| Keychain records (`bingle_local` `api::keychain::record`) | `RECORD_VERSION` | No cryptography: the Keychain protects the item |
| Datagram TLS (DTLS) cookies (`dtls_cookie`) | none | HMAC-SHA256 under a per-instance random key. Only the instance that made a cookie checks it, so no other reader depends on the algorithm |

Until #752, the live message signature, the distributed database (DDB) advert and relay signatures and the notify envelope have no version or identifier: absent means Ed25519.

## Rules

- A reader that meets an identifier or version it doesn't know refuses the record with an explicit error. It never falls back to another algorithm.
- Readers keep reading every version still in use. A version or identifier stops being initiated, then accepted, only at the cut-offs in [deprecation_policy.md](deprecation_policy.md). A new version an older reader can't read is initiated only from its start date there.
- Adding an algorithm means a row here and an implementation. It doesn't change any format that already carries an identifier. A signature scheme's implementation goes in the shared `blockchain_address_auth` crate, so Bingle, Sidewinder and the relays all verify it; an envelope suite's goes in `bingle_core`.
- Code reads typed keys and signatures through `Schemes` (`Schemes::new()` in production). A test registers a dummy scheme with it (the shared crate's test-only `test-support` feature) to show the code handles a new scheme with no other change. Production code never registers schemes.
- Senders choose the format and algorithm from what the recipient can read, never lower than they have used with that recipient before ([Choosing the envelope format](#choosing-the-envelope-format)). A live session agrees its suite in the DTLS handshake.
