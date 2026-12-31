use super::{Field, Kind, Mapping, Table};
use crate::{App, WalletSource};
use anyhow::{ensure, Context, Result};
use raccoin_ui::{AppWindow, ImportField, ImportType, ImportWizard};
use rfd::FileDialog;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};
use strum::IntoEnumIterator;

struct Session {
    wallet: usize,
    path: PathBuf,
    table: Table,
}

fn strings(values: impl Iterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values.map(SharedString::from).collect::<Vec<_>>(),
    ))
}

fn set_types(wizard: &ImportWizard, table: &Table, column: Option<&String>, mapping: &Mapping) {
    let types = table
        .types(column)
        .into_iter()
        .map(|label| {
            let operation = mapping
                .types
                .get(&label)
                .and_then(|kind| Kind::iter().position(|k| k == *kind))
                .map_or(0, |i| i as i32 + 1);
            ImportType {
                label: label.into(),
                operation,
            }
        })
        .collect::<Vec<_>>();
    wizard.set_types(ModelRc::new(VecModel::from(types)));
}

fn set_columns(wizard: &ImportWizard, table: &Table) {
    wizard.set_columns(strings(
        std::iter::once("—".into()).chain(table.headers.iter().cloned()),
    ));
    wizard.set_examples(strings(
        std::iter::once(String::new()).chain(table.headers.iter().map(|c| table.sample(c))),
    ));
}

fn set_mapping(wizard: &ImportWizard, table: &Table, mapping: Mapping) -> Result<()> {
    table.validate_columns(&mapping)?;
    wizard.invoke_changed();
    set_types(wizard, table, mapping.columns.get(&Field::Type), &mapping);
    let fields = Field::iter()
        .map(|field| ImportField {
            label: field.to_string().into(),
            column: mapping
                .columns
                .get(&field)
                .and_then(|name| table.headers.iter().position(|s| s == name))
                .map_or(0, |i| i as i32 + 1),
            fixed: mapping
                .currencies
                .get(&field)
                .cloned()
                .unwrap_or_default()
                .into(),
            is_type: field == Field::Type,
            is_currency: matches!(
                field,
                Field::Currency | Field::FeeCurrency | Field::ValueCurrency
            ),
        })
        .collect::<Vec<_>>();
    wizard.set_fields(ModelRc::new(VecModel::from(fields)));
    wizard.set_utc_offset(mapping.utc_offset.into());
    wizard.set_date_format(mapping.date_format.into());
    wizard.set_decimal_comma(mapping.decimal_comma);
    Ok(())
}

fn get_mapping(wizard: &ImportWizard) -> Result<Mapping> {
    let mut mapping = Mapping {
        date_format: wizard.get_date_format().to_string(),
        utc_offset: wizard.get_utc_offset().trim().to_owned(),
        decimal_comma: wizard.get_decimal_comma(),
        ..Mapping::default()
    };
    for (field, input) in Field::iter().zip(wizard.get_fields().iter()) {
        if input.column > 0 {
            let column = wizard
                .get_columns()
                .row_data(input.column as usize)
                .context("Invalid column")?;
            mapping.columns.insert(field, column.to_string());
        } else if input.is_currency && !input.fixed.trim().is_empty() {
            mapping
                .currencies
                .insert(field, input.fixed.trim().to_owned());
        }
    }
    for item in wizard.get_types().iter() {
        ensure!(
            item.operation > 0,
            "Choose an operation for each transaction type"
        );
        let operation = Kind::iter()
            .nth(item.operation as usize - 1)
            .context("Invalid operation")?;
        mapping.types.insert(item.label.to_string(), operation);
    }
    Ok(mapping)
}

fn template_dialog(app: &App) -> Result<FileDialog> {
    let dir = app
        .project_dirs
        .as_ref()
        .context("Missing configuration directory")?
        .config_local_dir()
        .join("imports");
    fs::create_dir_all(&dir)?;
    Ok(FileDialog::new()
        .set_directory(dir)
        .add_filter("Import template", &["json"]))
}

fn preview(wizard: &ImportWizard, table: &Table) -> Result<()> {
    use std::fmt::Write;
    let transactions = table.convert(&get_mapping(wizard)?)?;
    let mut output = format!(
        "{} records validated. First transactions (UTC):",
        transactions.len()
    );
    for tx in transactions.iter().take(3) {
        let (incoming, outgoing) = tx.incoming_outgoing();
        write!(output, "\n{}", tx.timestamp)?;
        if let Some(incoming) = incoming {
            write!(output, "   +{incoming}")?;
        }
        if let Some(outgoing) = outgoing {
            write!(output, "   −{outgoing}")?;
        }
        if let Some(fee) = &tx.fee {
            write!(output, "   fee {fee}")?;
        }
        if let Some(value) = &tx.value {
            write!(output, "   value {value}")?;
        }
    }
    wizard.set_feedback(output.into());
    wizard.set_valid(true);
    Ok(())
}

pub(crate) fn initialize(window: &AppWindow, app: Rc<RefCell<App>>) {
    let wizard = window.global::<ImportWizard>();
    let session = Rc::new(RefCell::new(None::<Session>));
    wizard.set_operations(strings(
        std::iter::once("Choose…".into()).chain(Kind::iter().map(|k| k.to_string())),
    ));
    wizard.on_open({
        let app = app.clone();
        let session = session.clone();
        move |wallet| {
            let mut dialog = FileDialog::new().add_filter("Transaction files", &["csv", "json"]);
            if let Some(dir) = &app.borrow().state.last_source_directory {
                dialog = dialog.set_directory(dir);
            }
            let Some(path) = dialog.pick_file() else {
                return;
            };
            let app = app.borrow();
            let window = app.ui();
            let wizard = window.global::<ImportWizard>();
            let table = match Table::read(&path) {
                Ok(table) => table,
                Err(error) => return app.report_error(&format!("{error:#}")),
            };
            set_columns(&wizard, &table);
            if let Err(error) = set_mapping(&wizard, &table, Mapping::default()) {
                return app.report_error(&format!("{error:#}"));
            }
            wizard.set_filename(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into(),
            );
            *session.borrow_mut() = Some(Session {
                wallet: wallet as usize,
                path,
                table,
            });
        }
    });
    wizard.on_cancel({
        let window = window.as_weak();
        let session = session.clone();
        move || {
            session.borrow_mut().take();
            let window = window.unwrap();
            let wizard = window.global::<ImportWizard>();
            wizard.set_filename("".into());
            wizard.set_examples(ModelRc::default());
            wizard.set_types(ModelRc::default());
            wizard.invoke_changed();
        }
    });
    wizard.on_map_types({
        let window = window.as_weak();
        let session = session.clone();
        move |index| {
            if let Some(session) = session.borrow().as_ref() {
                let table = &session.table;
                let column = table.headers.get((index - 1) as usize);
                set_types(
                    &window.unwrap().global::<ImportWizard>(),
                    table,
                    column,
                    &Mapping::default(),
                );
            }
        }
    });
    let action = |run: fn(&ImportWizard, &Session, &mut App) -> Result<()>| {
        let app = app.clone();
        let session = session.clone();
        move || {
            let window = app.borrow().ui();
            let wizard = window.global::<ImportWizard>();
            let current = session.borrow();
            let Some(current) = current.as_ref() else {
                return;
            };
            if let Err(error) = run(&wizard, current, &mut app.borrow_mut()) {
                wizard.set_valid(false);
                wizard.set_feedback(format!("{error:#}").into());
            }
        }
    };
    wizard.on_preview(action(|wizard, session, _| preview(wizard, &session.table)));
    wizard.on_load_template(action(|wizard, session, app| {
        if let Some(path) = template_dialog(app)?.pick_file() {
            set_mapping(
                wizard,
                &session.table,
                serde_json::from_slice(&fs::read(path)?)?,
            )?;
        }
        Ok(())
    }));
    wizard.on_save_template(action(|wizard, session, app| {
        let mapping = get_mapping(wizard)?;
        session.table.convert(&mapping)?;
        if let Some(path) = template_dialog(app)?
            .set_file_name("mapping.json")
            .save_file()
        {
            ensure!(
                path != session.path,
                "Choose a file other than the transaction export"
            );
            fs::write(path, serde_json::to_vec_pretty(&mapping)?)?;
        }
        Ok(())
    }));
    wizard.on_add({
        let add = action(|wizard, session, app| {
            let mapping = get_mapping(wizard)?;
            ensure!(
                Table::read(&session.path)? == session.table,
                "The export changed. Reopen it to preview the new records."
            );
            session.table.convert(&mapping)?;
            let wallet = app
                .portfolio
                .wallets
                .get_mut(session.wallet)
                .context("Wallet not found")?;
            wallet.sources.push(WalletSource {
                source_type: super::SOURCE_TYPE.into(),
                path: session.path.to_string_lossy().into_owned(),
                full_path: session.path.clone(),
                mapping: Some(mapping),
                name: String::new(),
                enabled: true,
                transactions: Vec::new(),
                transaction_count: 0,
            });
            app.state.last_source_directory = session.path.parent().map(PathBuf::from);
            app.refresh_transactions();
            app.refresh_ui();
            app.save_portfolio(None);
            wizard.set_filename("".into());
            Ok(())
        });
        let window = window.as_weak();
        move || {
            add();
            let window = window.unwrap();
            let wizard = window.global::<ImportWizard>();
            if wizard.get_filename().is_empty() {
                wizard.invoke_cancel();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn loading_a_template_restores_the_form_and_invalidates_old_previews() -> Result<()> {
        i_slint_backend_testing::init_no_event_loop();
        let window = AppWindow::new()?;
        let wizard = window.global::<ImportWizard>();
        let table = Table::csv(b"qty;day;action\n0,001;2026-07-01 12:00:00;credit\n")?;
        let mapping = Mapping {
            columns: BTreeMap::from([
                (Field::Date, "day".into()),
                (Field::Type, "action".into()),
                (Field::Amount, "qty".into()),
            ]),
            currencies: BTreeMap::from([(Field::Currency, "BTC".into())]),
            types: BTreeMap::from([("credit".into(), Kind::Receive)]),
            decimal_comma: true,
            ..Mapping::default()
        };
        set_columns(&wizard, &table);
        let template = serde_json::to_string(&mapping)?;
        set_mapping(&wizard, &table, serde_json::from_str(&template)?)?;
        assert_eq!(get_mapping(&wizard)?, mapping);
        preview(&wizard, &table)?;
        assert!(wizard.get_valid());
        assert!(wizard.get_feedback().contains("+0.001 BTC"));
        set_mapping(&wizard, &table, Mapping::default())?;
        assert!(!wizard.get_valid());
        assert!(preview(&wizard, &table).is_err());
        Ok(())
    }
}
