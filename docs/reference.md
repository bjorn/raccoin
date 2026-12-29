---
layout: page
title: Reference
permalink: /reference/
---

## Supported Import Formats

### CSV Formats

Raccoin can import CSV files exported from the following sources:

* [Alby](https://getalby.com/) (web wallet)
* [Alby Hub](https://albyhub.com/) (web wallet)
* [Binance](https://www.binance.com/) (exchange)
* [Bison](https://bisonapp.com/) (exchange)
* [Bitcoin Core](https://bitcoin.org/en/bitcoin-core/) (desktop wallet)
* [Bitcoin.de](https://www.bitcoin.de/de) (exchange)
* [Bitstamp](https://www.bitstamp.net/) (exchange)
* [Bittrex](https://bittrex.com/) (exchange) (order and transaction history for disabled accounts)
* [Blink](https://www.blink.sv/) (mobile wallet)
* [CryptoTaxCalculator](https://cryptotaxcalculator.io/) custom [CSV import
  format](https://help.cryptotaxcalculator.io/en/articles/5777675-advanced-manual-custom-csv-import)
* [Electrum](https://www.electrum.org/) (desktop wallet)
* [FTX](https://ftx.com/) (exchange)
* [Kraken](https://www.kraken.com/) (exchange)
* [Liquid](https://www.liquid.com/) (exchange)
* [Mycelium](https://wallet.mycelium.com/) (mobile wallet)
* [Peercoin](https://www.peercoin.net/wallet) (desktop wallet)
* [Phoenix](https://phoenix.acinq.co/) (mobile wallet)
* [Poloniex](https://poloniex.com/) (exchange)
* [Reddcoin](https://www.reddcoin.com/reddwallet/) (desktop wallet)
* [Trezor Suite](https://trezor.io/trezor-suite) (desktop and web wallet)
* [Wallet of Satoshi](https://walletofsatoshi.com/) (mobile wallet)
* [wave.space](https://www.wave.space/) (Bitcoin crypto card)

> Is your wallet or exchange missing? Feel free to [open an
> issue](https://github.com/bjorn/raccoin/issues) describing the contents of
> that file and its origins. It is usually very easy to add support for
> additional formats!

### Blockchains

Raccoin can also synchronize wallets from certain blockchains directly.
Supported are:

* [Bitcoin](https://bitcoin.org/) wallets (plain addresses, x/y/zpubs or public `rawtr` descriptors, using <https://blockstream.info/>)
* [Ethereum](https://ethereum.org/) wallets (using <https://etherscan.io/>)
* [Stellar](https://stellar.org/) accounts (using <https://horizon.stellar.org/>)

> As of Raccoin 0.2, adding these wallets required manually editing the portfolio JSON
> file since the UI for adding them still needed to be written. Also, Stellar and Ethereum wallets
> can no longer be synchronized since the APIs and protocols needed an update. To use these
> features, please install a [development snapshot](/snapshot/) of Raccoin.

#### Bitcoin synchronization

The Bitcoin HD wallet and `rawtr` sources check each branch until **20
consecutive unused addresses**. The HD wallet used to stop after 11 unused
addresses in total. Mempool activity resets the gap, but only confirmed
transactions are imported. A larger gap can hide later payments or change.
If a rescan misses a confirmed transaction or changes its net amount, Raccoin
keeps the old history. This includes transactions with no balance change:
they are saved for comparison but omitted from reports.
Check the gap and the chain before relying on a report.
If you find a chain reorganization or discover previously missed change,
back up your portfolio and verify the source in a fresh portfolio before
replacing it.

For all Bitcoin sources, include related addresses or branches in the same
source so transfers and change are counted together. Overlapping sources can
count transactions twice. For transactions that also spend inputs outside
the source, Raccoin now records the net balance change without assigning the
entire network fee to you. When a payment spends watched funds and has
mixed inputs or multiple external outputs, Raccoin matches exact transfers.
It can also match two non-overlapping sources that cover the entire payment
when the difference equals the network fee. If neither source gains funds
and their losses total the fee, each loss is recorded as a fee. Unmatched
amounts become separate buys and sells. Review these transactions before
using the report.

#### Taproot output keys

Choose **Wallets → Add Source → Taproot (rawtr)** to track a mainnet wallet
whose export contains [BIP 394](https://bips.dev/394/) `rawtr(KEY)` descriptors.
Paste one or more descriptors separated by spaces, add the source, then sync it.
If the export includes a `#checksum`, keep it so Raccoin can check for typos.

`rawtr` takes the **final output key**. Do not change `tr(...)` to `rawtr(...)`:
that would track a different output. A `rawtr` descriptor alone cannot tell
you who controls the output or whether other spending paths exist.

* Use an x-only key, a compressed public key or a mainnet xpub. Never paste
  private keys. Key origins such as `[d34db33f/86h/0h/0h]` are allowed;
  steps after an xpub must be unhardened. This source accepts single-key
  descriptors only; `musig(...)` expressions are unsupported.
* For example, `rawtr(xpub.../<0;1>/*)` scans branches 0 and 1 independently.
  Replace `xpub...` with the full extended public key from your export.
  Without `/*`, each branch is checked once.

Raccoin stores these public descriptors in the portfolio file. Syncing sends
individual script hashes to Blockstream, which can associate the lookups with
each other and your IP address.

### JSON Format

> There is currently no way to import transactions exported to JSON from the UI,
> but you can add them by manually adding a snippet to the portfolio JSON file,
> similar to above:
> ```json
> "sources": [
>   {
>     "source_type": "Json",
>     "path": "relative/path/to/transactions.json",
>     "enabled": true
>   }
> ]
> ```
>
> Raccoin also supports the JSON format which can be exported from [Trezor
> Suite](https://docs.trezor.io/trezor-suite/features/transactions/export.html).
> In this case, set `source_type` to `TrezorJson`.

## Supported Export Formats

To export transactions, click either the "Export (JSON)" or "Export (CSV)"
button on the Transactions page. This will currently export _all transactions_
from enabled wallets / sources, regardless of any active filter.

### Export as JSON

The JSON format is a custom format used by Raccoin, which can also serve as an
input format (see above).

### Export as CSV

Currently when exporting transactions as CSV, they are exported in the [custom
CSV import
format](https://help.cryptotaxcalculator.io/en/articles/5777675-advanced-manual-custom-csv-import)
used by [CryptoTaxCalculator](https://cryptotaxcalculator.io/).

> Feel free to [open an issue](https://github.com/bjorn/raccoin/issues) when you
> have the need to export to any other format!
