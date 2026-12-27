use std::path::Path;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDateTime};
use linkme::distributed_slice;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};

use crate::{
    base::{Amount, Operation, Transaction},
    CsvSpec, TransactionSource,
};

// Finst CSV headers:
// Order Id,Action,Order Type,From Asset,From Amount,To Asset,To Amount,Fee Type,Fee Asset,Fee Amount,Status,Last Update
#[derive(Debug, Deserialize)]
struct FinstRecord {
    #[serde(
        rename = "Order Id",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    order_id: Option<String>,
    #[serde(rename = "Action")]
    action: String,
    #[serde(
        rename = "Order Type",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    order_type: Option<String>,
    #[serde(
        rename = "From Asset",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    from_asset: Option<String>,
    #[serde(rename = "From Amount")]
    from_amount: Option<Decimal>,
    #[serde(
        rename = "To Asset",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    to_asset: Option<String>,
    #[serde(rename = "To Amount")]
    to_amount: Option<Decimal>,
    #[serde(
        rename = "Fee Asset",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    fee_asset: Option<String>,
    #[serde(rename = "Fee Amount")]
    fee_amount: Option<Decimal>,
    #[serde(rename = "Status")]
    status: String,
    #[serde(rename = "Last Update")]
    last_update: String,
}

fn deserialize_empty_string_as_none<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    let raw: &str = Deserialize::deserialize(d)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

fn parse_finst_timestamp(raw: &str) -> Result<NaiveDateTime> {
    let dt = DateTime::parse_from_rfc3339(raw.trim())
        .with_context(|| format!("Failed to parse Finst timestamp '{}'", raw))?;
    Ok(dt.naive_utc())
}

impl FinstRecord {
    fn source_amount(&self) -> Result<Amount> {
        let asset = self
            .from_asset
            .as_deref()
            .ok_or_else(|| anyhow!("Finst row missing From Asset"))?;
        let amount = self
            .from_amount
            .ok_or_else(|| anyhow!("Finst row missing From Amount"))?;
        Ok(Amount::new(amount.abs(), asset.to_uppercase()))
    }

    fn dest_amount(&self) -> Result<Amount> {
        let asset = self
            .to_asset
            .as_deref()
            .ok_or_else(|| anyhow!("Finst row missing To Asset"))?;
        let amount = self
            .to_amount
            .ok_or_else(|| anyhow!("Finst row missing To Amount"))?;
        Ok(Amount::new(amount.abs(), asset.to_uppercase()))
    }

    fn into_transaction(self) -> Result<Option<Transaction>> {
        let status_upper = self.status.trim().to_ascii_uppercase();
        if status_upper != "EXECUTED" && status_upper != "COMPLETED" {
            return Ok(None);
        }

        let timestamp = parse_finst_timestamp(&self.last_update)?;
        let action_upper = self.action.trim().to_ascii_uppercase();

        let mut tx = match action_upper.as_str() {
            "BUY" | "SELL" | "SWAP" | "CONVERT" => {
                let outgoing = self.source_amount()?;
                let incoming = self.dest_amount()?;
                Transaction::trade(timestamp, incoming, outgoing)
            }
            "DEPOSIT" | "CRYPTO_DEPOSIT" | "FIAT_DEPOSIT" => {
                let incoming = self.dest_amount().or_else(|_| self.source_amount())?;
                if incoming.is_fiat() {
                    Transaction::fiat_deposit(timestamp, incoming)
                } else {
                    Transaction::receive(timestamp, incoming)
                }
            }
            "WITHDRAW" | "WITHDRAWAL" | "CRYPTO_WITHDRAW" | "CRYPTO_WITHDRAWAL"
            | "FIAT_WITHDRAW" | "FIAT_WITHDRAWAL" => {
                // For Finst crypto withdrawals, From Amount == To Amount + Fee Amount,
                // so To Amount is the net withdrawn amount sent to the destination wallet
                // and Fee Amount is recorded separately on tx.fee.
                let net_amount = self.dest_amount().or_else(|_| self.source_amount())?;
                if net_amount.is_fiat() {
                    Transaction::fiat_withdrawal(timestamp, net_amount)
                } else {
                    Transaction::send(timestamp, net_amount)
                }
            }
            "REWARD_PAYOUT" | "STAKING" | "STAKING_REWARD" => {
                let reward = self.dest_amount().or_else(|_| self.source_amount())?;
                Transaction::new(timestamp, Operation::Staking(reward))
            }
            "AIRDROP" => {
                let reward = self.dest_amount().or_else(|_| self.source_amount())?;
                Transaction::new(timestamp, Operation::Airdrop(reward))
            }
            "BONUS" | "REFERRAL" | "CASHBACK" => {
                let reward = self.dest_amount().or_else(|_| self.source_amount())?;
                Transaction::new(timestamp, Operation::Income(reward))
            }
            other => {
                return Err(anyhow!("Unsupported Finst action '{}'", other));
            }
        };

        tx.tx_hash = self.order_id;
        tx.description = self.order_type;

        if let (Some(fee), Some(fee_asset)) = (self.fee_amount, self.fee_asset) {
            if !fee.is_zero() {
                tx.fee = Some(Amount::new(fee.abs(), fee_asset.to_uppercase()));
            }
        }

        Ok(Some(tx))
    }
}

fn load_finst_csv(input_path: &Path) -> Result<Vec<Transaction>> {
    let mut rdr = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(input_path)?;

    let mut transactions = Vec::new();

    for result in rdr.deserialize() {
        let record: FinstRecord = result?;
        let last_update = record.last_update.clone();
        if let Some(tx) = record
            .into_transaction()
            .map_err(|e| anyhow!("Failed to convert Finst row dated {}: {}", last_update, e))?
        {
            transactions.push(tx);
        }
    }

    Ok(transactions)
}

const FINST_HEADERS: [&str; 12] = [
    "Order Id",
    "Action",
    "Order Type",
    "From Asset",
    "From Amount",
    "To Asset",
    "To Amount",
    "Fee Type",
    "Fee Asset",
    "Fee Amount",
    "Status",
    "Last Update",
];

#[distributed_slice(crate::TRANSACTION_SOURCES)]
static FINST_CSV: TransactionSource = TransactionSource {
    id: "FinstCsv",
    label: "Finst (CSV)",
    csv: &[CsvSpec {
        headers: &FINST_HEADERS,
        delimiters: b",",
        skip_lines: 0,
        trim: csv::Trim::All,
    }],
    detect: None,
    load_sync: Some(load_finst_csv),
    load_async: None,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Operation;
    use csv::StringRecord;
    use rust_decimal_macros::dec;

    fn parse_csv_row(row: &str) -> Result<Option<Transaction>> {
        let headers = StringRecord::from(FINST_HEADERS.as_slice());
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(false)
            .trim(csv::Trim::All)
            .from_reader(row.as_bytes());
        let record_raw = rdr.records().next().unwrap()?;
        let record: FinstRecord = record_raw.deserialize(Some(&headers))?;
        record.into_transaction()
    }

    #[test]
    fn fiat_deposit() {
        let row = "ORD_0xFAKE_ID_001,DEPOSIT,BANK_TRANSFER_DEPOSIT,EUR,4471.159097,EUR,4471.159097,,,,EXECUTED,2025-07-27T12:28:04.896816Z";
        let tx = parse_csv_row(row).unwrap().unwrap();
        assert_eq!(
            tx.timestamp,
            NaiveDateTime::parse_from_str("2025-07-27 12:28:04.896816", "%Y-%m-%d %H:%M:%S%.f").unwrap()
        );
        assert_eq!(
            tx.operation,
            Operation::FiatDeposit(Amount::new(dec!(4471.159097), "EUR".to_owned()))
        );
        assert!(tx.fee.is_none());
        assert_eq!(tx.tx_hash.as_deref(), Some("ORD_0xFAKE_ID_001"));
    }

    #[test]
    fn crypto_withdraw_uses_net_amount_and_fee() {
        let row = "ORD_0xFAKE_ID_002,CRYPTO_WITHDRAW,CRYPTO_WITHDRAWAL,BTC,0.030528,BTC,0.030520,CRYPTO_WITHDRAWAL_FEE,BTC,0.000008,EXECUTED,2025-06-17T22:39:09.025426Z";
        let tx = parse_csv_row(row).unwrap().unwrap();
        assert_eq!(
            tx.operation,
            Operation::Send(Amount::new(dec!(0.030520), "BTC".to_owned()))
        );
        assert_eq!(tx.fee, Some(Amount::new(dec!(0.000008), "BTC".to_owned())));
    }

    #[test]
    fn reward_payout_is_staking() {
        let row = "ORD_0xFAKE_ID_003,REWARD_PAYOUT,REWARD_PAYOUT,BTC,0.000154,BTC,0.000154,,,,EXECUTED,2025-06-03T21:20:04.118533Z";
        let tx = parse_csv_row(row).unwrap().unwrap();
        assert_eq!(
            tx.operation,
            Operation::Staking(Amount::new(dec!(0.000154), "BTC".to_owned()))
        );
        assert!(tx.fee.is_none());
    }

    #[test]
    fn buy_and_sell_trades() {
        let buy = "ORD_0xFAKE_ID_004,BUY,LIMIT,EUR,1190.521612,BTC,0.017650,TRANSACTION_FEE,EUR,1.785782,EXECUTED,2025-05-21T17:08:11.429950Z";
        let tx_buy = parse_csv_row(buy).unwrap().unwrap();
        match tx_buy.operation {
            Operation::Trade { incoming, outgoing } => {
                assert_eq!(incoming, Amount::new(dec!(0.017650), "BTC".to_owned()));
                assert_eq!(outgoing, Amount::new(dec!(1190.521612), "EUR".to_owned()));
            }
            other => panic!("expected Trade, got {:?}", other),
        }
        assert_eq!(tx_buy.fee, Some(Amount::new(dec!(1.785782), "EUR".to_owned())));

        let sell = "ORD_SELL_1,SELL,MARKET,BTC,0.01,EUR,900.00,TRANSACTION_FEE,EUR,1.35,EXECUTED,2025-06-01T10:00:00Z";
        let tx_sell = parse_csv_row(sell).unwrap().unwrap();
        match tx_sell.operation {
            Operation::Trade { incoming, outgoing } => {
                assert_eq!(incoming, Amount::new(dec!(900.00), "EUR".to_owned()));
                assert_eq!(outgoing, Amount::new(dec!(0.01), "BTC".to_owned()));
            }
            other => panic!("expected Trade, got {:?}", other),
        }
        assert_eq!(tx_sell.fee, Some(Amount::new(dec!(1.35), "EUR".to_owned())));
    }

    #[test]
    fn non_executed_rows_are_skipped() {
        let cancelled = "ORD_CANCEL,BUY,LIMIT,EUR,100.0,BTC,0.001,TRANSACTION_FEE,EUR,0.15,CANCELLED,2025-05-21T17:08:11Z";
        assert!(parse_csv_row(cancelled).unwrap().is_none());
    }
    #[test]
    fn detect_and_load_sample_csv_file() {
        let csv_content = concat!(
            "Order Id,Action,Order Type,From Asset,From Amount,To Asset,To Amount,Fee Type,Fee Asset,Fee Amount,Status,Last Update\n",
            "ORD_0xFAKE_ID_001,DEPOSIT,BANK_TRANSFER_DEPOSIT,EUR,4471.159097,EUR,4471.159097,,,,EXECUTED,2025-07-27T12:28:04.896816Z\n",
            "ORD_0xFAKE_ID_002,CRYPTO_WITHDRAW,CRYPTO_WITHDRAWAL,BTC,0.030528,BTC,0.030520,CRYPTO_WITHDRAWAL_FEE,BTC,0.000008,EXECUTED,2025-06-17T22:39:09.025426Z\n",
            "ORD_0xFAKE_ID_003,REWARD_PAYOUT,REWARD_PAYOUT,BTC,0.000154,BTC,0.000154,,,,EXECUTED,2025-06-03T21:20:04.118533Z\n",
            "ORD_0xFAKE_ID_004,BUY,LIMIT,EUR,1190.521612,BTC,0.017650,TRANSACTION_FEE,EUR,1.785782,EXECUTED,2025-05-21T17:08:11.429950Z\n",
        );
        let path = std::env::temp_dir().join("raccoin_test_finst_sample.csv");
        std::fs::write(&path, csv_content).unwrap();

        assert!(FINST_CSV.detect_from_file(&path).unwrap());
        let txs = load_finst_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(txs.len(), 4);
        assert!(matches!(txs[0].operation, Operation::FiatDeposit(_)));
        assert!(matches!(txs[1].operation, Operation::Send(_)));
        assert!(matches!(txs[2].operation, Operation::Staking(_)));
        assert!(matches!(txs[3].operation, Operation::Trade { .. }));
    }
}
