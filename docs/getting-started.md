---
layout: page
title: Getting Started
permalink: /getting-started/
---

## Create a Portfolio

After [downloading Raccoin](index.md) and launching it for the first time, we
are greeted with the welcome screen.

![Raccoin Welcome](/screenshots/raccoin-welcome.png)

Click on "New Portfolio" and choose where to save the portfolio JSON file. The
portfolio will be automatically saved each time it is modified.

## Add a Wallet

Switch to the "Wallets" page and add your first wallet, by typing its name and
pressing <kbd>Enter</kbd>.

![Wallets Page](/screenshots/raccoin-wallets-0.2.png)

Generally, you'll want to set up a wallet for each individual location where you
are holding currencies, but a single wallet can hold multiple currencies (as is
typical for exchanges).

A single wallet can also import transactions from multiple sources, which is
often required since the files exported from an exchange might only cover a
subset of the relavant transactions.

## Add a Source

A wallet is just a name for a group of transaction sources. To add transactions
to your wallet, choose **Add Source**. Use **CSV file** for one of the
[built-in formats](/reference); the format will be detected automatically.

### Import a custom CSV or JSON file

Choose **CSV/JSON assistant** for a CSV with unique headers (comma, semicolon,
tab or pipe separated) or a JSON array of flat objects. For example:

```csv
date;time;action;quantity;unit;fee
2026-01-02;14:05:06;payment;0,001;BTC;1250
```

1. Select `date` for Date and `time` for Time. For a combined timestamp,
   map only Date. The [format](https://docs.rs/chrono/latest/chrono/format/strftime/index.html)
   applies to the two fields joined by a space. Set the fixed UTC offset of
   the export, e.g. `+01:00` for one hour ahead of UTC. Use `%+` for RFC 3339
   timestamps; their own offsets take precedence.
2. Map Type to `action` and choose **Send** for `payment`. Without a Type
   column, select a single operation for all records.
3. Map Amount to `quantity`, Currency to `unit` and Fee to `fee`. Leave Fee
   Currency unmapped and type `msat` as its fixed unit. `sat` and `msat`
   require integers and are converted to BTC. Choose **Decimal comma** for
   this export. Use positive amounts without thousands separators; numeric
   JSON literals always use a decimal point.
4. **Preview** validates the whole file before **Add source** is enabled.
   For trades and swaps, Amount is received and Value is spent. For other
   operations Value is an optional valuation.

**Save template** defaults to the `imports` folder in your Raccoin user
configuration directory. **Load template** applies it by column name to a
different export, even in another portfolio. Templates contain column names,
fixed currencies, formats and type labels, not file paths or transaction
rows. Review the labels before sharing. A copy of the mapping is kept in
the portfolio, so editing a template does not change existing sources.

> If your specific CSV file format is not supported, please [open an
> issue](https://github.com/bjorn/raccoin/issues) describing the contents of
> that file and its origins! It is usually very easy to add support for
> additional formats.

## See Balances and Transactions

Now that you have added a wallet and at least one source of transactions, you
can see the resulting current balance on the Portfolio page. You can also see
the individual transactions on the Transactions page.

![Transactions Page](/screenshots/raccoin-transactions-0.2.png)

### Filtering Transactions

The transactions can be filtered in various ways.

The filter input above the transactions can be used to filter transaction by
their description or hash. The warning button can be used to show only those
transactions that triggered a warning, if there are any.

To filter transactions by wallet, go to the Wallets page and click on the badge
showing the number of transactions in that wallet.

To filter transaction by currency, go to the Portfolio page or the Reports page
and click the currency you want to filter on.

## Tax Reports

A report is generated for every year in which transactions occurred. There is
also an "All Time" report, which covers the entire history.

![Reports Page](/screenshots/raccoin-reports-0.2.png)

There are currently two types of reports. You can switch between them using the
combo box.

Individual reports can be exported using the "Export" button, but you can also
export all available reports to a chosen directory using the "Export All"
button.

### Report Summary

The report summary displays the starting balance and ending balance for each
currency you were holding during the selected time period. It also displays how
much of that currency you have disposed, what the base cost for that amount was
and the proceeds obtained by the disposal. We also see the capital profit or
loss, calculated by subtracting the cost and fees from the proceeds. Finally,
the income displays the total income, valued in fiat, generated in the given
currency.

### Capital Gain Report

This report displays all the individual capital gain events that happened during
the selected time period.
