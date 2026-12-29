# Bitcoin output descriptors

Raccoin can scan the Bitcoin blockchain for transactions described by a
`combo(...)` output descriptor ([BIP 384](https://github.com/bitcoin/bips/blob/master/bip-0384.mediawiki)).

To add one, open a wallet, choose **Add Source**, and pick **Bitcoin Descriptor(s)**
under Bitcoin. Several descriptors can be entered at once, separated by spaces.
Transactions are looked up through <https://blockstream.info/>.

## What `combo()` covers

A `combo()` descriptor takes one key and watches every script type that wallets
have traditionally made from that key:

* P2PK (bare public key)
* P2PKH (addresses starting with `1`)
* P2WPKH (addresses starting with `bc1q`), if the key is compressed
* P2SH-P2WPKH (addresses starting with `3`), if the key is compressed

An uncompressed public key only produces the P2PK and P2PKH scripts.

## Examples

```text
combo(03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd)
combo([01234567]xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL)
combo(xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL/0/*)
```

The optional `[...]` key origin is accepted and ignored. A descriptor may end
with a BIP 380 checksum (`#` followed by 8 characters). If a checksum is given,
it is checked and the descriptor is rejected when it does not match.

## Derivation and scanning

* An xpub can be followed by unhardened derivation steps, for example `/0/1`.
* A final `/*` scans the child keys in order, starting at index 0. Scanning stops
  after 20 child keys in a row have no transactions on any of their scripts.
  A wallet with a larger unused gap may have later transactions that are not found.
* To cover both receiving and change addresses, add both branches, for example
  `combo(xpub.../0/*)` and `combo(xpub.../1/*)`.
* Hardened derivation steps and hardened wildcards can't be derived from an xpub
  and are rejected.

A transaction that touches more than one of the watched scripts is only counted
once.

## Limitations

* Only `combo()` descriptors are supported for now. Other descriptor functions
  are rejected with an error.
* Only public keys are accepted. Private keys (WIF) and extended private keys
  (`xprv`) are rejected, so never paste those into Raccoin.
* Only `xpub` extended keys are supported, not `ypub` or `zpub`.
* Only confirmed transactions are imported, and only Bitcoin mainnet is used.
* The public Blockstream server sees the script hashes being queried.
