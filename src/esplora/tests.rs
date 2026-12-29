use super::*;
use crate::{base::Operation, Portfolio};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

// Public test vectors from https://bips.dev/394/
const KEY: &str = "a34b99f22c790c4e36b2b3c2c35a36db06226e41c692fc82b8b56ac1c540c5bd";
const OTHER: &str = "77aab6e066f8a7419c5ab714c12c67d25007ed55a43cadcacb4d7a970a093f11";
const XPUB: &str = "xpub6ERApfZwUNrhLCkDtcHTcxd75RbzS1ed54G1LkBUHQVHQKqhMkhgbmJbZRkrgZw4koxb5JaHWkY4ALHY2grBGRjaDMzQLcgJvLJuZZvRcEL";

fn script(key: &DescriptorPublicKey, index: u32) -> String {
    rawtr_address(&Secp256k1::verification_only(), key, index)
        .unwrap()
        .script_pubkey()
        .to_hex_string()
}

#[test]
fn rawtr_uses_the_output_key_without_another_tweak() {
    for prefix in ["", "02", "03"] {
        let keys = rawtr_keys(&format!("rawtr({prefix}{KEY})")).unwrap();
        assert_eq!(script(&keys[0], 0), format!("5120{KEY}"));
    }
}

#[test]
fn rawtr_derives_each_branch_and_preserves_fixed_paths() {
    let keys = rawtr_keys(&format!("rawtr([d34db33f/86h/0h/0h]{XPUB}/<0;1>/*)")).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(
        script(&keys[0], 0),
        "51208145454b87fc9ec3557478d6eadc2aea290b50f3c469b828abeb542ae8f8849d"
    );
    assert_eq!(
        script(&keys[0], 1),
        "5120377ad06450813b5f7e10bc94b8b662513398c2d83086f8e67349a00909a5a5a4"
    );
    assert_eq!(
        script(&keys[1], 0),
        "5120095e95d8c50ae3f3fea93fa8e983f710489f60ff681a658c06eba64622c824b1"
    );
    let fixed = rawtr_keys(&format!("rawtr({XPUB}/1/2)")).unwrap();
    assert!(!fixed[0].has_wildcard());
    assert_eq!(
        script(&fixed[0], 0),
        "5120cc9fd211dc0a1c8bb7a106ff831be0e253bc992f21d08fb8a6fd43fae51b9b89"
    );
}

#[test]
fn rawtr_verifies_supplied_checksums_before_import() {
    let body = format!("rawtr({KEY})");
    let mut engine = checksum::Engine::new();
    engine.input(&body).unwrap();
    let sum = engine.checksum();
    assert!(rawtr_keys(&format!("{body}#{sum}")).is_ok());
    assert!(rawtr_keys(&format!("rawtr({OTHER})#{sum}")).is_err());
    assert!(rawtr_keys(&format!("{body}#")).is_err());
}

#[test]
fn rawtr_rejects_bad_keys_or_paths_even_after_a_valid_descriptor() {
    let tpub = "tpubDBrgjcxBxnXyL575sHdkpKohWu5qHKoQ7TJXKNrYznh5fVEGBv89hA8ENW7A8MFVpFUSvgLqc4Nj1WZcpePX6rrxviVtPowvMuGF5rdT2Vi";
    assert!(rawtr_keys(" \t").is_err());
    for bad in [
        "rawtr()".into(),
        "rawtr(0000000000000000000000000000000000000000000000000000000000000005)".into(),
        "rawtr(L4rK1yDtCWekvXuE6oXD9jCYfFNV2cWRpVuPLBcCU2z8TrisoyY1)".into(),
        "rawtr(xprvA1RpRA33e1JQ7ifknakTFpgNXPmW2YvmhqLQYMmrj4xJXXWYpDPS3xz7iAxn8L39njGVyuoseXzU6rcxFLJ8HFsTjSyQbLYnMpCqE2VbFWc/0/*)".into(),
        format!("rawtr(04{KEY}5b8dec5235a0fa8722476c7709c02559e3aa73aa03918ba2d492eea75abea235)"),
        format!("tr({KEY})"),
        format!("sh(rawtr({KEY}))"),
        format!("rawtr(pk({KEY}))"),
        format!("rawtr(musig({XPUB},xpub68NZiKmJWnxxS6aaHmn81bvJeTESw724CRDs6HbuccFQN9Ku14VQrADWgqbhhTHBaohPX4CjNLf9fq9MYo6oDaPPLPxSb7gwQN3ih19Zm4Y)/0/*)"),
        format!("rawtr({KEY},{OTHER})"),
        format!("rawtr({tpub}/*)"),
        format!("rawtr({XPUB}/<0;1h>/*)"),
        format!("rawtr({XPUB}/0/*')"),
        format!("rawtr({XPUB}{}/*)", "/0".repeat(255)),
    ] {
        let err = rawtr_keys(&format!("rawtr({KEY}) {bad}")).unwrap_err();
        assert!(!err.to_string().contains(&bad));
    }
}

// Exercise the real Esplora client against an isolated, ordered set of replies.
async fn fixture(replies: Vec<Value>) -> (AsyncClient, JoinHandle<Vec<String>>) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let client = Builder::new(&url)
        .timeout(3)
        .max_retries(0)
        .build_async()
        .unwrap();
    let requests = tokio::spawn(async move {
        let mut paths = Vec::new();
        for reply in replies {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut lines = BufReader::new(&mut stream).lines();
            let request = lines.next_line().await.unwrap().unwrap();
            paths.push(request.split_whitespace().nth(1).unwrap().to_string());
            while let Some(line) = lines.next_line().await.unwrap() {
                if line.is_empty() {
                    break;
                }
            }
            let status = if reply.is_null() {
                "503 Unavailable"
            } else {
                "200 OK"
            };
            let body = reply.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
        paths
    });
    (client, requests)
}

async fn received(requests: JoinHandle<Vec<String>>) -> Vec<String> {
    tokio::time::timeout(Duration::from_secs(3), requests)
        .await
        .expect("missing Esplora requests")
        .unwrap()
}

fn tx(id: usize, confirmed: bool) -> Value {
    json!({
        "txid": format!("{id:064x}"), "version": 2, "locktime": 0,
        "vin": [input(&"a".repeat(64), 800)],
        "vout": [
            {"scriptpubkey": format!("5120{KEY}"), "value": 500},
            {"scriptpubkey": format!("5120{OTHER}"), "value": 200}
        ],
        "size": 135, "weight": 540, "fee": 100,
        "status": {"confirmed": confirmed, "block_time": 1700000000}
    })
}

#[tokio::test]
async fn duplicate_keys_and_shared_transactions_are_counted_once() {
    let (client, requests) = fixture(vec![json!([tx(1, true)]), json!([tx(1, true)])]).await;
    let input = format!("rawtr({KEY})\nrawtr(03{KEY}) rawtr({OTHER})");
    let result = rawtr_transactions(&client, &input).await.unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(
        result[0].operation,
        Operation::Receive(Amount::from_satoshis(700))
    );
    let paths = received(requests).await;
    assert_ne!(paths[0], paths[1]);
}

#[tokio::test]
async fn same_block_receipts_keep_a_stable_order_across_branches() {
    let mut first = tx(1, true);
    first["vout"][1]["scriptpubkey"] = json!(format!("5120{}", "b".repeat(64)));
    let mut second = tx(2, true);
    second["vout"][0]["scriptpubkey"] = json!(format!("5120{}", "c".repeat(64)));
    let (client, requests) = fixture(vec![
        json!([first]),
        json!([second]),
        json!([second]),
        json!([first]),
    ])
    .await;
    let a = rawtr_transactions(&client, &format!("rawtr({KEY}) rawtr({OTHER})"))
        .await
        .unwrap();
    let b = rawtr_transactions(&client, &format!("rawtr({OTHER}) rawtr({KEY})"))
        .await
        .unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].timestamp, a[1].timestamp);
    assert_eq!(a, b);
    received(requests).await;
}

#[tokio::test]
async fn mempool_resets_the_gap_without_creating_a_tax_record() {
    let mut replies = vec![json!([]); 60];
    replies[19] = json!([tx(1, false)]);
    let (client, requests) = fixture(replies).await;
    let input = format!("rawtr({XPUB}/<0;1>/*)");
    assert!(rawtr_transactions(&client, &input)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(received(requests).await.len(), 60);
}

#[tokio::test]
async fn a_disappearing_mempool_entry_cannot_hide_saved_confirmations() {
    let mut p = portfolio();
    let descriptor = format!("rawtr({XPUB}/0/*)");
    let key = rawtr_keys(&descriptor).unwrap().remove(0);
    let mut first = vec![json!([]); 41];
    for index in [19, 20] {
        let mut entry = tx(index, index == 20);
        entry["vout"][0]["scriptpubkey"] = json!(script(&key, index as u32));
        first[index] = json!([entry]);
    }
    let source = &mut p.wallets[0].sources[0];
    source.path = descriptor.clone();
    let token = source.begin_sync();
    let (client, requests) = fixture(first).await;
    let history = rawtr_transactions(&client, &descriptor).await.unwrap();
    assert_eq!(received(requests).await.len(), 41);
    assert_eq!(history.len(), 1);
    assert!(p.finish_sync(&token, Ok(history.clone())).unwrap());

    // Index 19 drops out of the mempool, so discovery stops just before 20.
    let token = p.wallets[0].sources[0].begin_sync();
    let (client, requests) = fixture(vec![json!([]); 20]).await;
    let shorter = rawtr_transactions(&client, &descriptor).await.unwrap();
    assert_eq!(received(requests).await.len(), 20);
    assert!(shorter.is_empty());
    assert!(p.finish_sync(&token, Ok(shorter)).is_err());
    assert_eq!(p.wallets[0].sources[0].transactions, history);
}

#[tokio::test]
async fn a_shorter_rescan_cannot_turn_known_change_into_spending() {
    let descriptor = format!("rawtr({KEY}) rawtr({XPUB}/1/*)");
    let branch = rawtr_keys(&descriptor).unwrap().remove(1);
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 800)]);
    payment["vout"][0]["scriptpubkey"] = json!(script(&branch, 20));
    let mut pending = tx(2, false);
    pending["vout"][0]["scriptpubkey"] = json!(script(&branch, 19));

    // The payment remains visible through its input even after discovery misses the change.
    let mut replies = vec![json!([]); 42];
    replies[0] = json!([payment]);
    replies[1 + 19] = json!([pending]);
    replies[1 + 20] = json!([payment]);
    let (client, requests) = fixture(replies).await;
    let saved = rawtr_transactions(&client, &descriptor).await.unwrap();
    assert_eq!(received(requests).await.len(), 42);
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].operation,
        Operation::Send(Amount::from_satoshis(200))
    );

    let mut replies = vec![json!([]); 21];
    replies[0] = json!([payment]);
    let (client, requests) = fixture(replies).await;
    let shorter = rawtr_transactions(&client, &descriptor).await.unwrap();
    assert_eq!(received(requests).await.len(), 21);
    assert_eq!(shorter[0].tx_hash, saved[0].tx_hash);
    assert_eq!(
        shorter[0].operation,
        Operation::Send(Amount::from_satoshis(700))
    );

    let mut p = portfolio();
    let source = &mut p.wallets[0].sources[0];
    source.path = descriptor;
    source.transactions.clone_from(&saved);
    let token = source.begin_sync();
    assert!(p.finish_sync(&token, Ok(shorter)).is_err());
    assert_eq!(p.wallets[0].sources[0].transactions, saved);
}

#[test]
fn legacy_fee_corrections_with_the_same_balance_change_are_accepted() {
    let mut p = portfolio();
    let source = &mut p.wallets[0].sources[0];
    source.source_type = "BitcoinXpubs".into();
    source.path = XPUB.into();
    let mut payment = Transaction::send(Default::default(), Amount::from_satoshis(200));
    payment.tx_hash = Some("a".repeat(64));
    payment.fee = Some(Amount::from_satoshis(100));
    source.transactions.push(payment.clone());
    payment.operation = Operation::Send(Amount::from_satoshis(300));
    payment.fee = None;
    let token = source.begin_sync();
    assert!(p.finish_sync(&token, Ok(vec![payment.clone()])).unwrap());
    assert_eq!(p.wallets[0].sources[0].transactions, vec![payment]);
}

#[tokio::test]
async fn a_balanced_payment_cannot_become_a_send_after_reload() {
    let descriptor = format!("rawtr({KEY}) rawtr({XPUB}/1/*)");
    let branch = rawtr_keys(&descriptor).unwrap().remove(1);
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 500), input(OTHER, 300)]);
    payment["vout"][0]["scriptpubkey"] = json!(script(&branch, 20));
    let mut pending = tx(2, false);
    pending["vout"][0]["scriptpubkey"] = json!(script(&branch, 19));
    let mut replies = vec![json!([]); 42];
    replies[0] = json!([payment]);
    replies[20] = json!([pending]);
    replies[21] = json!([payment]);
    let (client, requests) = fixture(replies).await;
    let mut p = portfolio();
    let source = &mut p.wallets[0].sources[0];
    source.path = descriptor.clone();
    source.transactions = rawtr_transactions(&client, &descriptor).await.unwrap();
    received(requests).await;

    let saved = serde_json::to_string(&p).unwrap();
    let mut p = Portfolio::from_json(&saved, Path::new(".")).unwrap();
    assert!(crate::load_transactions(&mut p).unwrap().is_empty());
    let mut replies = vec![json!([]); 21];
    replies[0] = json!([payment]);
    let (client, requests) = fixture(replies).await;
    let shorter = rawtr_transactions(&client, &descriptor).await.unwrap();
    received(requests).await;
    assert_eq!(
        shorter[0].operation,
        Operation::Send(Amount::from_satoshis(500))
    );
    let token = p.wallets[0].sources[0].begin_sync();
    assert!(p.finish_sync(&token, Ok(shorter)).is_err());
    assert_eq!(serde_json::to_string(&p).unwrap(), saved);
}

#[tokio::test]
async fn pagination_uses_the_last_confirmed_transaction() {
    let mut first: Vec<_> = (1..=25).map(|id| tx(id, true)).collect();
    first.push(tx(26, false));
    let (client, requests) = fixture(vec![json!(first), json!([tx(27, true)])]).await;
    let result = rawtr_transactions(&client, &format!("rawtr({KEY})"))
        .await
        .unwrap();
    assert_eq!(result.len(), 26);
    let paths = received(requests).await;
    assert_eq!(paths[1], format!("{}/chain/{:064x}", paths[0], 25));
}

#[tokio::test]
async fn failed_lookups_never_return_partial_history() {
    let (client, requests) = fixture(vec![json!([tx(1, true)]), Value::Null]).await;
    let input = format!("rawtr({KEY}) rawtr({OTHER})");
    let error = rawtr_transactions(&client, &input).await.unwrap_err();
    assert!(error.to_string().contains("503"));
    assert_eq!(received(requests).await.len(), 2);

    // The fixture is closed. Even debug output should omit the request URL.
    let error = rawtr_transactions(&client, &input).await.unwrap_err();
    assert!(!error.to_string().contains("/scripthash/"));
    assert!(!format!("{error:?}").contains("/scripthash/"));

    let page: Vec<_> = (1..=25).map(|id| tx(id, true)).collect();
    let (client, requests) = fixture(vec![json!(page)]).await;
    let error = rawtr_transactions(&client, &input).await.unwrap_err();
    assert!(!format!("{error:?}").contains("/scripthash/"));
    received(requests).await;
}

fn input(key: &str, value: u64) -> Value {
    json!({
        "txid": key, "vout": 0, "scriptsig": "",
        "prevout": {"scriptpubkey": format!("5120{key}"), "value": value},
        "sequence": 0, "is_coinbase": false
    })
}

#[tokio::test]
async fn sends_distinguish_change_and_fee_only_transfers() {
    let mut send = tx(1, true);
    send["vin"] = json!([input(KEY, 800)]);
    let mut change = tx(2, true);
    change["vin"] = json!([input(KEY, 600)]);
    change["vout"].as_array_mut().unwrap().pop();
    let (client, requests) = fixture(vec![json!([change, send])]).await;
    let result = rawtr_transactions(&client, &format!("rawtr({KEY})"))
        .await
        .unwrap();
    assert_eq!(result.len(), 2);
    assert_eq!(
        result[0].operation,
        Operation::Send(Amount::from_satoshis(200))
    );
    assert_eq!(result[0].fee, Some(Amount::from_satoshis(100)));
    assert_eq!(
        result[1].operation,
        Operation::Fee(Amount::from_satoshis(100))
    );
    assert_eq!(result[1].fee, None);
    received(requests).await;
}

#[tokio::test]
async fn mixed_inputs_report_only_the_watched_balance_change() {
    let mut send = tx(1, true);
    send["vin"] = json!([input(KEY, 550), input(OTHER, 250)]);
    let (client, requests) = fixture(vec![json!([send])]).await;
    let result = rawtr_transactions(&client, &format!("rawtr({KEY})"))
        .await
        .unwrap();
    assert_eq!(
        result[0].operation,
        Operation::Send(Amount::from_satoshis(50))
    );
    assert_eq!(result[0].fee, None);
    received(requests).await;
}

async fn match_after_reload(payment: Value) -> Vec<Transaction> {
    let mut p = portfolio();
    let dest = p.wallets[0].sources.pop().unwrap();
    p.wallets.push(crate::Wallet::new("Other".into()));
    p.wallets[1].sources.push(dest);
    let (client, requests) = fixture(vec![json!([payment]), json!([payment])]).await;
    for wallet in &mut p.wallets {
        let source = &mut wallet.sources[0];
        source.transactions = rawtr_transactions(&client, &source.path).await.unwrap();
    }
    received(requests).await;
    let saved = serde_json::to_string(&p).unwrap();
    let mut p = Portfolio::from_json(&saved, Path::new(".")).unwrap();
    crate::load_transactions(&mut p).unwrap()
}

#[tokio::test]
async fn matching_wallets_does_not_invent_a_mixed_input_fee() {
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 100_000), input(&"a".repeat(64), 50_000)]);
    payment["vout"][0] =
        json!({"scriptpubkey": format!("5120{}", "b".repeat(64)), "value": 52_000});
    payment["vout"][1]["value"] = json!(97_000);
    payment["fee"] = json!(1_000);
    let rows = match_after_reload(payment.clone()).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|tx| tx.fee.is_none()));
    assert_eq!(
        rows[0].operation,
        Operation::Buy(Amount::from_satoshis(97_000))
    );
    assert_eq!(
        rows[1].operation,
        Operation::Sell(Amount::from_satoshis(100_000))
    );

    payment["vout"][0]["value"] = json!(49_000);
    payment["vout"][1]["value"] = json!(100_000);
    let rows = match_after_reload(payment).await;
    assert_eq!(rows[0].matching_tx, Some(1));
    assert_eq!(rows[1].matching_tx, Some(0));
    assert!(rows.iter().all(|tx| tx.fee.is_none()));
}

#[tokio::test]
async fn two_sources_covering_all_inputs_and_outputs_still_match() {
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 100_000), input(OTHER, 50_000)]);
    payment["vout"] = json!([{"scriptpubkey": format!("5120{OTHER}"), "value": 149_000}]);
    payment["fee"] = json!(1_000);
    let rows = match_after_reload(payment.clone()).await;
    assert_eq!(rows[0].matching_tx, Some(1));
    assert_eq!(rows[1].matching_tx, Some(0));
    assert_eq!(rows[0].fee, None);
    assert_eq!(rows[1].fee, Some(Amount::from_satoshis(1_000)));
    assert_eq!(
        rows[1].operation,
        Operation::Send(Amount::from_satoshis(99_000))
    );

    // The same net difference can occur when other parties are present.
    payment["vin"]
        .as_array_mut()
        .unwrap()
        .push(input(&"a".repeat(64), 10_000));
    payment["vout"].as_array_mut().unwrap().push(json!({
        "scriptpubkey": format!("5120{}", "b".repeat(64)), "value": 10_000
    }));
    let rows = match_after_reload(payment).await;
    assert!(rows
        .iter()
        .all(|tx| tx.fee.is_none() && tx.matching_tx.is_none()));
}

#[tokio::test]
async fn two_sources_can_pay_only_the_network_fee() {
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 1_000), input(OTHER, 100_000)]);
    payment["vout"] = json!([{"scriptpubkey": format!("5120{OTHER}"), "value": 100_000}]);
    payment["fee"] = json!(1_000);
    let rows = match_after_reload(payment.clone()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].operation,
        Operation::Fee(Amount::from_satoshis(1_000))
    );
    assert_eq!(rows[0].fee, None);

    payment["vout"] = json!([
        {"scriptpubkey": format!("5120{OTHER}"), "value": 99_600},
        {"scriptpubkey": format!("5120{KEY}"), "value": 400}
    ]);
    let rows = match_after_reload(payment.clone()).await;
    assert_eq!(rows.len(), 2);
    for row in rows {
        let paid = if row.wallet_index == 0 { 600 } else { 400 };
        assert_eq!(row.operation, Operation::Fee(Amount::from_satoshis(paid)));
        assert_eq!(row.fee, None);
    }

    // The observed losses can also total the fee while others exchange funds.
    payment["vin"]
        .as_array_mut()
        .unwrap()
        .push(input(&"a".repeat(64), 10_000));
    payment["vout"].as_array_mut().unwrap().push(json!({
        "scriptpubkey": format!("5120{}", "b".repeat(64)), "value": 10_000
    }));
    let rows = match_after_reload(payment).await;
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|tx| matches!(tx.operation, Operation::Sell(_)) && tx.fee.is_none()));
}

#[tokio::test]
async fn a_second_payment_is_not_a_fee_on_the_first_recipient() {
    let mut payment = tx(1, true);
    payment["vin"] = json!([input(KEY, 101_000)]);
    payment["vout"][0] = json!({"scriptpubkey": format!("5120{}", "b".repeat(64)), "value": 3_000});
    payment["vout"][1]["value"] = json!(97_000);
    payment["fee"] = json!(1_000);
    let rows = match_after_reload(payment).await;
    assert_eq!(rows[0].fee, None);
    assert_eq!(rows[1].fee, Some(Amount::from_satoshis(1_000)));
    assert_eq!(
        rows[0].operation,
        Operation::Buy(Amount::from_satoshis(97_000))
    );
    assert_eq!(
        rows[1].operation,
        Operation::Sell(Amount::from_satoshis(100_000))
    );
}

#[test]
fn overlapping_sources_do_not_prove_ownership_of_an_entire_payment() {
    let shared = "a".repeat(64);
    let external = "b".repeat(64);
    let mut payment = tx(1, true);
    payment["vin"] = json!([
        input(KEY, 100_000),
        input(OTHER, 50_000),
        input(&shared, 10_000),
        input(&external, 10_000)
    ]);
    payment["vout"] = json!([
        {"scriptpubkey": format!("5120{OTHER}"), "value": 149_000},
        {"scriptpubkey": format!("5120{shared}"), "value": 10_000},
        {"scriptpubkey": format!("5120{external}"), "value": 10_000}
    ]);
    payment["fee"] = json!(1_000);
    let payment = serde_json::from_value(payment).unwrap();
    // Both sources watch the same change. The input/output counts still add up.
    let mut rows = vec![];
    for key in [KEY, OTHER] {
        let scripts = [key, &shared]
            .map(|k| ScriptBuf::from_hex(&format!("5120{k}")).unwrap())
            .into_iter()
            .collect();
        rows.push(tx_to_transaction(&scripts, &payment).unwrap());
    }
    crate::match_send_receive(&mut rows);
    assert!(rows
        .iter()
        .all(|tx| tx.fee.is_none() && tx.matching_tx.is_none()));
}

#[tokio::test]
async fn legacy_addresses_still_deduplicate_and_propagate_failures() {
    let address = |key| {
        rawtr_address(
            &Secp256k1::verification_only(),
            &DescriptorPublicKey::from_str(key).unwrap(),
            0,
        )
        .unwrap()
        .to_string()
    };
    let mut addresses = vec![address(KEY), address(KEY)];
    let (client, requests) = fixture(vec![json!([tx(1, true), tx(2, false)])]).await;
    let result = address_transactions(&client, &addresses).await.unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(
        result[0].operation,
        Operation::Receive(Amount::from_satoshis(500))
    );
    assert_eq!(received(requests).await.len(), 1);

    let mut mixed = tx(3, true);
    mixed["vin"] = json!([input(KEY, 550), input(OTHER, 250)]);
    let (client, requests) = fixture(vec![json!([mixed])]).await;
    let result = address_transactions(&client, &addresses).await.unwrap();
    assert_eq!(
        result[0].operation,
        Operation::Send(Amount::from_satoshis(50))
    );
    assert_eq!(result[0].fee, None);
    received(requests).await;

    addresses.push(address(OTHER));
    let (client, requests) = fixture(vec![json!([tx(1, true)]), Value::Null]).await;
    assert!(address_transactions(&client, &addresses).await.is_err());
    assert_eq!(received(requests).await.len(), 2);
}

#[tokio::test]
async fn legacy_hd_sources_scan_both_branches_in_each_address_format() {
    use bitcoin::hashes::{sha256, Hash};

    let mut data = base58::decode_check(XPUB).unwrap();
    let mut keys = vec![XPUB.to_owned()];
    for version in [[0x04, 0x9d, 0x7c, 0xb2], [0x04, 0xb2, 0x47, 0x46]] {
        data[..4].copy_from_slice(&version);
        keys.push(base58::encode_check(&data));
    }
    let key = Xpub::from_str(XPUB)
        .unwrap()
        .derive_pub(
            &Secp256k1::verification_only(),
            &"0/0".parse::<DerivationPath>().unwrap(),
        )
        .unwrap()
        .to_pub();
    let scripts = [
        Address::p2pkh(key, Network::Bitcoin),
        Address::p2shwpkh(&key, Network::Bitcoin),
        Address::p2wpkh(&key, Network::Bitcoin),
    ];
    let mut replies = vec![json!([]); 3 * 41];
    for (i, address) in scripts.iter().enumerate() {
        let mut entry = tx(i + 1, true);
        entry["vout"][0]["scriptpubkey"] = json!(address.script_pubkey().to_hex_string());
        replies[i * 41] = json!([entry]);
    }
    let (client, requests) = fixture(replies).await;
    let result = xpub_addresses_transactions(&client, &keys).await.unwrap();
    assert_eq!(result.len(), 3);
    assert!(result
        .iter()
        .all(|t| t.operation == Operation::Receive(Amount::from_satoshis(500))));
    let paths = received(requests).await;
    for (i, address) in scripts.iter().enumerate() {
        let hash = sha256::Hash::hash(address.script_pubkey().as_bytes());
        assert_eq!(paths[i * 41], format!("/scripthash/{hash}/txs"));
    }
    assert_eq!(paths.into_iter().collect::<HashSet<_>>().len(), 123);

    let mut p = portfolio();
    let source = &mut p.wallets[0].sources[0];
    source.source_type = "BitcoinXpubs".into();
    source.path = keys.join(" ");
    source.transactions.clone_from(&result);
    let token = source.begin_sync();
    assert!(p.finish_sync(&token, Ok(result.clone())).unwrap());
    let token = p.wallets[0].sources[0].begin_sync();
    assert!(p.finish_sync(&token, Ok(vec![])).is_err());
    assert_eq!(p.wallets[0].sources[0].transactions, result);
}

#[tokio::test]
async fn malformed_history_or_repeated_pages_abort_the_sync() {
    let descriptor = format!("rawtr({KEY})");
    let mut missing_time = tx(1, true);
    missing_time["status"]["block_time"] = Value::Null;
    let mut missing_prevout = tx(2, true);
    missing_prevout["vin"][0]["prevout"] = Value::Null;
    let mut invalid_amount = tx(3, true);
    invalid_amount["vout"][0]["value"] = json!(u64::MAX);
    for bad in [missing_time, missing_prevout, invalid_amount] {
        let (client, requests) = fixture(vec![json!([bad])]).await;
        assert!(rawtr_transactions(&client, &descriptor).await.is_err());
        received(requests).await;
    }

    let page: Vec<_> = (1..=25).map(|id| tx(id, true)).collect();
    let more: Vec<_> = (26..=50).map(|id| tx(id, true)).collect();
    let (client, requests) = fixture(vec![json!(page), json!(more), json!(page)]).await;
    let error = rawtr_transactions(&client, &descriptor).await.unwrap_err();
    assert!(error.to_string().contains("same page"));
    received(requests).await;
}

fn portfolio() -> Portfolio {
    let saved = json!({"wallets": [{"name": "Offline", "enabled": true, "sources": [
        {"source_type": "BitcoinRawTr", "path": format!("rawtr({KEY})"), "enabled": true},
        {"source_type": "BitcoinRawTr", "path": format!("rawtr({OTHER})"), "enabled": true}
    ]}]});
    Portfolio::from_json(&saved.to_string(), Path::new(".")).unwrap()
}

#[tokio::test]
async fn transfers_to_a_separate_address_source_still_match() {
    let mut p = portfolio();
    let mut dest = p.wallets[0].sources.pop().unwrap();
    let mut transfer = tx(1, true);
    transfer["vin"] = json!([input(KEY, 800)]);
    let (client, requests) = fixture(vec![json!([transfer]), json!([transfer])]).await;
    let from = &mut p.wallets[0].sources[0];
    from.transactions = rawtr_transactions(&client, &from.path).await.unwrap();
    dest.source_type = "BitcoinAddresses".into();
    dest.path = rawtr_address(
        &Secp256k1::verification_only(),
        &rawtr_keys(&dest.path).unwrap()[0],
        0,
    )
    .unwrap()
    .to_string();
    dest.transactions = address_transactions(&client, std::slice::from_ref(&dest.path))
        .await
        .unwrap();
    received(requests).await;
    p.wallets.push(crate::Wallet::new("Other".into()));
    p.wallets[1].sources.push(dest);
    let txs = crate::load_transactions(&mut p).unwrap();
    assert_eq!(txs.len(), 2);
    assert_eq!(txs[0].matching_tx, Some(1));
    assert_eq!(txs[1].matching_tx, Some(0));
    assert_eq!(
        p.wallets[0].balances["BTC"],
        -Amount::from_satoshis(300).quantity
    );
    assert_eq!(
        p.wallets[1].balances["BTC"],
        Amount::from_satoshis(200).quantity
    );
}

#[tokio::test]
async fn invalid_saved_descriptors_and_failed_syncs_cannot_replace_cached_history() {
    let mut p = portfolio();
    let source = &mut p.wallets[0].sources[0];
    let token = source.begin_sync();
    let (client, requests) = fixture(vec![json!([tx(1, true)])]).await;
    let result = rawtr_transactions(&client, &source.path).await;
    assert!(p.finish_sync(&token, result).unwrap());
    received(requests).await;
    let saved = serde_json::to_string(&p).unwrap();
    assert!(!saved.contains("pending_sync"));
    let mut reloaded = Portfolio::from_json(&saved, Path::new(".")).unwrap();
    assert_eq!(reloaded.wallets[0].sources[0].transactions.len(), 1);
    let bad = saved.replace(KEY, "invalid-private-material");
    let err = Portfolio::from_json(&bad, Path::new(".")).err().unwrap();
    assert!(!err.to_string().contains("invalid-private-material"));

    let source = &mut reloaded.wallets[0].sources[0];
    source.path.push_str(&format!(" rawtr({OTHER})"));
    let token = source.begin_sync();
    let (client, requests) = fixture(vec![json!([tx(2, true)]), Value::Null]).await;
    let result = rawtr_transactions(&client, &source.path).await;
    assert!(reloaded.finish_sync(&token, result).is_err());
    assert_eq!(
        reloaded.wallets[0].sources[0].transactions,
        p.wallets[0].sources[0].transactions
    );
    received(requests).await;
}

#[test]
fn late_syncs_cannot_overwrite_a_different_source_or_portfolio() {
    let mut p = portfolio();
    let first = p.wallets[0].sources[0].begin_sync();
    let second = p.wallets[0].sources[1].begin_sync();
    p.wallets[0].sources.remove(0);
    assert!(!p.finish_sync(&first, Ok(vec![])).unwrap());
    assert!(p.finish_sync(&second, Ok(vec![])).unwrap());

    let old = p.wallets[0].sources[0].begin_sync();
    let newest = p.wallets[0].sources[0].begin_sync();
    assert!(!p.finish_sync(&old, Ok(vec![])).unwrap());
    assert!(!portfolio().finish_sync(&newest, Ok(vec![])).unwrap());
    assert!(p.finish_sync(&newest, Ok(vec![])).unwrap());
}
