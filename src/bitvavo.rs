use std::path::Path;

use anyhow::{anyhow, Context, Result};
use chrono::{NaiveDateTime, TimeZone};
use chrono_tz::Tz;
use linkme::distributed_slice;
use rust_decimal::Decimal;
use serde::{Deserialize, Deserializer};

use crate::{
    base::{Amount, Operation, Transaction},
    CsvSpec, TransactionSource,
};

// Bitvavo CSV headers:
// Timezone,Date,Time,Type,Currency,Amount,Quote Currency,Quote Price,Received / Paid Currency,Received / Paid Amount,Fee currency,Fee amount,Status,Transaction ID,Address
#[derive(Debug, Deserialize)]
struct BitvavoRecord {
    #[serde(rename = "Timezone")]
    timezone: String,
    #[serde(rename = "Date")]
    date: String,
    #[serde(rename = "Time")]
    time: String,
    #[serde(rename = "Type")]
    tx_type: String,
    #[serde(rename = "Currency")]
    currency: String,
    #[serde(rename = "Amount")]
    amount: Decimal,
    #[serde(
        rename = "Quote Currency",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    quote_currency: Option<String>,
    #[serde(
        rename = "Quote Price",
        deserialize_with = "deserialize_optional_decimal"
    )]
    quote_price: Option<Decimal>,
    #[serde(
        rename = "Received / Paid Currency",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    received_paid_currency: Option<String>,
    #[serde(
        rename = "Received / Paid Amount",
        deserialize_with = "deserialize_optional_decimal"
    )]
    received_paid_amount: Option<Decimal>,
    #[serde(
        rename = "Fee currency",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    fee_currency: Option<String>,
    #[serde(
        rename = "Fee amount",
        deserialize_with = "deserialize_optional_decimal"
    )]
    fee_amount: Option<Decimal>,
    #[serde(rename = "Status")]
    status: String,
    #[serde(
        rename = "Transaction ID",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    transaction_id: Option<String>,
    #[serde(
        rename = "Address",
        deserialize_with = "deserialize_empty_string_as_none"
    )]
    address: Option<String>,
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

/// Deserializes an optional Decimal, treating empty or non-numeric placeholder
/// values (such as anonymized sample fields) as None so callers can fall back
/// to Quote Currency / Quote Price when appropriate.
fn deserialize_optional_decimal<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Decimal>, D::Error> {
    let raw: &str = Deserialize::deserialize(d)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.parse::<Decimal>() {
        Ok(val) => Ok(Some(val)),
        Err(_) => Ok(None),
    }
}

fn parse_bitvavo_timestamp(timezone: &str, date: &str, time: &str) -> Result<NaiveDateTime> {
    let tz: Tz = timezone
        .trim()
        .parse()
        .map_err(|_| anyhow!("Unknown Bitvavo timezone '{}'", timezone))?;
    let combined = format!("{} {}", date.trim(), time.trim());
    let local = NaiveDateTime::parse_from_str(&combined, "%Y-%m-%d %H:%M:%S%.f")
        .with_context(|| format!("Failed to parse Bitvavo date/time '{}'", combined))?;
    let dt = tz
        .from_local_datetime(&local)
        .earliest()
        .ok_or_else(|| anyhow!("Non-existent local datetime '{}' in timezone {}", combined, tz))?;
    Ok(dt.naive_utc())
}

impl BitvavoRecord {
    fn counter_amount(&self) -> Result<Amount> {
        if let (Some(curr), Some(amt)) = (
            self.received_paid_currency.as_deref(),
            self.received_paid_amount,
        ) {
            return Ok(Amount::new(amt.abs(), curr.to_uppercase()));
        }
        let quote_curr = self
            .quote_currency
            .as_deref()
            .ok_or_else(|| anyhow!("Bitvavo trade missing Quote Currency / Received / Paid Currency"))?;
        let quote_price = self
            .quote_price
            .ok_or_else(|| anyhow!("Bitvavo trade missing Quote Price / Received / Paid Amount"))?;
        Ok(Amount::new(
            (self.amount.abs() * quote_price).normalize(),
            quote_curr.to_uppercase(),
        ))
    }

    fn into_transaction(self) -> Result<Option<Transaction>> {
        if !self.status.trim().eq_ignore_ascii_case("completed") {
            return Ok(None);
        }

        let timestamp = parse_bitvavo_timestamp(&self.timezone, &self.date, &self.time)?;
        let currency = self.currency.trim().to_uppercase();
        let base_amount = Amount::new(self.amount.abs(), currency);
        let tx_type_lower = self.tx_type.trim().to_ascii_lowercase();

        let mut tx = match tx_type_lower.as_str() {
            "buy" => {
                let counter = self.counter_amount()?;
                Transaction::trade(timestamp, base_amount, counter)
            }
            "sell" => {
                let counter = self.counter_amount()?;
                Transaction::trade(timestamp, counter, base_amount)
            }
            "deposit" => {
                if base_amount.is_fiat() {
                    Transaction::fiat_deposit(timestamp, base_amount)
                } else {
                    Transaction::receive(timestamp, base_amount)
                }
            }
            "withdrawal" => {
                if base_amount.is_fiat() {
                    Transaction::fiat_withdrawal(timestamp, base_amount)
                } else {
                    Transaction::send(timestamp, base_amount)
                }
            }
            "staking" | "fixed_staking" => Transaction::new(timestamp, Operation::Staking(base_amount)),
            "airdrop" | "distribution" => Transaction::new(timestamp, Operation::Airdrop(base_amount)),
            "rebate" => Transaction::new(timestamp, Operation::Cashback(base_amount)),
            "affiliate" | "reward" | "campaign_new_user_incentive" => {
                Transaction::new(timestamp, Operation::Income(base_amount))
            }
            other if other.starts_with("campaign_") => {
                Transaction::new(timestamp, Operation::Income(base_amount))
            }
            "internal_transfer" | "manually_assigned_bitvavo" => {
                if self.amount.is_sign_negative() {
                    if base_amount.is_fiat() {
                        Transaction::fiat_withdrawal(timestamp, base_amount)
                    } else {
                        Transaction::send(timestamp, base_amount)
                    }
                } else if base_amount.is_fiat() {
                    Transaction::fiat_deposit(timestamp, base_amount)
                } else {
                    Transaction::receive(timestamp, base_amount)
                }
            }
            other => {
                return Err(anyhow!("Unsupported Bitvavo transaction type '{}'", other));
            }
        };

        tx.tx_hash = self.transaction_id;

        if tx_type_lower.starts_with("campaign_") {
            tx.description = Some(self.tx_type.trim().to_owned());
        } else if let Some(addr) = self.address {
            tx.description = Some(addr);
        }

        if let (Some(fee), Some(fee_currency)) = (self.fee_amount, self.fee_currency) {
            if !fee.is_zero() {
                tx.fee = Some(Amount::new(fee.abs(), fee_currency.to_uppercase()));
            }
        }

        Ok(Some(tx))
    }
}

fn load_bitvavo_csv(input_path: &Path) -> Result<Vec<Transaction>> {
    let mut rdr = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .from_path(input_path)?;

    let mut transactions = Vec::new();

    for result in rdr.deserialize() {
        let record: BitvavoRecord = result?;
        let date = record.date.clone();
        if let Some(tx) = record
            .into_transaction()
            .map_err(|e| anyhow!("Failed to convert Bitvavo row dated {}: {}", date, e))?
        {
            transactions.push(tx);
        }
    }

    Ok(transactions)
}

const BITVAVO_HEADERS: [&str; 15] = [
    "Timezone",
    "Date",
    "Time",
    "Type",
    "Currency",
    "Amount",
    "Quote Currency",
    "Quote Price",
    "Received / Paid Currency",
    "Received / Paid Amount",
    "Fee currency",
    "Fee amount",
    "Status",
    "Transaction ID",
    "Address",
];

#[distributed_slice(crate::TRANSACTION_SOURCES)]
static BITVAVO_CSV: TransactionSource = TransactionSource {
    id: "BitvavoCsv",
    label: "Bitvavo (CSV)",
    csv: &[CsvSpec {
        headers: &BITVAVO_HEADERS,
        delimiters: &[b','],
        skip_lines: 0,
        trim: csv::Trim::All,
    }],
    detect: None,
    load_sync: Some(load_bitvavo_csv),
    load_async: None,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Operation;
    use csv::StringRecord;
    use rust_decimal_macros::dec;

    fn parse_csv_row(row: &str) -> Result<Option<Transaction>> {
        let headers = StringRecord::from(BITVAVO_HEADERS.as_slice());
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(false)
            .trim(csv::Trim::All)
            .from_reader(row.as_bytes());
        let record_raw = rdr.records().next().unwrap()?;
        let record: BitvavoRecord = record_raw.deserialize(Some(&headers))?;
        record.into_transaction()
    }

    #[test]
    fn buy_with_received_paid_fields() {
        let row = "Europe/Berlin,2025-04-25,08:32:48.849,buy,BTC,0.002989,EUR,16557.812164,EUR,-49.49,EUR,0.330432,Completed,tx-buy-1,";
        let tx = parse_csv_row(row).unwrap().unwrap();
        // Europe/Berlin in April is CEST (UTC+2)
        assert_eq!(
            tx.timestamp,
            NaiveDateTime::parse_from_str("2025-04-25 06:32:48.849", "%Y-%m-%d %H:%M:%S%.f").unwrap()
        );
        match tx.operation {
            Operation::Trade { incoming, outgoing } => {
                assert_eq!(incoming, Amount::new(dec!(0.002989), "BTC".to_owned()));
                assert_eq!(outgoing, Amount::new(dec!(49.49), "EUR".to_owned()));
            }
            other => panic!("expected Trade, got {:?}", other),
        }
        assert_eq!(tx.fee, Some(Amount::new(dec!(0.330432), "EUR".to_owned())));
        assert_eq!(tx.tx_hash.as_deref(), Some("tx-buy-1"));
    }

    #[test]
    fn buy_falls_back_to_quote_price_when_received_paid_non_numeric() {
        let row = "Europe/Berlin,2025-04-25,08:32:48.849,buy,BTC,0.002989,EUR,16557.812164,0xFAKE_ID_003,0xFAKE_ID_004,EUR,0.330432,Completed,0xFAKE_ID_005,";
        let tx = parse_csv_row(row).unwrap().unwrap();
        match tx.operation {
            Operation::Trade { incoming, outgoing } => {
                assert_eq!(incoming, Amount::new(dec!(0.002989), "BTC".to_owned()));
                assert_eq!(outgoing.currency, "EUR");
                assert_eq!(
                    outgoing.quantity,
                    (dec!(0.002989) * dec!(16557.812164)).normalize()
                );
            }
            other => panic!("expected Trade, got {:?}", other),
        }
    }

    #[test]
    fn sell_trade() {
        let row = "Europe/Amsterdam,2025-01-15,12:00:00,sell,ETH,-0.5,EUR,3200.00,EUR,1600.00,EUR,4.00,Completed,tx-sell-1,";
        let tx = parse_csv_row(row).unwrap().unwrap();
        // Europe/Amsterdam in January is CET (UTC+1)
        assert_eq!(
            tx.timestamp,
            NaiveDateTime::parse_from_str("2025-01-15 11:00:00", "%Y-%m-%d %H:%M:%S").unwrap()
        );
        match tx.operation {
            Operation::Trade { incoming, outgoing } => {
                assert_eq!(incoming, Amount::new(dec!(1600.00), "EUR".to_owned()));
                assert_eq!(outgoing, Amount::new(dec!(0.5), "ETH".to_owned()));
            }
            other => panic!("expected Trade, got {:?}", other),
        }
        assert_eq!(tx.fee, Some(Amount::new(dec!(4.00), "EUR".to_owned())));
    }

    #[test]
    fn fiat_deposit_and_withdrawal() {
        let dep = "Europe/Berlin,2024-09-23,20:36:13,deposit,EUR,10004.794905,,,,,EUR,0.000000,Completed,0xFAKE_ID_030,0xFAKE_ID_031";
        let tx_dep = parse_csv_row(dep).unwrap().unwrap();
        assert_eq!(
            tx_dep.operation,
            Operation::FiatDeposit(Amount::new(dec!(10004.794905), "EUR".to_owned()))
        );
        assert!(tx_dep.fee.is_none());

        let wdr = "Europe/Berlin,2024-01-01,21:28:38,withdrawal,EUR,-36.199603,,,,,EUR,0.000000,Completed,0xFAKE_ID_249,0xFAKE_ID_250";
        let tx_wdr = parse_csv_row(wdr).unwrap().unwrap();
        assert_eq!(
            tx_wdr.operation,
            Operation::FiatWithdrawal(Amount::new(dec!(36.199603), "EUR".to_owned()))
        );
        assert!(tx_wdr.fee.is_none());
    }

    #[test]
    fn crypto_withdrawal_with_fee() {
        let row = "Europe/Berlin,2024-09-28,17:13:25,withdrawal,BTC,-0.131304,,,,,BTC,0.000001,Completed,0xFAKE_ID_001,0xFAKE_ID_002";
        let tx = parse_csv_row(row).unwrap().unwrap();
        assert_eq!(
            tx.operation,
            Operation::Send(Amount::new(dec!(0.131304), "BTC".to_owned()))
        );
        assert_eq!(tx.fee, Some(Amount::new(dec!(0.000001), "BTC".to_owned())));
        assert_eq!(tx.description.as_deref(), Some("0xFAKE_ID_002"));
    }

    #[test]
    fn campaign_staking_and_non_completed_skipped() {
        let camp = "Europe/Berlin,2023-07-18,10:01:37,campaign_new_user_incentive,EUR,2.251079,,,,,,,Completed,0xFAKE_ID_275,";
        let tx_camp = parse_csv_row(camp).unwrap().unwrap();
        assert_eq!(
            tx_camp.operation,
            Operation::Income(Amount::new(dec!(2.251079), "EUR".to_owned()))
        );
        assert_eq!(tx_camp.description.as_deref(), Some("campaign_new_user_incentive"));

        let stake = "UTC,2025-02-01,00:00:00,staking,ETH,0.005,,,,,,,Completed,tx-stake-1,";
        let tx_stake = parse_csv_row(stake).unwrap().unwrap();
        assert_eq!(
            tx_stake.operation,
            Operation::Staking(Amount::new(dec!(0.005), "ETH".to_owned()))
        );

        let cancelled = "Europe/Berlin,2025-02-01,10:00:00,withdrawal,BTC,-0.1,,,,,BTC,0.00001,Cancelled,tx-cancel-1,";
        assert!(parse_csv_row(cancelled).unwrap().is_none());
    }
    #[test]
    fn detect_and_load_sample_csv_file() {
        let csv_content = concat!(
            "Timezone,Date,Time,Type,Currency,Amount,Quote Currency,Quote Price,Received / Paid Currency,Received / Paid Amount,Fee currency,Fee amount,Status,Transaction ID,Address\n",
            "Europe/Berlin,2024-09-28,17:13:25,withdrawal,BTC,-0.131304,,,,,BTC,0.000001,Completed,0xFAKE_ID_001,0xFAKE_ID_002\n",
            "Europe/Berlin,2025-04-25,08:32:48.849,buy,BTC,0.002989,EUR,16557.812164,0xFAKE_ID_003,0xFAKE_ID_004,EUR,0.330432,Completed,0xFAKE_ID_005,\n",
            "Europe/Berlin,2024-09-23,20:36:13,deposit,EUR,10004.794905,,,,,EUR,0.000000,Completed,0xFAKE_ID_030,0xFAKE_ID_031\n",
            "Europe/Berlin,2023-07-18,10:01:37,campaign_new_user_incentive,EUR,2.251079,,,,,,,Completed,0xFAKE_ID_275,\n",
        );
        let path = std::env::temp_dir().join("raccoin_test_bitvavo_sample.csv");
        std::fs::write(&path, csv_content).unwrap();

        assert!(BITVAVO_CSV.detect_from_file(&path).unwrap());
        let txs = load_bitvavo_csv(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(txs.len(), 4);
        assert!(matches!(txs[0].operation, Operation::Send(_)));
        assert!(matches!(txs[1].operation, Operation::Trade { .. }));
        assert!(matches!(txs[2].operation, Operation::FiatDeposit(_)));
        assert!(matches!(txs[3].operation, Operation::Income(_)));
    }
}
