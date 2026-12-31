pub(crate) mod ui;

use crate::base::{Operation, Transaction};
use anyhow::{ensure, Context, Result};
use chrono::{
    format::{parse, Parsed, StrftimeItems},
    FixedOffset,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use strum::{Display, EnumIter, EnumString};

pub(crate) const SOURCE_TYPE: &str = "Custom CSV/JSON";

#[derive(
    Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, EnumIter, Display,
)]
#[strum(serialize_all = "title_case")]
pub(crate) enum Field {
    Date,
    Time,
    Type,
    Amount,
    Currency,
    Fee,
    FeeCurrency,
    Value,
    ValueCurrency,
    TransactionId,
    Description,
    Blockchain,
}

#[derive(Debug, Copy, Clone, PartialEq, Serialize, Deserialize, EnumIter, EnumString, Display)]
#[strum(serialize_all = "title_case")]
pub(crate) enum Kind {
    Receive,
    Send,
    Buy,
    Sell,
    Trade,
    Swap,
    FiatDeposit,
    FiatWithdrawal,
    Fee,
    ChainSplit,
    Expense,
    Stolen,
    Lost,
    Burn,
    Income,
    Airdrop,
    Staking,
    Cashback,
    IncomingGift,
    OutgoingGift,
    Spam,
}

/// Only schema information belongs in a shareable template. The source path
/// and a snapshot of the chosen template live with the wallet instead.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mapping {
    pub columns: BTreeMap<Field, String>,
    pub currencies: BTreeMap<Field, String>,
    pub types: BTreeMap<String, Kind>,
    pub date_format: String,
    pub utc_offset: String,
    pub decimal_comma: bool,
}

impl Default for Mapping {
    fn default() -> Self {
        Self {
            columns: BTreeMap::new(),
            currencies: BTreeMap::new(),
            types: BTreeMap::new(),
            date_format: "%Y-%m-%d %H:%M:%S".into(),
            utc_offset: "+00:00".into(),
            decimal_comma: false,
        }
    }
}

#[derive(PartialEq)]
struct Cell {
    text: String,
    numeric: bool,
}

impl Cell {
    fn json(value: &RawValue) -> Result<Self> {
        // Parse number literals from their original bytes, never through f64.
        let raw = value.get();
        let (text, numeric) = match raw.as_bytes()[0] {
            b'n' => (String::new(), false),
            b'"' => (
                serde_json::from_str::<String>(raw)?.trim().to_owned(),
                false,
            ),
            b'{' | b'[' => anyhow::bail!("Expected flat JSON transaction objects"),
            _ => (raw.to_owned(), !matches!(raw, "true" | "false")),
        };
        Ok(Self { text, numeric })
    }
}

type Row = BTreeMap<String, Cell>;

#[derive(PartialEq)]
pub(crate) struct Table {
    pub headers: Vec<String>,
    rows: Vec<Row>,
}

impl Table {
    pub fn read(path: &Path) -> Result<Self> {
        let data = fs::read(path)?;
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            Self::json(&data)
        } else {
            Self::csv(&data)
        }
    }

    fn json(data: &[u8]) -> Result<Self> {
        let records: Vec<BTreeMap<String, &RawValue>> =
            serde_json::from_slice(data).context("Expected a JSON array of transaction objects")?;
        let rows = records
            .into_iter()
            .map(|record| {
                record
                    .into_iter()
                    .map(|(key, raw)| Ok((key, Cell::json(raw)?)))
                    .collect::<Result<Row>>()
            })
            .collect::<Result<Vec<_>>>()?;
        let headers = rows.iter().flat_map(Row::keys).collect::<BTreeSet<_>>();
        ensure!(!headers.is_empty(), "No JSON fields to import");
        ensure!(
            headers.iter().all(|key| !key.trim().is_empty()),
            "Empty JSON field name"
        );
        Ok(Self {
            headers: headers.into_iter().cloned().collect(),
            rows,
        })
    }

    fn csv(data: &[u8]) -> Result<Self> {
        let mut reader = b",;\t|"
            .iter()
            .map(|&delimiter| {
                let mut reader = csv::ReaderBuilder::new()
                    .delimiter(delimiter)
                    .trim(csv::Trim::All)
                    .from_reader(data);
                (reader.headers().map_or(0, |headers| headers.len()), reader)
            })
            .max_by_key(|(width, _)| *width)
            .map(|(_, reader)| reader)
            .context("Missing CSV header")?;
        let headers: Vec<_> = reader.headers()?.iter().map(str::to_owned).collect();
        ensure!(
            headers.iter().all(|s| !s.is_empty())
                && headers.iter().collect::<BTreeSet<_>>().len() == headers.len(),
            "CSV column names must be unique and non-empty"
        );
        let rows = reader
            .records()
            .map(|record| {
                let record = record?;
                Ok(headers
                    .iter()
                    .cloned()
                    .zip(record.iter().map(|s| Cell {
                        text: s.into(),
                        numeric: false,
                    }))
                    .collect())
            })
            .collect::<Result<Vec<Row>>>()?;
        ensure!(!rows.is_empty(), "No CSV records to import");
        Ok(Self { headers, rows })
    }

    pub fn sample(&self, column: &str) -> String {
        self.rows
            .iter()
            .filter_map(|row| row.get(column))
            .map(|cell| cell.text.clone())
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    }

    pub fn types(&self, column: Option<&String>) -> BTreeSet<String> {
        match column {
            Some(column) => self
                .rows
                .iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.text.clone())
                .collect(),
            None => BTreeSet::from([String::new()]),
        }
    }

    pub fn validate_columns(&self, mapping: &Mapping) -> Result<()> {
        for (field, name) in &mapping.columns {
            ensure!(
                self.headers.contains(name),
                "{field}: missing column '{name}'"
            );
        }
        Ok(())
    }

    pub fn convert(&self, mapping: &Mapping) -> Result<Vec<Transaction>> {
        self.validate_columns(mapping)?;
        let offset: FixedOffset = mapping
            .utc_offset
            .parse()
            .context("Use a UTC offset like +02:00")?;
        self.rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                mapping
                    .convert_row(row, offset)
                    .with_context(|| format!("Record {}", index + 1))
            })
            .collect()
    }
}

impl Mapping {
    fn convert_row(&self, row: &Row, offset: FixedOffset) -> Result<Transaction> {
        use Field::*;
        let cell = |field| self.columns.get(&field).and_then(|name| row.get(name));
        let get = |field| {
            cell(field)
                .map(|cell| cell.text.clone())
                .filter(|s| !s.is_empty())
        };
        let required = |field| get(field).with_context(|| format!("Missing {field}"));
        let mut date = required(Date)?;
        if self.columns.contains_key(&Time) {
            date.push(' ');
            date.push_str(&required(Time)?);
        }
        let mut parsed = Parsed::new();
        parse(&mut parsed, &date, StrftimeItems::new(&self.date_format))
            .with_context(|| format!("Date/time does not match {}", self.date_format))?;
        if parsed.offset().is_none() && parsed.timestamp().is_none() {
            parsed.set_offset(i64::from(offset.local_minus_utc()))?;
        }
        let timestamp = parsed
            .to_datetime()
            .context("Invalid or incomplete timestamp")?
            .naive_utc();
        let label = if self.columns.contains_key(&Type) {
            required(Type)?
        } else {
            String::new()
        };
        let kind = self
            .types
            .get(&label)
            .with_context(|| format!("Choose an operation for '{label}'"))?;

        let amount = |field, unit| -> Result<crate::base::Amount> {
            let mut raw = required(field)?;
            let comma = self.decimal_comma && !cell(field).is_some_and(|cell| cell.numeric);
            ensure!(
                !raw.contains(if comma { '.' } else { ',' }) && !raw.contains('_'),
                "{field}: unexpected separator; remove grouping or change the decimal mark"
            );
            if comma {
                raw = raw.replace(',', ".");
            }
            let mut quantity =
                Decimal::from_str_exact(&raw).with_context(|| format!("Invalid {field}"))?;
            ensure!(
                !quantity.is_sign_negative(),
                "{field}: use positive amounts and specify the operation"
            );
            let mut currency = if self.columns.contains_key(&unit) {
                required(unit)?
            } else {
                self.currencies
                    .get(&unit)
                    .filter(|s| !s.is_empty())
                    .with_context(|| format!("Missing {unit}"))?
                    .clone()
            };
            let scale = match currency.to_ascii_lowercase().as_str() {
                "sat" | "sats" => 8,
                "msat" | "msats" => 11,
                _ => 0,
            };
            if scale != 0 {
                ensure!(
                    quantity.fract().is_zero(),
                    "{field}: expected whole {currency}"
                );
                quantity = quantity.normalize();
                quantity.set_scale(scale)?;
                currency = "BTC".into();
            }
            Ok(crate::base::Amount::new(quantity, currency))
        };
        let base = amount(Amount, Currency)?;
        ensure!(!base.is_zero(), "Amount must not be zero");
        let mut value = get(Value)
            .map(|_| amount(Value, ValueCurrency))
            .transpose()?;
        let mut counter = || {
            value
                .take()
                .filter(|v| !v.is_zero())
                .context("Trade or swap requires a nonzero Value")
        };
        let operation = match kind {
            Kind::Receive => Operation::Receive(base),
            Kind::Send => Operation::Send(base),
            Kind::Buy => Operation::Buy(base),
            Kind::Sell => Operation::Sell(base),
            Kind::Trade => Operation::Trade {
                incoming: base,
                outgoing: counter()?,
            },
            Kind::Swap => Operation::Swap {
                incoming: base,
                outgoing: counter()?,
            },
            Kind::FiatDeposit => Operation::FiatDeposit(base),
            Kind::FiatWithdrawal => Operation::FiatWithdrawal(base),
            Kind::Fee => Operation::Fee(base),
            Kind::ChainSplit => Operation::ChainSplit(base),
            Kind::Expense => Operation::Expense(base),
            Kind::Stolen => Operation::Stolen(base),
            Kind::Lost => Operation::Lost(base),
            Kind::Burn => Operation::Burn(base),
            Kind::Income => Operation::Income(base),
            Kind::Airdrop => Operation::Airdrop(base),
            Kind::Staking => Operation::Staking(base),
            Kind::Cashback => Operation::Cashback(base),
            Kind::IncomingGift => Operation::IncomingGift(base),
            Kind::OutgoingGift => Operation::OutgoingGift(base),
            Kind::Spam => Operation::Spam(base),
        };
        let mut tx = Transaction::new(timestamp, operation);
        tx.value = value;
        tx.fee = get(Fee).map(|_| amount(Fee, FeeCurrency)).transpose()?;
        tx.tx_hash = get(TransactionId);
        tx.description = get(Description);
        tx.blockchain = get(Blockchain);
        Ok(tx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::Amount;
    use rust_decimal_macros::dec;

    fn statement() -> Mapping {
        Mapping {
            columns: BTreeMap::from([
                (Field::Date, "when".into()),
                (Field::Type, "kind".into()),
                (Field::Amount, "amount".into()),
                (Field::Currency, "unit".into()),
                (Field::Description, "memo".into()),
            ]),
            types: BTreeMap::from([("in".into(), Kind::Receive), ("out".into(), Kind::Send)]),
            decimal_comma: true,
            ..Mapping::default()
        }
    }

    #[test]
    fn template_reuses_names_not_positions_and_excludes_private_data() -> Result<()> {
        let csv =
            Table::csv(b"when;kind;amount;unit;memo\n2026-07-01 12:00:00;in;0,001;BTC;private\n")?;
        let mapping = statement();
        let tx = &csv.convert(&mapping)?[0];
        assert_eq!(
            tx.operation,
            Operation::Receive(Amount::new(dec!(0.001), "BTC".into()))
        );
        assert_eq!(tx.description.as_deref(), Some("private"));
        let template = serde_json::to_string(&mapping)?;
        assert!(!template.contains("private"));
        let json = Table::json(br#"[{"unit":"ETH","memo":null,"amount":1.0000000000000000001,"kind":"out","when":"2026-08-01 12:00:00"}]"#)?;
        let tx = &json.convert(&serde_json::from_str(&template)?)?[0];
        assert_eq!(
            tx.operation,
            Operation::Send(Amount::new(dec!(1.0000000000000000001), "ETH".into()))
        );
        assert_eq!(tx.description, None);
        Ok(())
    }

    #[test]
    fn split_timestamp_and_integer_units_preserve_millisatoshis() -> Result<()> {
        let table = Table::csv(
            b"day,time,sent,fee\n2027-01-01,00:00:01,2100,1250\n2027-01-01,09:00:00,1,1\n",
        )?;
        let mapping = Mapping {
            columns: BTreeMap::from([
                (Field::Date, "day".into()),
                (Field::Time, "time".into()),
                (Field::Amount, "sent".into()),
                (Field::Fee, "fee".into()),
            ]),
            currencies: BTreeMap::from([
                (Field::Currency, "sat".into()),
                (Field::FeeCurrency, "msat".into()),
            ]),
            types: BTreeMap::from([(String::new(), Kind::Send)]),
            utc_offset: "+09:00".into(),
            ..Mapping::default()
        };
        let txs = table.convert(&mapping)?;
        assert_eq!(txs[0].timestamp.to_string(), "2026-12-31 15:00:01");
        assert_eq!(
            txs[0].operation,
            Operation::Send(Amount::from_satoshis(2100))
        );
        assert_eq!(
            txs[0].fee,
            Some(Amount::new(dec!(0.0000000125), "BTC".into()))
        );
        assert_eq!(txs[1].timestamp.to_string(), "2027-01-01 00:00:00");
        assert_eq!(
            txs[1].fee,
            Some(Amount::new(dec!(0.00000000001), "BTC".into()))
        );
        Ok(())
    }

    #[test]
    fn an_explicit_offset_takes_precedence_over_the_default() -> Result<()> {
        let table =
            Table::csv(b"when;kind;amount;unit;memo\n2026-08-07T01:05:00+02:00;in;0,001;BTC;\n")?;
        let mut mapping = statement();
        mapping.date_format = "%+".into();
        assert_eq!(
            table.convert(&mapping)?[0].timestamp.to_string(),
            "2026-08-06 23:05:00"
        );
        Ok(())
    }

    #[test]
    fn invalid_record_rejects_the_batch_and_identifies_the_record() -> Result<()> {
        for (kind, amount, expected) in [
            ("in", "0.001", "separator"),
            ("in", "0,0,1", "Invalid Amount"),
            ("in", "-1", "positive"),
            ("unknown", "2", "unknown"),
        ] {
            let data = format!("when;kind;amount;unit;memo\n2026-07-01 12:00:00;in;1;BTC;\n2026-07-02 12:00:00;{kind};{amount};BTC;\n");
            let error = Table::csv(data.as_bytes())?
                .convert(&statement())
                .unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains("Record 2") && message.contains(expected),
                "{message}"
            );
        }
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_headers_and_incomplete_trades() -> Result<()> {
        assert!(Table::csv(b"amount,amount\n10,20\n").is_err());
        let table = Table::json(br#"[{"when":"2026-01-01 00:00:00","kind":"swap","amount":"1,2","unit":"ETH","memo":"","paid":"0,5"}]"#)?;
        let mut mapping = statement();
        mapping.types.insert("swap".into(), Kind::Trade);
        assert!(table.convert(&mapping).is_err());
        mapping.columns.insert(Field::Value, "paid".into());
        mapping
            .currencies
            .insert(Field::ValueCurrency, "BTC".into());
        let tx = &table.convert(&mapping)?[0];
        assert_eq!(
            tx.operation,
            Operation::Trade {
                incoming: Amount::new(dec!(1.2), "ETH".into()),
                outgoing: Amount::new(dec!(0.5), "BTC".into()),
            }
        );
        assert_eq!(tx.value, None);
        Ok(())
    }
}
