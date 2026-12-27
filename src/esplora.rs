use anyhow::Result;
use std::{str::FromStr, collections::{HashMap, HashSet, hash_map::Entry}};
use bitcoin::{Address, Network, bip32::{Xpub, DerivationPath, ChildNumber}, secp256k1::{Secp256k1, self}, base58, Script, ScriptBuf};
use chrono::DateTime;
use esplora_client::{Builder, Tx};
use esplora_client::r#async::AsyncClient;

use crate::{
    base::{Transaction, Amount},
    bitcoin_descriptor::parse_descriptors,
    LoadFuture, TransactionSource,
};
use linkme::distributed_slice;

pub(crate) fn async_esplora_client() -> Result<AsyncClient, esplora_client::Error> {
    let builder = Builder::new("https://blockstream.info/api");
    builder.build_async()
}

pub(crate) async fn address_transactions(
    client: &AsyncClient,
    addresses: &Vec<String>,
) -> Result<Vec<Transaction>> {
    let mut pub_keys = HashSet::new();
    let mut address_transactions: HashMap<Address, Result<Vec<Tx>>> = HashMap::new();

    for address in addresses {
        let address = Address::from_str(address)?.require_network(Network::Bitcoin)?;
        pub_keys.insert(address.script_pubkey());

        match address_transactions.entry(address) {
            Entry::Occupied(_) => {}
            Entry::Vacant(e) => {
                let value = address_txs(client, e.key()).await;
                e.insert(value);
            }
        };
    }

    Ok(process_transactions(address_transactions, pub_keys))
}

pub(crate) async fn descriptor_transactions(
    client: &AsyncClient,
    descriptors: &[String],
) -> Result<Vec<Transaction>> {
    let scripts = parse_descriptors(descriptors)?;
    let mut pub_keys = HashSet::with_capacity(scripts.len());
    let mut script_transactions: HashMap<ScriptBuf, Result<Vec<Tx>>> = HashMap::new();

    for script in scripts {
        pub_keys.insert(script.clone());

        match script_transactions.entry(script) {
            Entry::Occupied(_) => {}
            Entry::Vacant(e) => {
                let value = script_txs(client, e.key().as_script()).await;
                e.insert(value);
            }
        };
    }

    Ok(process_script_transactions(script_transactions, pub_keys))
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

async fn address_txs(
    client: &AsyncClient,
    address: &Address,
) -> Result<Vec<Tx>> {
    let script_pubkey = address.script_pubkey();
    script_txs(client, script_pubkey.as_script()).await
}

async fn script_txs(
    client: &AsyncClient,
    script: &Script,
) -> Result<Vec<Tx>> {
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
                let value = address_txs(client, e.key()).await;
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

    Ok(process_transactions(address_transactions, pub_keys))
}

fn split_whitespace_owned(value: &str) -> Vec<String> {
    value.split_ascii_whitespace().map(|item| item.to_owned()).collect()
}

pub(crate) fn load_bitcoin_addresses_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client().unwrap();
        address_transactions(&esplora_client, &split_whitespace_owned(&source_path)).await
    })
}

pub(crate) fn load_bitcoin_xpubs_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client().unwrap();
        xpub_addresses_transactions(&esplora_client, &split_whitespace_owned(&source_path)).await
    })
}

pub(crate) fn load_bitcoin_descriptors_async(source_path: String) -> LoadFuture {
    Box::pin(async move {
        let esplora_client = async_esplora_client()?;
        descriptor_transactions(&esplora_client, &split_whitespace_owned(&source_path)).await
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
static BITCOIN_DESCRIPTORS: TransactionSource = TransactionSource {
    id: "BitcoinDescriptors",
    label: "Bitcoin Descriptor(s)",
    csv: &[],
    detect: None,
    load_sync: None,
    load_async: Some(load_bitcoin_descriptors_async),
};

// Converts the transactions, using a set of tx_hash to skip duplicates
fn process_transactions<K>(
    keyed_transactions: HashMap<K, Result<Vec<Tx>>>,
    pub_keys: HashSet<ScriptBuf>,
) -> Vec<Transaction> {
    let mut processed_txs = HashSet::new();
    let mut transactions = Vec::new();

    keyed_transactions.values().for_each(|txs| {
        if let Ok(txs) = txs {
            // iterate in reverse order to make the transactions somewhat chronological (at least per address...)
            txs.iter().rev().for_each(|tx| {
                if !processed_txs.contains(&tx.txid) {
                    processed_txs.insert(tx.txid);
                    transactions.push(tx_to_transaction(&pub_keys, tx));
                }
            })
        }
    });

    println!("processed {} unique transactions", processed_txs.len());
    transactions
}

fn process_script_transactions(
    script_transactions: HashMap<ScriptBuf, Result<Vec<Tx>>>,
    pub_keys: HashSet<ScriptBuf>,
) -> Vec<Transaction> {
    process_transactions(script_transactions, pub_keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Operation;

    fn sample_tx(txid: &str, vin_script_value: Option<(&str, u64)>, vouts: &[(&str, u64)], fee: u64, block_time: u64) -> Tx {
        let vin_json = match vin_script_value {
            Some((script_hex, value)) => serde_json::json!([{
                "txid": "0000000000000000000000000000000000000000000000000000000000000001",
                "vout": 0,
                "prevout": {
                    "scriptpubkey": script_hex,
                    "value": value
                },
                "scriptsig": "",
                "witness": [],
                "is_coinbase": false,
                "sequence": 4294967295u32
            }]),
            None => serde_json::json!([]),
        };
        let vout_json: Vec<serde_json::Value> = vouts
            .iter()
            .map(|(script_hex, value)| {
                serde_json::json!({
                    "scriptpubkey": script_hex,
                    "value": value
                })
            })
            .collect();

        let tx_json = serde_json::json!({
            "txid": txid,
            "version": 2,
            "locktime": 0,
            "vin": vin_json,
            "vout": vout_json,
            "size": 192,
            "weight": 500,
            "fee": fee,
            "status": {
                "confirmed": true,
                "block_height": 850000,
                "block_hash": "00000000000000000002a7c4c1e48d76c5a37902165a270156b7a8d72728a054",
                "block_time": block_time
            }
        });
        serde_json::from_value(tx_json).expect("valid esplora Tx fixture")
    }

    #[test]
    fn raw_nonstandard_script_receive_and_spend() {
        // Non-standard bare P2PK output script (has no conventional Bitcoin address)
        let p2pk_hex = "210279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798ac";
        let external_hex = "0014751e76e8199196d454941c45d1b3a323f1433bd6";

        let scripts = parse_descriptors(&[format!("raw({})", p2pk_hex)]).unwrap();
        let pub_keys: HashSet<ScriptBuf> = scripts.iter().cloned().collect();

        let rx_tx = sample_tx(
            "1111111111111111111111111111111111111111111111111111111111111111",
            Some((external_hex, 200_000)),
            &[(p2pk_hex, 150_000), (external_hex, 49_000)],
            1_000,
            1_720_000_000,
        );
        let spend_tx = sample_tx(
            "2222222222222222222222222222222222222222222222222222222222222222",
            Some((p2pk_hex, 150_000)),
            &[(external_hex, 148_500)],
            1_500,
            1_720_003_600,
        );

        let mut map = HashMap::new();
        map.insert(scripts[0].clone(), Ok(vec![spend_tx, rx_tx]));

        let txs = process_script_transactions(map, pub_keys);
        assert_eq!(txs.len(), 2);

        match &txs[0].operation {
            Operation::Receive(amount) => assert_eq!(*amount, Amount::from_satoshis(150_000)),
            other => panic!("expected Receive, got {:?}", other),
        }
        assert_eq!(txs[0].blockchain.as_deref(), Some("BTC"));

        match &txs[1].operation {
            Operation::Send(amount) => assert_eq!(*amount, Amount::from_satoshis(148_500)),
            other => panic!("expected Send, got {:?}", other),
        }
        assert_eq!(txs[1].fee, Some(Amount::from_satoshis(1_500)));
    }

    #[test]
    fn raw_scripts_deduplicate_shared_tx_and_self_transfer() {
        let script_a_hex = "deadbeef";
        let script_b_hex = "6a0474657374";

        // Repeat import of script_a (uppercase + checksummed) should deduplicate scripts
        let scripts = parse_descriptors(&[
            "raw(deadbeef)#89f8spxm".to_owned(),
            "raw(DEADBEEF)".to_owned(),
            format!("raw({})", script_b_hex),
        ])
        .unwrap();
        assert_eq!(scripts.len(), 2);

        let pub_keys: HashSet<ScriptBuf> = scripts.iter().cloned().collect();

        // Single transaction moving funds from script_a to script_b (matches both tracked scripts)
        let self_tx = sample_tx(
            "3333333333333333333333333333333333333333333333333333333333333333",
            Some((script_a_hex, 50_000)),
            &[(script_b_hex, 49_200)],
            800,
            1_720_010_000,
        );

        let mut map = HashMap::new();
        map.insert(scripts[0].clone(), Ok(vec![self_tx.clone()]));
        map.insert(scripts[1].clone(), Ok(vec![self_tx]));

        let txs = process_script_transactions(map, pub_keys);
        assert_eq!(txs.len(), 1, "shared transaction must only be counted once");
        match &txs[0].operation {
            Operation::Fee(amount) => assert_eq!(*amount, Amount::from_satoshis(800)),
            other => panic!("expected Fee for self-transfer, got {:?}", other),
        }
    }
}
