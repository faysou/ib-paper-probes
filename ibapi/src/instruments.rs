//! The instruments the probes trade, their reference prices, and the positions they leave.

use std::time::{Duration, Instant};

use ibapi::accounts::PositionUpdate;
use ibapi::contracts::{Contract, ContractDetails, Currency, Exchange, SecurityType};
use ibapi::market_data::historical::{BarSize, ToDuration, WhatToShow};
use ibapi::subscriptions::SubscriptionItem;
use ibapi::{Client, Error};

use crate::orders::next_before;
use crate::run::Run;

pub fn aapl() -> Contract {
    Contract::stock("AAPL").build()
}

pub fn eurusd() -> Contract {
    Contract::forex("EUR", "USD").build()
}

pub fn stock(symbol: &str, exchange: &str, currency: &str) -> Contract {
    Contract {
        symbol: symbol.into(),
        security_type: Some(SecurityType::Stock),
        exchange: Exchange::from(exchange),
        currency: Currency::from(currency),
        ..Default::default()
    }
}

/// A stock routed through SMART, which TWS does not hold back as a directly routed order.
pub fn smart_stock(symbol: &str, primary_exchange: &str, currency: &str) -> Contract {
    Contract {
        primary_exchange: Exchange::from(primary_exchange),
        ..stock(symbol, "SMART", currency)
    }
}

/// The two nearest MES months.
pub async fn mes_months(client: &Client) -> Result<[Contract; 2], Error> {
    let query = Contract {
        symbol: "MES".into(),
        security_type: Some(SecurityType::Future),
        exchange: Exchange::from("CME"),
        currency: Currency::from("USD"),
        ..Default::default()
    };
    let mut details = client.contract_details(&query).fetch().await?;
    details.retain(|d| d.contract.trading_class == "MES");
    details.sort_by_key(|d| d.contract_month.as_ref().map(ToString::to_string));
    match &details[..] {
        [near, far, ..] => Ok([near.contract.clone(), far.contract.clone()]),
        _ => Err(Error::InvalidArgument("fewer than two MES months".into())),
    }
}

/// A contract's details and the `(low edge, increment)` rows of its market rule.
pub async fn details_with_rule(
    client: &Client,
    contract: &Contract,
) -> Result<(ContractDetails, Vec<(f64, f64)>), Error> {
    let missing = |what: &str| Error::InvalidArgument(format!("{}: no {what}", contract.symbol));
    let details = client
        .contract_details(contract)
        .fetch()
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| missing("contract details"))?;
    let rule = details
        .market_rule_id(contract.exchange.as_str())
        .or_else(|| details.market_rule_ids.first().copied())
        .ok_or_else(|| missing("market rule"))?;
    let rows = client
        .market_rule(rule)
        .await?
        .price_increments
        .iter()
        .map(|p| (p.low_edge, p.increment))
        .collect();
    Ok((details, rows))
}

/// The increment the market rule rows give at `price`.
pub fn increment_at(rows: &[(f64, f64)], price: f64) -> Option<f64> {
    rows.iter()
        .rfind(|(low, _)| *low <= price + 1e-12)
        .map(|(_, increment)| *increment)
}

/// The lows and the last close of two days of 5-minute trade bars.
pub async fn recent_lows(client: &Client, contract: &Contract) -> Result<(Vec<f64>, f64), Error> {
    let minimal = Contract {
        contract_id: contract.contract_id,
        exchange: contract.exchange.clone(),
        ..Default::default()
    };
    let data = client
        .historical_data(&minimal, BarSize::Min5)
        .what_to_show(WhatToShow::Trades)
        .duration(2.days())
        .fetch()
        .await?;
    let close = data
        .bars
        .last()
        .map(|b| b.close)
        .ok_or_else(|| Error::InvalidArgument("no recent bars".into()))?;
    Ok((data.bars.iter().map(|b| b.low).collect(), close))
}

/// One open position.
#[derive(Clone, Debug)]
pub struct Held {
    pub symbol: String,
    pub contract_id: i32,
    pub quantity: f64,
}

/// Every non-zero position of the account.
pub async fn positions(run: &Run, client: &Client, label: &str) -> Vec<Held> {
    let mut held = Vec::new();
    let Ok(mut subscription) = client.positions().await else {
        return held;
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while let Some(item) = next_before(&mut subscription, deadline).await {
        match item {
            Ok(SubscriptionItem::Data(PositionUpdate::Position(p))) if p.position != 0.0 => {
                run.line(
                    "positions",
                    format!(
                        "{label}: {} {} position {}",
                        p.contract.symbol, p.contract.local_symbol, p.position
                    ),
                );
                held.push(Held {
                    symbol: p.contract.symbol.to_string(),
                    contract_id: p.contract.contract_id,
                    quantity: p.position,
                });
            }
            Ok(SubscriptionItem::Data(PositionUpdate::End)) => break,
            _ => {}
        }
    }
    held
}

/// The quantity held in `contract_id`.
pub fn quantity_of(held: &[Held], contract_id: i32) -> f64 {
    held.iter()
        .filter(|h| h.contract_id == contract_id)
        .map(|h| h.quantity)
        .sum()
}
