use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use ibapi::{
    Client,
    orders::{ExecutionFilter, Executions, OrderStatusKind, Orders},
    prelude::{StreamExt as _, SubscriptionItem},
};
use log::LevelFilter;
use nautilus_common::{enums::Environment, logging::logger::LoggerConfig};
use nautilus_interactive_brokers::{
    common::consts::IB,
    config::{
        InteractiveBrokersDataClientConfig, InteractiveBrokersExecutionClientConfig,
        InteractiveBrokersInstrumentProviderConfig,
    },
    factories::{InteractiveBrokersDataClientFactory, InteractiveBrokersExecutionClientFactory},
};
use nautilus_live::{config::RoutingConfig, node::LiveNode};
use nautilus_model::identifiers::{ClientId, ClientOrderId, InstrumentId, TraderId};
use nautilus_trading::strategy::{StrategyConfig, StrategyCore};

use crate::{
    ACCOUNT,
    actor::Observer,
    during_cut::OutageTicks,
    fill::CutFill,
    record::{OrderRecord, line},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Dry,
    Control,
    Cut,
    Restart,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientIds {
    pub(crate) data: i32,
    pub(crate) exec: i32,
    pub(crate) check: i32,
}

impl ClientIds {
    pub(crate) fn from_env() -> anyhow::Result<Self> {
        let base = match std::env::var("NT_OUTAGE_CLIENT_BASE") {
            Err(std::env::VarError::NotPresent) => 730,
            Ok(value) if value == "930" => 930,
            _ => anyhow::bail!("NT_OUTAGE_CLIENT_BASE must be 930 or unset"),
        };
        Ok(Self {
            data: base,
            exec: base + 1,
            check: base + 3,
        })
    }
}

pub(crate) fn instrument() -> InstrumentId {
    InstrumentId::from("EUR/USD.IDEALPRO")
}

pub(crate) fn client() -> Option<ClientId> {
    Some(ClientId::new(IB))
}

/// Stops the run before any order unless TWS manages exactly the configured paper account.
pub(crate) async fn check_paper_account(ids: ClientIds) -> anyhow::Result<()> {
    let client = Client::connect(&address(), ids.check).await?;
    let matches = client.handshake_managed_accounts()
        == [ACCOUNT.get().expect("configured paper account").as_str()];
    client.disconnect().await;
    anyhow::ensure!(
        matches,
        "TWS does not manage exactly the configured paper account"
    );
    Ok(())
}

pub(crate) async fn check_contract(ids: ClientIds) -> anyhow::Result<()> {
    let count = tokio::time::timeout(Duration::from_secs(20), async {
        let control = Client::connect(&address(), ids.check).await?;
        let contract = ibapi::contracts::Contract::stock("AAPL").build();
        let rows = control.contract_details(&contract).fetch().await?;
        Ok::<_, anyhow::Error>(rows.len())
    })
    .await??;
    anyhow::ensure!(count > 0, "AAPL contract-details control returned no rows");
    line(&format!("CONTROL AAPL contract-details rows={count}"));
    Ok(())
}

pub(crate) fn build_node(
    account: String,
    ids: ClientIds,
    dir: PathBuf,
    mode: Mode,
    cut_fill: Option<CutFill>,
    exec_port: u16,
) -> anyhow::Result<LiveNode> {
    let provider = || InteractiveBrokersInstrumentProviderConfig {
        load_ids: [instrument()].into_iter().collect(),
        ..Default::default()
    };
    let data = InteractiveBrokersDataClientConfig {
        port: port(),
        client_id: ids.data,
        connection_timeout: 20,
        request_timeout: 30,
        subscription_idle_timeout_secs: Some(30),
        instrument_provider: provider(),
        max_reconnect_attempts: Some(200),
        ..Default::default()
    };
    let execution = InteractiveBrokersExecutionClientConfig {
        port: exec_port,
        client_id: ids.exec,
        account_id: Some(account),
        connection_timeout: 20,
        request_timeout: 20,
        instrument_provider: provider(),
        max_reconnect_attempts: Some(200),
        ..Default::default()
    };
    let logging = LoggerConfig {
        stdout_level: LevelFilter::Debug,
        is_colored: false,
        module_level: [
            ("nautilus", LevelFilter::Info),
            ("ibapi", LevelFilter::Info),
            ("ibapi::connection", LevelFilter::Debug),
            ("ibapi::transport", LevelFilter::Debug),
            (
                "nautilus_interactive_brokers::data::streams",
                LevelFilter::Debug,
            ),
            (
                "nautilus_interactive_brokers::execution",
                LevelFilter::Debug,
            ),
        ]
        .into_iter()
        .map(|(name, level)| (name.into(), level))
        .collect(),
        ..Default::default()
    };

    let routing = RoutingConfig::builder().default(true).build();
    let mut node = LiveNode::builder(TraderId::from("OUTAGE-001"), Environment::Live)?
        .with_delay_post_stop_secs(7)
        .with_timeout_reconciliation_secs(45)
        .with_reconciliation(true)
        .with_logging(logging)
        .add_data_client_with_routing(
            None,
            Box::new(InteractiveBrokersDataClientFactory::new()),
            Box::new(data),
            routing.clone(),
        )?
        .add_exec_client_with_routing(
            None,
            Box::new(InteractiveBrokersExecutionClientFactory::new()),
            Box::new(execution),
            routing,
        )?
        .build()?;
    node.add_strategy(Observer {
        core: StrategyCore::new(StrategyConfig::default()),
        mode,
        ids,
        dir,
        started: Instant::now(),
        last_bid: None,
        resting: None,
        second: None,
        third: None,
        submit_after_loss: match std::env::var("SUBMIT_AFTER_1100").as_deref() {
            Ok("0") => false,
            Ok("1") | Err(std::env::VarError::NotPresent) => true,
            _ => anyhow::bail!("SUBMIT_AFTER_1100 must be 0, 1, or unset"),
        },
        cut_seen: false,
        node_offset: 0,
        link_lost: None,
        link_restored: None,
        depth_reset: None,
        snapshot: None,
        recovery_started: None,
        snapshot_retry: None,
        snapshot_done: false,
        snapshot_mismatches: 0,
        snapshot_last_mismatch: None,
        bar_history: None,
        cut_fill,
        fill_quote: None,
        outage_ticks: OutageTicks::default(),
        equity_sampled: None,
    })?;
    Ok(node)
}

#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    pub(crate) orders: BTreeMap<String, (i32, OrderStatusKind)>,
    pub(crate) fills: BTreeMap<String, f64>,
}

pub(crate) async fn tws_snapshot(
    ids: ClientIds,
    refs: &BTreeSet<String>,
    with_executions: bool,
) -> anyhow::Result<Snapshot> {
    let check = Client::connect(&address(), ids.check).await?;
    let mut open = check.all_open_orders().await?;
    let mut snapshot = Snapshot::default();
    for item in open.collect_to_end_within(Duration::MAX).await? {
        match item {
            Orders::OpenOrder(row)
                if row.order.client_id == ids.exec && refs.contains(&row.order.order_ref) =>
            {
                line(&format!(
                    "TWS OPEN {} {:?} {}",
                    row.order.order_ref, row.order_state.status, row.order.filled_quantity
                ));
                snapshot.orders.insert(
                    row.order.order_ref,
                    (row.order.order_id, row.order_state.status),
                );
            }
            Orders::OrderStatus(status) if status.client_id == ids.exec => {
                line(&format!(
                    "TWS STATUS {} {} {} {}",
                    status.client_id,
                    status.order_id,
                    status.status.as_str(),
                    status.filled
                ));
            }
            _ => {}
        }
    }
    drop(open);
    line(&format!("TWS OPEN END count={}", snapshot.orders.len()));
    if with_executions {
        let mut executions = check
            .executions(ExecutionFilter {
                client_id: Some(ids.exec),
                account: ACCOUNT.get().unwrap().clone(),
                ..Default::default()
            })
            .await?;
        let mut seen = BTreeSet::new();
        for item in executions.collect_to_end_within(Duration::MAX).await? {
            if let Executions::ExecutionData(row) = item
                && refs.contains(&row.execution.order_ref)
                && seen.insert(row.execution.execution_id.clone())
            {
                let fill = row.execution;
                line(&format!(
                    "TWS EXEC {} {} {} {}",
                    fill.order_ref, fill.execution_id, fill.time, fill.shares
                ));
                *snapshot.fills.entry(fill.order_ref).or_default() += fill.shares;
            }
        }
        line(&format!("TWS EXEC END count={}", seen.len()));
    }
    Ok(snapshot)
}

pub(crate) async fn cleanup_orders(
    ids: ClientIds,
    orders: &BTreeMap<ClientOrderId, OrderRecord>,
) -> anyhow::Result<usize> {
    let refs: BTreeSet<_> = orders.keys().map(ToString::to_string).collect();
    tokio::time::timeout(Duration::from_secs(40), async {
        let snapshot = tws_snapshot(ids, &refs, false).await?;
        if snapshot.orders.is_empty() {
            return Ok(0);
        }
        let execution = Client::connect(&address(), ids.exec).await?;
        for (reference, (id, _)) in snapshot.orders {
            line(&format!("TWS CLEANUP cancel {reference} id={id}"));
            let mut cancel = execution.cancel_order(id).await?;
            while let Some(item) = cancel.next().await {
                if let SubscriptionItem::Data(ibapi::orders::CancelOrder::OrderStatus(status)) =
                    item?
                {
                    line(&format!(
                        "TWS CLEANUP {reference} status={:?}",
                        status.status
                    ));
                }
            }
        }
        drop(execution);
        Ok(tws_snapshot(ids, &refs, false).await?.orders.len())
    })
    .await?
}

pub(crate) fn port() -> u16 {
    match std::env::var("IB_PORT") {
        Ok(value) => value.parse().expect("IB_PORT must be a port number"),
        Err(_) => 7497,
    }
}

pub(crate) fn address() -> String {
    format!("127.0.0.1:{}", port())
}
