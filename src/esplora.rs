use anyhow::{anyhow, ensure, Context, Result};
use std::{str::FromStr, collections::{BTreeMap, HashSet, btree_map::Entry}};
use bitcoin::{Address, Network, bip32::{Xpub, DerivationPath, ChildNumber}, secp256k1::{Secp256k1, self}, base58, ScriptBuf};
use bitcoin::{key::TweakedPublicKey, NetworkKind};
use chrono::DateTime;
use esplora_client::{Builder, Tx};
use esplora_client::r#async::AsyncClient;

use crate::{base::{Transaction, Amount, BitcoinShare}, LoadFuture, TransactionSource};
use linkme::distributed_slice;
use miniscript::{descriptor::{checksum, DescriptorPublicKey}, MiniscriptKey};

// Stable address order breaks ties when transactions share a block timestamp.
type History = BTreeMap<Address, Vec<Tx>>;

pub(crate) fn async_esplora_client() -> Result<AsyncClient, esplora_client::Error> {
    let builder = Builder::new("https://blockstream.info/api");
    builder.build_async()
}

pub(crate) async fn address_transactions(
    client: &AsyncClient,
    addresses: &[String],
) -> Result<Vec<Transaction>> {
    let mut history = History::new();

    for address in addresses {
        let address = Address::from_str(address)?.require_network(Network::Bitcoin)?;
        if let Entry::Vacant(e) = history.entry(address) {
            let txs = address_txs(client, e.key()).await?;
            e.insert(txs);
        }
    }

    process_transactions(history)
}

fn tx_to_transaction(
    addresses: &HashSet<ScriptBuf>,
    tx: &Tx,
) -> Result<Transaction> {
    let mut own_in = 0u64;
    let mut watched = Vec::with_capacity(tx.vin.len() + tx.vout.len());
    for vin in &tx.vin {
        if vin.is_coinbase {
            watched.push(false);
            continue;
        }
        let prevout = vin.prevout.as_ref().context("Missing previous output")?;
        let owned = addresses.contains(&prevout.scriptpubkey);
        watched.push(owned);
        if owned {
            own_in = own_in.checked_add(prevout.value).context("Invalid input total")?;
        }
    }
    let all_inputs_owned = !watched.contains(&false);
    let mut own_out = 0u64;
    let mut external_outputs = 0;
    for out in tx.vout.iter().filter(|out| out.value > 0) {
        let owned = addresses.contains(&out.scriptpubkey);
        watched.push(owned);
        if owned {
            own_out = own_out.checked_add(out.value).context("Invalid output total")?;
        } else {
            external_outputs += 1;
        }
    }
    let limit = bitcoin::Amount::MAX_MONEY.to_sat();
    ensure!(own_in <= limit && own_out <= limit && tx.fee <= limit, "Invalid Bitcoin amount");

    let timestamp = tx.status.block_time.context("Missing confirmation time")?;
    let naive_utc = DateTime::from_timestamp(timestamp.try_into()?, 0)
        .context("Invalid confirmation time")?.naive_utc();

    // With other participants' inputs the wallet's share of the fee is unknown.
    let mut transaction = if own_in > own_out {
        let fee = if all_inputs_owned { tx.fee } else { 0 };
        let spent_amount = (own_in - own_out).checked_sub(fee).context("Invalid transaction fee")?;
        if spent_amount > 0 {
            let mut transaction = Transaction::send(naive_utc, Amount::from_satoshis(spent_amount));
            if fee > 0 {
                transaction.fee = Some(Amount::from_satoshis(fee));
            }
            transaction
        } else {
            Transaction::fee(naive_utc, Amount::from_satoshis(fee))
        }
    } else {
        // Cache zero deltas too: a shorter rescan could otherwise turn change into a send.
        let received_amount = own_out - own_in;
        Transaction::receive(naive_utc, Amount::from_satoshis(received_amount))
    };

    if own_in > 0 && (!all_inputs_owned || external_outputs > 1) {
        transaction.bitcoin_share = Some(BitcoinShare { watched, fee_sats: tx.fee });
    }
    transaction.tx_hash = Some(tx.txid.to_string());
    transaction.blockchain = Some("BTC".to_owned());

    Ok(transaction)
}

async fn address_txs(
    client: &AsyncClient,
    address: &Address,
) -> Result<Vec<Tx>> {
    let script_pubkey = address.script_pubkey();
    let script = script_pubkey.as_script();

    // Both the request URL and the response body can reveal the watched script.
    let history_error = |error| match error {
        esplora_client::Error::HttpResponse { status, .. } =>
            anyhow!("Could not fetch Bitcoin history from Esplora (HTTP {status})."),
        _ => anyhow!("Could not fetch Bitcoin history from Esplora."),
    };
    let mut txs = client.scripthash_txs(script, None).await.map_err(history_error)?;

    // Mempool activity counts toward discovery, but only confirmed entries count toward a page.
    let mut cursor = txs.iter().filter(|tx| tx.status.confirmed).nth(24).map(|tx| tx.txid);
    let mut seen = HashSet::new();
    while let Some(last) = cursor {
        ensure!(seen.insert(last), "Esplora returned the same page twice.");
        let more = client.scripthash_txs(script, Some(last)).await.map_err(history_error)?;
        cursor = more.get(24).map(|tx| tx.txid);
        txs.extend(more);
    }

    Ok(txs)
}

#[derive(Debug, Clone, Copy)]
enum AddressType {
    P2PKH,          // Legacy
    P2SHWPKH,       // Legacy Segwit
    P2WPKH,         // Segwit
}

async fn scan_branch(
    client: &AsyncClient,
    history: &mut History,
    addresses: impl Iterator<Item = Result<Address>>,
) -> Result<()> {
    const GAP_LIMIT: usize = 20;
    let mut unused = 0;
    for address in addresses {
        let txs = match history.entry(address?) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let txs = address_txs(client, e.key()).await?;
                e.insert(txs)
            }
        };

        unused = if txs.is_empty() { unused + 1 } else { 0 };
        if unused == GAP_LIMIT {
            break;
        }
    }

    Ok(())
}

async fn xpub_addresses_and_txs<C: secp256k1::Verification>(
    client: &AsyncClient,
    secp: &Secp256k1<C>,
    xpub: &str,
    history: &mut History,
) -> Result<()> {
    let mut xpub_data = base58::decode_check(xpub)?;
    ensure!(xpub_data.len() == 78, "Invalid extended public key length.");

    // replace the version bytes with 0488b21e, this way we can support ypub and zpub
    xpub_data[0..4].copy_from_slice(&[0x04, 0x88, 0xb2, 0x1e]);

    let xpub_key = Xpub::decode(&xpub_data)?;
    let xpub_prefix = xpub.split_at(4).0;
    let address_type = match xpub_prefix {
        "xpub" => AddressType::P2PKH,
        "ypub" => AddressType::P2SHWPKH,
        "zpub" => AddressType::P2WPKH,
        _ => return Err(anyhow!("Expected a mainnet xpub, ypub or zpub.")),
    };

    for index in [0, 1] {
        let path = DerivationPath::master().child(ChildNumber::Normal { index });
        let addresses = path.normal_children().map(|child| {
            let key = xpub_key.derive_pub(secp, &child)?.to_pub();
            Ok(match address_type {
                AddressType::P2PKH => Address::p2pkh(key, Network::Bitcoin),
                AddressType::P2SHWPKH => Address::p2shwpkh(&key, Network::Bitcoin),
                AddressType::P2WPKH => Address::p2wpkh(&key, Network::Bitcoin),
            })
        });
        scan_branch(client, history, addresses).await?;
    }

    Ok(())
}

pub(crate) async fn xpub_addresses_transactions(
    client: &AsyncClient,
    xpubs: &[String],
) -> Result<Vec<Transaction>> {
    let secp = Secp256k1::new();

    let mut history = History::new();
    for xpub in xpubs {
        xpub_addresses_and_txs(client, &secp, xpub, &mut history).await?;
    }

    process_transactions(history)
}

pub(crate) fn rawtr_keys(input: &str) -> Result<Vec<DescriptorPublicKey>> {
    let mut keys = Vec::new();
    for descriptor in input.split_ascii_whitespace() {
        let body = checksum::verify_checksum(descriptor)
            .map_err(|_| anyhow!("Invalid descriptor checksum or character."))?;
        let key = body.strip_prefix("rawtr(").and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| anyhow!("Expected rawtr(KEY) with a public Taproot output key."))?
            .parse::<DescriptorPublicKey>()
            .map_err(|_| anyhow!("Expected an x-only key, compressed public key or xpub."))?;
        ensure!(!key.is_uncompressed(), "rawtr does not accept uncompressed public keys.");
        ensure!(key.xkey_network() != Some(NetworkKind::Test), "Expected a mainnet xpub.");
        for branch in key.into_single_keys() {
            branch.clone().at_derivation_index(0)
                .map_err(|_| anyhow!("Use an unhardened path within the xpub's depth limit."))?;
            keys.push(branch);
        }
    }
    ensure!(!keys.is_empty(), "Enter at least one rawtr descriptor.");
    Ok(keys)
}

fn rawtr_address<C: secp256k1::Verification>(
    secp: &Secp256k1<C>,
    key: &DescriptorPublicKey,
    index: u32,
) -> Result<Address> {
    let public = key.clone().at_derivation_index(index)?.derive_public_key(secp);
    // BIP 394 supplies the final output key. Applying the tr() tweak would track a different script.
    let output = TweakedPublicKey::dangerous_assume_tweaked(public.into());
    Ok(Address::p2tr_tweaked(output, Network::Bitcoin))
}

async fn rawtr_transactions(client: &AsyncClient, input: &str) -> Result<Vec<Transaction>> {
    let secp = Secp256k1::verification_only();
    let mut history = History::new();
    for key in rawtr_keys(input)? {
        let end = if key.has_wildcard() { 1 << 31 } else { 1 };
        let addresses = (0..end).map(|index| rawtr_address(&secp, &key, index));
        scan_branch(client, &mut history, addresses).await?;
    }
    process_transactions(history)
}

fn split_whitespace_owned(value: &str) -> Vec<String> {
    value.split_ascii_whitespace().map(|item| item.to_owned()).collect()
}

pub(crate) fn load_bitcoin_addresses_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client()?;
        address_transactions(&esplora_client, &split_whitespace_owned(&source_path)).await
    })
}

pub(crate) fn load_bitcoin_xpubs_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client()?;
        xpub_addresses_transactions(&esplora_client, &split_whitespace_owned(&source_path)).await
    })
}

#[distributed_slice(crate::TRANSACTION_SOURCES)]
static BITCOIN_ADDRESSES: TransactionSource = TransactionSource {
    id: "BitcoinAddresses",
    label: "Bitcoin Address(es)",
    csv: &[],
    detect: None,
    load_sync: None,
    load_async: Some(load_bitcoin_addresses_async),
};

#[distributed_slice(crate::TRANSACTION_SOURCES)]
static BITCOIN_XPUBS: TransactionSource = TransactionSource {
    id: "BitcoinXpubs",
    label: "Bitcoin HD Wallet(s)",
    csv: &[],
    detect: None,
    load_sync: None,
    load_async: Some(load_bitcoin_xpubs_async),
};

#[distributed_slice(crate::TRANSACTION_SOURCES)]
static BITCOIN_RAWTR: TransactionSource = TransactionSource {
    id: "BitcoinRawTr",
    label: "Taproot (rawtr)",
    csv: &[],
    detect: None,
    load_sync: None,
    load_async: Some(|input| Box::pin(async move {
        rawtr_transactions(&async_esplora_client()?, &input).await
    })),
};

// Converts the transactions, using a set of tx_hash to skip duplicates
fn process_transactions(history: History) -> Result<Vec<Transaction>> {
    let pub_keys = history.keys().map(Address::script_pubkey).collect();
    let mut processed_txs = HashSet::new();
    let mut transactions = Vec::new();

    for txs in history.values() {
        for tx in txs.iter().rev() {
            if tx.status.confirmed && processed_txs.insert(tx.txid) {
                transactions.push(tx_to_transaction(&pub_keys, tx)?);
            }
        }
    }

    println!("processed {} unique transactions", processed_txs.len());
    Ok(transactions)
}

#[cfg(test)]
mod tests;
