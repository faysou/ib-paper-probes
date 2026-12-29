use std::collections::{BTreeMap, BTreeSet};

use ibapi::{
    Client,
    accounts::{AccountUpdateMulti, LedgerOnly},
    notices::TwsLink,
    orders::{ApiOnly, ExecutionFilter, ExecutionSide, Executions, Orders, pair_executions},
    prelude::{StreamExt as _, SubscriptionItem},
};
use nautilus_common::live::get_runtime;
use nautilus_core::UnixNanos;
use nautilus_interactive_brokers::execution::parse::parse_execution_ts;
use nautilus_model::enums::OrderSide;
use rust_decimal::{Decimal, prelude::FromPrimitive as _};

use crate::{
    ACCOUNT, LEDGER_INTERVAL, SNAPSHOT_TIMEOUT,
    fill::FX_FILL_SIZE,
    record::{Evidence, amounts_text, line},
    session::{ClientIds, address},
};

pub(crate) fn verify_cut_fill_cash(
    ids: ClientIds,
    before: CashBalances,
    fill_race: bool,
    evidence: &Evidence,
) -> anyhow::Result<()> {
    let refs = evidence
        .orders
        .iter()
        .filter(|(_, order)| matches!(order.tag, "cut-fill-entry" | "cut-fill-exit"))
        .map(|(id, _)| id.to_string())
        .collect();
    let (after, flow) = match get_runtime().block_on(cut_fill_balance(ids, false, Some(&refs))) {
        // A single entry still has its cash checked when TWS cannot list the executions
        Err(e) if !fill_race => {
            line(&format!("FILL PROBE listing failed: {e:#}"));
            get_runtime().block_on(cut_fill_balance(ids, false, None))?
        }
        result => result?,
    };
    let restored = before.eur == after.eur;
    line(&format!("FILL PROBE ending EUR cash={}", after.eur));
    line(&format!("FILL PROBE EUR cash restored={restored}"));
    anyhow::ensure!(
        restored,
        "Fill probe EUR cash differs from its starting quantity"
    );
    if let Some((eur_flow, usd_flow)) = flow {
        line(&format!(
            "FILL PROBE owned execution cash flow EUR={eur_flow} USD={usd_flow} including fees"
        ));
        if let (Some(before_usd), Some(after_usd)) = (before.usd, after.usd) {
            let usd_delta = after_usd - before_usd;
            line(&format!(
                "FILL PROBE ending USD cash={after_usd} account change={usd_delta}"
            ));
        }
        anyhow::ensure!(
            eur_flow.is_zero(),
            "Fill probe owned executions do not net to zero EUR"
        );
    }
    Ok(())
}

pub(crate) async fn cut_fill_at_tws(
    ids: ClientIds,
    entries: &BTreeMap<String, (OrderSide, Option<f64>)>,
    cash_before: Decimal,
) -> anyhow::Result<Option<f64>> {
    let account = ACCOUNT.get().expect("configured paper account");
    // The regular outage snapshot uses ids.check concurrently.
    let witness = Client::connect(&address(), ids.check + 1).await?;
    anyhow::ensure!(
        witness.handshake_managed_accounts() == [account.as_str()],
        "Fill probe paper account mismatch"
    );
    let mut open = witness.all_open_orders().await?;
    if open.collect_to_end_within(SNAPSHOT_TIMEOUT).await?.iter().any(|row| {
        matches!(row, Orders::OpenOrder(data) if data.order.account == *account && entries.contains_key(&data.order.order_ref))
    }) {
        return Ok(None);
    }

    let mut completed = witness.completed_orders(ApiOnly::No).await?;
    let mut terminal = BTreeMap::new();
    for row in completed.collect_to_end_within(SNAPSHOT_TIMEOUT).await? {
        let reference = row.order.order_ref.clone();
        if row.order.account == *account && entries.contains_key(&reference) {
            let status = row.status();
            if status.perm_id <= 0 || !status.status.is_terminal() {
                return Ok(None);
            }
            anyhow::ensure!(
                terminal.insert(reference, status).is_none(),
                "Multiple completed rows for one entry"
            );
        }
    }
    let mut executions = witness
        .executions(ExecutionFilter {
            client_id: Some(ids.exec),
            account: account.clone(),
            ..Default::default()
        })
        .await?;
    let mut fills = BTreeMap::<_, BTreeMap<_, _>>::new();
    for item in executions.collect_to_end_within(SNAPSHOT_TIMEOUT).await? {
        if let Executions::ExecutionData(row) = item {
            let execution = row.execution;
            if execution.account == *account && execution.client_id == ids.exec {
                let reference = terminal
                    .iter()
                    .find_map(|(reference, status)| {
                        (execution.perm_id == status.perm_id).then_some(reference)
                    })
                    .or_else(|| {
                        entries
                            .get_key_value(&execution.order_ref)
                            .map(|(reference, _)| reference)
                    });
                if let Some(reference) = reference {
                    fills
                        .entry(reference)
                        .or_default()
                        .insert(execution.execution_id.clone(), execution);
                }
            }
        }
    }

    let mut total = 0.0;
    for (reference, (side, local)) in entries {
        let direction = if *side == OrderSide::Buy { 1.0 } else { -1.0 };
        let expected_side = if *side == OrderSide::Buy {
            ExecutionSide::Bought
        } else {
            ExecutionSide::Sold
        };
        if fills
            .get(reference)
            .is_some_and(|rows| rows.values().any(|row| row.side != expected_side))
        {
            return Ok(None);
        }
        let filled: f64 = fills
            .get(reference)
            .into_iter()
            .flat_map(|rows| rows.values())
            .map(|execution| execution.shares)
            .sum();
        let confirmed = terminal
            .get(reference)
            .map(|status| status.filled)
            .or(*local);
        if confirmed != Some(filled) || !(0.0..=f64::from(FX_FILL_SIZE)).contains(&filled) {
            return Ok(None);
        }
        total += filled * direction;
    }
    let cash = eur_cash_balance(&witness).await?;
    let quantity = Decimal::from_f64(total).expect("validated EUR/USD fill quantity");
    if cash - cash_before != quantity {
        return Ok(None);
    }
    for (reference, executions) in fills {
        for execution in executions.values() {
            let executed = parse_execution_ts(execution, UnixNanos::default())?;
            anyhow::ensure!(
                executed != UnixNanos::default(),
                "IB execution time names an unknown time zone"
            );
            line(&format!(
                "FILL PROBE TWS execution={} executed={} ref={reference}",
                execution.execution_id,
                executed.to_rfc3339()
            ));
        }
    }
    for (reference, status) in terminal {
        line(&format!(
            "FILL PROBE TWS terminal perm={} status={} filled={} EUR cash={cash} ref={reference}",
            status.perm_id,
            status.status.as_str(),
            status.filled,
        ));
    }
    Ok(Some(total))
}

pub(crate) async fn cut_fill_balance(
    ids: ClientIds,
    before: bool,
    refs: Option<&BTreeSet<String>>,
) -> anyhow::Result<(CashBalances, Option<(Decimal, Decimal)>)> {
    tokio::time::timeout(SNAPSHOT_TIMEOUT, async {
        let witness = Client::connect(&address(), ids.check).await?;
        let account = ACCOUNT.get().expect("configured paper account");
        anyhow::ensure!(
            witness.handshake_managed_accounts() == [account.as_str()],
            "Fill probe paper account mismatch"
        );
        anyhow::ensure!(
            !matches!(witness.link_state().tws, TwsLink::Lost { .. }),
            "Fill probe TWS link is down"
        );
        if before {
            let mut open = witness.all_open_orders().await?;
            for item in open.collect_to_end_within(SNAPSHOT_TIMEOUT).await? {
                if let Orders::OpenOrder(row) = item {
                    anyhow::ensure!(
                        row.order.client_id != ids.exec
                            && !(row.contract.symbol.as_str() == "EUR"
                                && row.contract.currency.as_str() == "USD"
                                && row.contract.security_type
                                    == Some(ibapi::contracts::SecurityType::ForexPair)),
                        "Existing order conflicts with the fill probe"
                    );
                }
            }
        }
        let flow = if let Some(refs) = refs {
            Some(cut_fill_cash_flow(&witness, ids.exec, account, refs).await?)
        } else {
            None
        };
        Ok((fx_cash_balances(&witness).await?, flow))
    })
    .await?
}

pub(crate) async fn eur_cash_balance(client: &Client) -> anyhow::Result<Decimal> {
    Ok(fx_cash_balances(client).await?.eur)
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct CashBalances {
    pub(crate) eur: Decimal,
    pub(crate) usd: Option<Decimal>,
}

pub(crate) async fn fx_cash_balances(client: &Client) -> anyhow::Result<CashBalances> {
    let cash = ib_ledger(client).await?;
    Ok(CashBalances {
        eur: cash.get("EUR").copied().unwrap_or_default(),
        usd: cash.get("USD").copied(),
    })
}

// IB's cash in each currency, without the rows converted into the base currency
pub(crate) async fn ib_ledger(client: &Client) -> anyhow::Result<BTreeMap<String, Decimal>> {
    let account = ACCOUNT.get().unwrap();
    let mut ledger = client
        .account_updates_multi(LedgerOnly::Yes)
        .account(account.clone())
        .subscribe()
        .await?;
    let mut cash = BTreeMap::new();
    while let Some(item) = ledger.next().await {
        match item? {
            SubscriptionItem::Data(AccountUpdateMulti::AccountMultiValue(row))
                if &row.account == account
                    && row.base_key() == "CashBalance"
                    && row.currency.as_str() != "BASE" =>
            {
                cash.insert(row.currency.clone(), row.value.parse()?);
            }
            SubscriptionItem::Data(AccountUpdateMulti::End) => {
                anyhow::ensure!(!cash.is_empty(), "IB ledger returned no cash balances");
                return Ok(cash);
            }
            SubscriptionItem::Gap(gap) => anyhow::bail!("{gap}"),
            _ => {}
        }
    }
    anyhow::bail!("IB ledger closed before AccountUpdateMultiEnd")
}

// Records IB's ledger from a client of its own, to judge the cash the adapter publishes
pub(crate) async fn watch_ledger(ids: ClientIds) {
    let mut witness: Option<Client> = None;
    loop {
        let read = tokio::time::timeout(SNAPSHOT_TIMEOUT, async {
            let client = match &mut witness {
                Some(client) => client,
                empty => empty.insert(Client::connect(&address(), ids.data + 7).await?),
            };
            ib_ledger(client).await
        })
        .await
        .unwrap_or_else(|e| Err(e.into()));
        match read {
            Ok(cash) => line(&format!(
                "LEDGER IB cash={}",
                amounts_text(
                    cash.iter()
                        .map(|(currency, amount)| (currency.as_str(), *amount))
                )
            )),
            Err(e) => {
                line(&format!("LEDGER IB unavailable: {e:#}"));
                if let Some(client) = witness.take() {
                    let _ = tokio::time::timeout(SNAPSHOT_TIMEOUT, client.disconnect()).await;
                }
            }
        }
        tokio::time::sleep(LEDGER_INTERVAL).await;
    }
}

pub(crate) async fn cut_fill_cash_flow(
    witness: &Client,
    client_id: i32,
    account: &str,
    refs: &BTreeSet<String>,
) -> anyhow::Result<(Decimal, Decimal)> {
    let mut executions = witness
        .executions(ExecutionFilter {
            client_id: Some(client_id),
            account: account.to_owned(),
            ..Default::default()
        })
        .await?;
    let belongs = |execution: &ibapi::orders::Execution| {
        execution.account == account
            && execution.client_id == client_id
            && refs.contains(&execution.order_ref)
    };
    let rows = executions.collect_to_end_within(SNAPSHOT_TIMEOUT).await?;
    let (fills, unpaired) = pair_executions(rows);
    anyhow::ensure!(
        !unpaired
            .executions
            .iter()
            .any(|row| belongs(&row.execution)),
        "Fill probe is missing a fee for an owned execution"
    );
    let mut eur = Decimal::ZERO;
    let mut usd = Decimal::ZERO;
    for fill in fills
        .into_iter()
        .filter(|fill| belongs(&fill.execution.execution))
    {
        let execution = fill.execution.execution;
        let fee = fill
            .commission
            .filter(|row| row.currency == "USD" && row.commission_and_fees >= 0.0)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Fill probe missing confirmed USD fee for {}",
                    execution.execution_id
                )
            })?;
        line(&format!(
            "FILL LISTED execution={} quantity={} price={} fee={} side={} ref={}",
            execution.execution_id,
            execution.shares,
            execution.price,
            fee.commission_and_fees,
            if execution.side == ExecutionSide::Bought {
                "BUY"
            } else {
                "SELL"
            },
            execution.order_ref,
        ));
        let (base, quote) = cut_fill_execution_cash(
            execution.side,
            execution.shares,
            execution.price,
            fee.commission_and_fees,
        )?;
        eur += base;
        usd += quote;
    }
    Ok((eur, usd))
}

pub(crate) fn cut_fill_execution_cash(
    side: ExecutionSide,
    shares: f64,
    price: f64,
    fee: f64,
) -> anyhow::Result<(Decimal, Decimal)> {
    let shares = Decimal::from_f64(shares).ok_or_else(|| anyhow::anyhow!("Invalid fill shares"))?;
    let price = Decimal::from_f64(price).ok_or_else(|| anyhow::anyhow!("Invalid fill price"))?;
    let fee = Decimal::from_f64(fee).ok_or_else(|| anyhow::anyhow!("Invalid fill fee"))?;
    let eur = if side == ExecutionSide::Bought {
        shares
    } else {
        -shares
    };
    Ok((eur, -eur * price - fee))
}

#[cfg(test)]
mod tests {
    use ibapi::orders::ExecutionSide;
    use rstest::rstest;
    use rust_decimal::Decimal;

    use super::*;

    #[rstest]
    fn matching_buy_and_sell_cancel_in_eur_but_keep_usd_profit_and_fees() {
        let buy = cut_fill_execution_cash(ExecutionSide::Bought, 20_000.0, 1.0838, 2.0).unwrap();
        let sell = cut_fill_execution_cash(ExecutionSide::Sold, 20_000.0, 1.0841, 2.0).unwrap();
        assert_eq!(buy, (Decimal::from(20_000), Decimal::from(-21_678)));
        assert_eq!(sell, (Decimal::from(-20_000), Decimal::from(21_680)));
        assert_eq!(buy.0 + sell.0, Decimal::ZERO);
        assert_eq!(buy.1 + sell.1, Decimal::from(2));
    }
}
