use anyhow::Result;
use std::{str::FromStr, collections::{HashMap, HashSet, hash_map::Entry}};
use bitcoin::{Address, Network, bip32::{Xpub, DerivationPath, ChildNumber}, secp256k1::{Secp256k1, self}, base58, ScriptBuf};
use chrono::DateTime;
use esplora_client::{Builder, Tx};
use esplora_client::r#async::AsyncClient;

use crate::{base::{Transaction, Amount}, LoadFuture, TransactionSource};
use linkme::distributed_slice;

pub(crate) fn async_esplora_client() -> Result<AsyncClient, esplora_client::Error> {
    let builder = Builder::new("https://blockstream.info/api");
    builder.build_async()
}

/// A bare multisig output has no Bitcoin address. Use scripts as the common
/// representation so the same history and accounting code handles both kinds.
pub(crate) fn bitcoin_scripts(input: &str) -> Result<HashSet<ScriptBuf>> {
    let mut scripts = HashSet::new();
    for item in input.split_ascii_whitespace() {
        let script = if item.starts_with("multi(") {
            // Only literal public keys. The parser checks the threshold, the
            // three-key limit for bare multi, and the optional BIP 380 checksum.
            let descriptor = item
                .parse::<miniscript::Descriptor<bitcoin::PublicKey>>()
                .map_err(|_| {
                    anyhow::anyhow!("Invalid multi(...) descriptor. Check the threshold, public keys (up to three) and checksum.")
                })?;
            descriptor.script_pubkey()
        } else {
            Address::from_str(item)
                .ok()
                .and_then(|address| address.require_network(Network::Bitcoin).ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("Expected a mainnet Bitcoin address or multi(...) with public keys.")
                })?;
                .script_pubkey()
        };
        scripts.insert(script);
    }
    anyhow::ensure!(!scripts.is_empty(), "Enter a Bitcoin address or multi(...).");
    Ok(scripts)
}

fn tx_to_transaction(
    addresses: &HashSet<ScriptBuf>,
    tx: &Tx
) -> Transaction {
    // let total_in: u64 = tx.vin.iter().filter_map(|vin| { vin.prevout.as_ref().map(|o| o.value) }).sum();
    // let total_out: u64 = tx.vout.iter().map(|vout| { vout.value }).sum();

    // if total_in - total_out != tx.fee {
    //     println!("total_in - total_out != tx.fee, tx id: {}", tx.txid);
    // }

    // calculate the total of inputs from known addresses (spent amount)
    let own_in: u64 = tx.vin.iter().filter_map(|vin| {
        if let Some(prevout) = &vin.prevout {
            if addresses.contains(&prevout.scriptpubkey) {
                return Some(prevout.value);
            }
        }
        None
    }).sum();

    // if any input is from this wallet, all of them should be from this wallet
    // if own_in > 0 && own_in != total_in {
    //     println!("all inputs should be from this wallet, or none, otherwise we're probably missing an address, tx id: {}", tx.txid);
    // }

    // calculate the total of outputs to known addresses (change or received amount)
    let own_out: u64 = tx.vout.iter().filter_map(|vout| {
        if addresses.contains(&vout.scriptpubkey) {
            return Some(vout.value);
        }
        None
    }).sum();


    // determine timestamp
    let timestamp = tx.status.block_time.unwrap_or_default();
    let naive_utc = DateTime::from_timestamp(timestamp as i64, 0).unwrap().naive_utc();

    // determine if send or receive, and convert Satoshi to BTC
    let mut transaction = if own_in > own_out {
        let spent_amount = own_in - own_out - tx.fee;
        if spent_amount > 0 {
            let mut transaction = Transaction::send(naive_utc, Amount::from_satoshis(spent_amount));
            transaction.fee = Some(Amount::from_satoshis(tx.fee));
            transaction
        } else {
            Transaction::fee(naive_utc, Amount::from_satoshis(tx.fee))
        }
    } else {
        let received_amount = own_out - own_in;
        Transaction::receive(naive_utc, Amount::from_satoshis(received_amount))
    };

    transaction.tx_hash = Some(tx.txid.to_string());
    transaction.blockchain = Some("BTC".to_owned());

    transaction
}

async fn script_txs(client: &AsyncClient, script: &bitcoin::Script) -> Result<Vec<Tx>> {
    let mut txs = client.scripthash_txs(script, None).await?;

    // we may get up to 50 unconfirmed transactions, so filter them
    txs.retain(|tx| tx.status.confirmed);

    // repeat the request until we have all transactions
    if txs.len() == 25 {
        loop {
            let mut more_txs = client.scripthash_txs(script, Some(txs.last().unwrap().txid)).await?;
            let n = more_txs.len();
            txs.append(&mut more_txs);
            if n < 25 {
                break;
            }
        }
    }

    Ok(txs)
}

#[derive(Debug, Clone, Copy)]
enum AddressType {
    P2PKH,          // Legacy
    P2SHWPKH,       // Legacy Segwit
    P2WPKH,         // Segwit
}

async fn scan_children<C: secp256k1::Verification>(
    client: &AsyncClient,
    address_transactions: &mut HashMap<Address, Result<Vec<Tx>>>,
    secp: &Secp256k1<C>,
    xpub_key: &Xpub,
    derivation_path: &DerivationPath,
    address_type: AddressType
) -> Result<()> {
    let mut iter = derivation_path.normal_children();
    let mut empty_addresses = 0;

    for child in iter.by_ref() {
        let key = xpub_key.derive_pub(secp, &child)?.to_pub();
        let address = match address_type {
            AddressType::P2PKH => Address::p2pkh(&key, Network::Bitcoin),
            AddressType::P2SHWPKH => Address::p2shwpkh(&key, Network::Bitcoin),
            AddressType::P2WPKH => Address::p2wpkh(&key, Network::Bitcoin),
        };

        println!("  checking address {}: {}", child, address);

        let txs = match address_transactions.entry(address) {
            Entry::Occupied(e) => {
                e.into_mut()
            }
            Entry::Vacant(e) => {
                let value = script_txs(client, &e.key().script_pubkey()).await;
                e.insert(value)
            }
        };

        println!("   transaction count: {}", txs.as_ref().map(Vec::len).unwrap_or_default());

        if !txs.as_ref().is_ok_and(|txs| { !txs.is_empty() }) {
            empty_addresses += 1;
            if empty_addresses > 10 {
                break;
            }
        }
    }

    Ok(())
}

async fn xpub_addresses_and_txs<C: secp256k1::Verification>(
    client: &AsyncClient,
    secp: &Secp256k1<C>,
    xpub: &str,
    address_transactions: &mut HashMap<Address, Result<Vec<Tx>>>,
) -> Result<()> {
    let mut xpub_data = base58::decode_check(xpub)?;

    // replace the version bytes with 0488b21e, this way we can support ypub and zpub
    xpub_data[0..4].copy_from_slice(&[0x04, 0x88, 0xb2, 0x1e]);

    let xpub_key = Xpub::decode(&xpub_data)?;
    let xpub_prefix = xpub.split_at(4).0;
    let address_type = match xpub_prefix {
        "xpub" => AddressType::P2PKH,
        "ypub" => AddressType::P2SHWPKH,
        "zpub" => AddressType::P2WPKH,
        _ => panic!("unsupported xpub prefix {}", xpub_prefix), // todo: return error instead
    };

    println!("iterating addresses from xpub {}", xpub);

    println!(" receive addresses:");

    let receive_path = DerivationPath::master().child(ChildNumber::Normal { index: 0 });
    scan_children(client, address_transactions, secp, &xpub_key, &receive_path, address_type).await?;

    println!(" change addresses:");

    let change_path = DerivationPath::master().child(ChildNumber::Normal { index: 1 });
    scan_children(client, address_transactions, secp, &xpub_key, &change_path, address_type).await?;

    Ok(())
}

pub(crate) async fn xpub_addresses_transactions(
    client: &AsyncClient,
    xpubs: &Vec<String>,
) -> Result<Vec<Transaction>> {
    let secp = Secp256k1::new();

    // Collect all relevant transactions in a map from Address -> Vec<Tx>
    let mut address_transactions: HashMap<Address, Result<Vec<Tx>>> = HashMap::new();

    // todo: do in parallel
    for xpub in xpubs {
        xpub_addresses_and_txs(client, &secp, xpub, &mut address_transactions).await?;
    }

    let mut pub_keys = HashSet::new();
    pub_keys.extend(address_transactions.iter().filter_map(|(address, txs)| {
        match txs {
            Ok(txs) if !txs.is_empty() => Some(address.script_pubkey()),
            _ => None,
        }
    }));

    println!("collected {} active addresses (scanned {})", pub_keys.len(), address_transactions.len());

    let histories = address_transactions.into_values().filter_map(|result| result.ok());
    Ok(process_transactions(histories, &pub_keys))
}

fn split_whitespace_owned(value: &str) -> Vec<String> {
    value.split_ascii_whitespace().map(|item| item.to_owned()).collect()
}

pub(crate) fn load_bitcoin_addresses_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let scripts = bitcoin_scripts(&source_path)?;
        let client = async_esplora_client()?;
        let mut histories = Vec::with_capacity(scripts.len());
        for script in &scripts {
            histories.push(script_txs(&client, script).await?);
        }
        Ok(process_transactions(histories, &scripts))
    })
}

pub(crate) fn load_bitcoin_xpubs_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client().unwrap();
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

// A transaction may touch multiple watched scripts. Account for it once,
// using the complete set of scripts to identify change.
fn process_transactions(
    histories: impl IntoIterator<Item = Vec<Tx>>,
    scripts: &HashSet<ScriptBuf>,
) -> Vec<Transaction> {
    let mut seen = HashSet::new();
    let mut transactions = Vec::new();
    for history in histories {
        for tx in history.iter().rev() {
            if seen.insert(tx.txid) {
                transactions.push(tx_to_transaction(scripts, tx));
            }
        }
    }
    transactions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Operation;
    use serde_json::json;

    // BIP 383, public-key test vector with both SEC encodings.
    const A: &str = "03a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd";
    const B: &str = "04a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd5b8dec5235a0fa8722476c7709c02559e3aa73aa03918ba2d492eea75abea235";
    const SCRIPT: &str = concat!(
        "512103a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd",
        "4104a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd",
        "5b8dec5235a0fa8722476c7709c02559e3aa73aa03918ba2d492eea75abea23552ae"
    );

    #[test]
    fn bare_multi_preserves_key_order_and_checks_checksum() {
        let input = format!("multi(1,{A},{B})");
        let scripts = bitcoin_scripts(&input).unwrap();
        assert!(scripts.contains(&ScriptBuf::from_hex(SCRIPT).unwrap()));
        let reversed = bitcoin_scripts(&format!("multi(1,{B},{A})")).unwrap();
        assert!(scripts.is_disjoint(&reversed));

        let checked = input.parse::<miniscript::Descriptor<bitcoin::PublicKey>>().unwrap().to_string();
        assert!(checked.contains('#'));
        assert_eq!(bitcoin_scripts(&checked).unwrap(), scripts);
        assert!(bitcoin_scripts(&format!("{input}#aaaaaaaa")).is_err());
    }

    #[test]
    fn bare_multi_validates_the_whole_source() {
        let address = "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa";
        let input = format!("{address} multi(2,{A},{B}) {address} multi(2,{A},{B})");
        assert_eq!(bitcoin_scripts(&input).unwrap().len(), 2);
        for bad in [
            String::new(),
            format!("multi(0,{A})"),
            format!("multi(2,{A})"),
            format!("multi(1,{A},{B},{A},{B})"),
            format!("wsh(multi(1,{A}))"),
            format!("multi(1,{A})#bad"),
            format!("{address} multi(1,secret-marker)"),
            "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn".to_owned(),
        ] {
            let error = bitcoin_scripts(&bad).unwrap_err();
            assert!(!error.to_string().contains("secret-marker"));
        }
    }

    #[test]
    fn bare_multi_history_counts_only_matching_outputs_and_spends_once() {
        let scripts = bitcoin_scripts(&format!("multi(1,{A},{B})")).unwrap();
        let other = format!("5141{B}21{A}52ae");
        let receive = json!({
            "txid": "01".repeat(32), "version": 2, "locktime": 0,
            "size": 300, "weight": 1200, "fee": 500,
            "status": {"confirmed": true, "block_time": 1700000000},
            "vin": [{
                "txid": "00".repeat(32), "vout": 0, "is_coinbase": false,
                "scriptsig": "", "witness": [], "sequence": 1,
                "prevout": {"value": 60500, "scriptpubkey": "51"}
            }],
            "vout": [
                {"value": 50000, "scriptpubkey": SCRIPT},
                {"value": 10000, "scriptpubkey": other}
            ]
        });
        let mut spend = receive.clone();
        spend["txid"] = json!("02".repeat(32));
        spend["vin"][0]["txid"] = receive["txid"].clone();
        spend["vin"][0]["prevout"] = receive["vout"][0].clone();
        spend["status"]["block_time"] = json!(1700000600);
        spend["vout"] = json!([
            {"value": 48500, "scriptpubkey": "51"},
            {"value": 1000, "scriptpubkey": SCRIPT}
        ]);

        let history: Vec<Tx> = serde_json::from_value(json!([spend, receive])).unwrap();
        let rows = process_transactions([history.clone(), history], &scripts);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].operation, Operation::Receive(Amount::from_satoshis(50_000)));
        assert_eq!(rows[1].operation, Operation::Send(Amount::from_satoshis(48_500)));
        assert_eq!(rows[1].fee, Some(Amount::from_satoshis(500)));
    }
}
